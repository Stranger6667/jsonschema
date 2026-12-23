//! Surrogate escapes, which ECMA 262 reads under the `u` flag and the Rust parser does not.
//!
//! `\uD800` matches a lone surrogate code point. A Rust string never holds one, so the escape
//! matches nothing there: outside a class it becomes a class that matches no character, inside one
//! it is left out, and a range reaching into the surrogates keeps only its scalar values. A lead
//! surrogate escape followed by a trail one is a pair, the character it encodes, written as the
//! code point escape the Rust parser reads.

use std::{borrow::Cow, ops::Range};

/// A class that matches no character, which the Rust parser reads.
pub(crate) const NOTHING: &str = r"[^\u{0}-\u{10FFFF}]";
const SURROGATES: Range<u32> = 0xD800..0xE000;

/// `pattern` with its surrogate escapes written as what they match in a Rust string.
pub(crate) fn rewrite_surrogate_escapes(pattern: &str) -> Cow<'_, str> {
    if !pattern.contains("\\u") {
        return Cow::Borrowed(pattern);
    }
    let edits = Scanner::new(pattern).edits();
    if edits.is_empty() {
        return Cow::Borrowed(pattern);
    }
    let mut written = String::with_capacity(pattern.len() + NOTHING.len());
    let mut copied = 0;
    for (range, text) in edits {
        written.push_str(&pattern[copied..range.start]);
        written.push_str(&text);
        copied = range.end;
    }
    written.push_str(&pattern[copied..]);
    Cow::Owned(written)
}

/// One atom of a pattern: its bytes, the code point it stands for where it is one, and whether it
/// is a surrogate pair.
#[derive(Clone)]
struct Atom {
    span: Range<usize>,
    value: Option<u32>,
    pair: bool,
}

impl Atom {
    fn is_surrogate(&self) -> bool {
        self.value.is_some_and(|value| SURROGATES.contains(&value))
    }
}

/// A byte range of the pattern and the text replacing it.
type Edit = (Range<usize>, Cow<'static, str>);

struct Scanner<'a> {
    pattern: &'a str,
    position: usize,
    edits: Vec<Edit>,
}

impl<'a> Scanner<'a> {
    fn new(pattern: &'a str) -> Self {
        Self {
            pattern,
            position: 0,
            edits: Vec::new(),
        }
    }

    fn edits(mut self) -> Vec<Edit> {
        while let Some(c) = self.peek() {
            if c == '[' {
                self.position += 1;
                self.class();
                continue;
            }
            let atom = self.atom(c);
            if atom.is_surrogate() {
                self.edits.push((atom.span, Cow::Borrowed(NOTHING)));
            } else {
                self.write_pair(&atom);
            }
        }
        self.edits
    }

    /// The items of a class, from after its `[` to after its `]`.
    fn class(&mut self) {
        if self.peek() == Some('^') {
            self.position += 1;
        }
        while let Some(c) = self.peek() {
            if c == ']' {
                self.position += 1;
                return;
            }
            let start = self.atom(c);
            let range_end = self.pattern[self.position..]
                .strip_prefix('-')
                .and_then(|rest| rest.chars().next())
                .filter(|end| *end != ']');
            if let Some(end) = range_end {
                self.position += 1;
                let end = self.atom(end);
                self.range(&start, &end);
            } else if start.is_surrogate() {
                self.remove(start.span);
            } else {
                self.write_pair(&start);
            }
        }
    }

    /// Leaves out the class item at `span`. A `-` or `^` after it is escaped: it would otherwise
    /// join the item before it into a range or negate the class.
    fn remove(&mut self, span: Range<usize>) {
        let end = span.end;
        self.edits.push((span, Cow::Borrowed("")));
        if let Some(next @ ('-' | '^')) = self.pattern[end..].chars().next() {
            self.edits
                .push((end..end + 1, Cow::Owned(format!(r"\{next}"))));
        }
    }

    /// Keeps of the range from `start` to `end` only its scalar values.
    fn range(&mut self, start: &Atom, end: &Atom) {
        match (start.is_surrogate(), end.is_surrogate()) {
            // A range out of order is left to the parser, which rejects it.
            (true, true) if start.value <= end.value => {
                self.remove(start.span.start..end.span.end);
            }
            (true, false) if end.value.is_some_and(|value| value >= SURROGATES.end) => {
                self.edits
                    .push((start.span.clone(), Cow::Borrowed(r"\u{E000}")));
                self.write_pair(end);
            }
            (false, true) if start.value.is_none_or(|value| value < SURROGATES.start) => {
                self.write_pair(start);
                self.edits
                    .push((end.span.clone(), Cow::Borrowed(r"\u{D7FF}")));
            }
            _ => {
                self.write_pair(start);
                self.write_pair(end);
            }
        }
    }

    /// Writes `atom`, where it is a surrogate pair, as the code point escape of its character.
    fn write_pair(&mut self, atom: &Atom) {
        if let (true, Some(value)) = (atom.pair, atom.value) {
            self.edits
                .push((atom.span.clone(), Cow::Owned(format!(r"\u{{{value:X}}}"))));
        }
    }

    /// The atom at the current position, which holds `c`: a character or an escape.
    fn atom(&mut self, c: char) -> Atom {
        let start = self.position;
        self.position += c.len_utf8();
        if c != '\\' {
            return Atom {
                span: start..self.position,
                value: Some(u32::from(c)),
                pair: false,
            };
        }
        let (value, pair) = match self.peek() {
            Some('u') => {
                self.position += 1;
                self.unicode_escape()
            }
            Some(escaped) => {
                self.position += escaped.len_utf8();
                (None, false)
            }
            None => (None, false),
        };
        Atom {
            span: start..self.position,
            value,
            pair,
        }
    }

    /// The code point of a `\u` escape, read after its `u`: `{...}`, or four hex digits, joined
    /// with a following trail surrogate escape where they are a lead one; and whether they were.
    fn unicode_escape(&mut self) -> (Option<u32>, bool) {
        if self.peek() == Some('{') {
            let rest = &self.pattern[self.position + 1..];
            let Some(digits) = rest.find('}') else {
                return (None, false);
            };
            let value = u32::from_str_radix(&rest[..digits], 16).ok();
            self.position += digits + 2;
            return (value, false);
        }
        let Some(lead) = self.hex4(self.position) else {
            return (None, false);
        };
        self.position += 4;
        if (0xD800..0xDC00).contains(&lead) && self.pattern[self.position..].starts_with("\\u") {
            if let Some(trail) = self.hex4(self.position + 2) {
                if (0xDC00..0xE000).contains(&trail) {
                    self.position += 6;
                    return (
                        Some(0x10000 + ((lead - 0xD800) << 10) + (trail - 0xDC00)),
                        true,
                    );
                }
            }
        }
        (Some(lead), false)
    }

    fn hex4(&self, at: usize) -> Option<u32> {
        let digits = self.pattern.get(at..at + 4)?;
        if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(digits, 16).ok()
    }

    fn peek(&self) -> Option<char> {
        self.pattern[self.position..].chars().next()
    }
}

#[cfg(test)]
mod tests {
    use super::rewrite_surrogate_escapes;
    use test_case::test_case;

    #[test_case(r"\uD800", r"[^\u{0}-\u{10FFFF}]"; "lone lead surrogate")]
    #[test_case(r"a\uDC00b", r"a[^\u{0}-\u{10FFFF}]b"; "lone trail surrogate")]
    #[test_case(r"\u{D800}", r"[^\u{0}-\u{10FFFF}]"; "braced lone surrogate")]
    #[test_case(r"\uDC00\uD800", r"[^\u{0}-\u{10FFFF}][^\u{0}-\u{10FFFF}]"; "trail before lead")]
    #[test_case(r"[a\uD800]", r"[a]"; "lone surrogate in a class")]
    #[test_case(r"[\uD800-\uDFFF]", r"[]"; "range of surrogates")]
    #[test_case(r"[^\uD800]", r"[^]"; "negated class of a surrogate")]
    #[test_case(r"[A-\uD800]", r"[A-\u{D7FF}]"; "range ending in a surrogate")]
    #[test_case(r"[\uDFFF-\uFFFF]", r"[\u{E000}-\uFFFF]"; "range starting in a surrogate")]
    #[test_case(r"\\uD800", r"\\uD800"; "escaped backslash before u")]
    #[test_case(r"^\uD83D\uDE00$", r"^\u{1F600}$"; "surrogate pair")]
    #[test_case(r"\ud83d\ude00", r"\u{1F600}"; "lowercase surrogate pair")]
    #[test_case(r"[\uD83D\uDE00-\u{1F64F}]", r"[\u{1F600}-\u{1F64F}]"; "surrogate pair as a range start")]
    #[test_case(r"[a\uD83D\uDE00]", r"[a\u{1F600}]"; "surrogate pair in a class")]
    #[test_case(r"\uD83D\u0041", r"[^\u{0}-\u{10FFFF}]\u0041"; "lead surrogate before a scalar value")]
    #[test_case(r"\uD83D\u12", r"[^\u{0}-\u{10FFFF}]\u12"; "lead surrogate before an incomplete escape")]
    #[test_case(r"[\uD800-\u{1F600}]", r"[\u{E000}-\u{1F600}]"; "range from a surrogate to a braced escape")]
    #[test_case(r"[A-\uD83D\uDE00]", r"[A-\u{1F600}]"; "surrogate pair as a range end")]
    fn surrogate_escapes_are_written_as_what_they_match(pattern: &str, expected: &str) {
        assert_eq!(rewrite_surrogate_escapes(pattern), expected);
    }

    #[test_case(r"[A-\uFFFF]"; "range across the surrogates")]
    #[test_case(r"A"; "scalar value")]
    #[test_case(r"[\u-]"; "incomplete escape")]
    #[test_case(r"[\uDC00-\uD800]"; "surrogate range out of order")]
    #[test_case(r"\u{D800"; "unclosed braced escape")]
    #[test_case(r"a\\u"; "trailing escaped backslash")]
    #[test_case(r"a\"; "trailing backslash")]
    #[test_case(r"\u0041\"; "trailing backslash after an escape")]
    #[test_case(r"\uD83X"; "escape with a character that is not a hex digit")]
    fn other_patterns_are_unchanged(pattern: &str) {
        assert_eq!(rewrite_surrogate_escapes(pattern), pattern);
    }
}
