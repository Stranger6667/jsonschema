//! A string some patterns find a match in and others do not.
use std::{
    collections::{hash_map::Entry, BTreeSet, VecDeque},
    mem, str,
};

use regex_syntax::hir::{Class, ClassUnicode, Hir, HirKind, Look};

use crate::hash::AHashMap;

/// The most automaton states one pattern compiles to. Bounded repetitions are written out, so a
/// large count costs a state per repeated part.
const PATTERN_STATES: usize = 2048;

/// The most combinations of automaton states one search visits.
const SEARCH_STATES: usize = 4096;

/// The most character classes one search steps through, over every combination it visits.
const SEARCH_STEPS: usize = 262_144;

/// The characters `\w` takes when it reads ASCII only.
const ASCII_WORD: [(u32, u32); 4] = [
    (0x30, 0x39), // 0-9
    (0x41, 0x5A), // A-Z
    (0x5F, 0x5F), // _
    (0x61, 0x7A), // a-z
];

/// The last Unicode scalar value.
const LAST_CHARACTER: u32 = 0x0010_FFFF;

/// What a search for a string some patterns find a match in and others do not ends with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StringSearch {
    /// A shortest such string.
    Found(String),
    /// No string is such.
    NoString,
    /// A pattern holds a construct the search does not read, or the search ran out of steps.
    Undecided,
}

/// A shortest string every pattern of `matching` finds a match in and no pattern of `failing` does.
///
/// Every pattern is written in the `regex` syntax, as [`crate::to_rust_regex`] translates it, and is
/// read as a search: a match may start and end anywhere in the string.
#[must_use]
pub fn string_matching(matching: &[&str], failing: &[&str]) -> StringSearch {
    let compile = |pattern: &&str| {
        let hir = regex_syntax::parse(pattern).ok()?;
        Automaton::compile(&hir)
    };
    let Some(matching) = matching.iter().map(compile).collect::<Option<Vec<_>>>() else {
        return StringSearch::Undecided;
    };
    let Some(failing) = failing.iter().map(compile).collect::<Option<Vec<_>>>() else {
        return StringSearch::Undecided;
    };
    Search {
        matching,
        failing,
        visited: AHashMap::default(),
        visits: Vec::new(),
        steps: SEARCH_STEPS,
    }
    .run()
}

/// Whether a search for `pattern` finds a match in no string at all. `false` where that is
/// undecided.
///
/// The pattern is written in the `regex` syntax, as [`crate::to_rust_regex`] translates it.
#[must_use]
pub fn matches_no_string(pattern: &str) -> bool {
    regex_syntax::parse(pattern)
        .ok()
        .and_then(|hir| Automaton::compile(&hir)?.reaches_match())
        .is_some_and(|is_reached| !is_reached)
}

/// One state of a pattern automaton.
#[derive(Debug)]
enum State {
    /// Takes one character of a class.
    Class { class: usize, next: usize },
    /// Goes on to each target without taking a character.
    Split(Vec<usize>),
    /// Goes on where the position is the start of the string.
    Start(usize),
    /// Goes on where the position is the end of the string.
    End(usize),
    /// Goes on where one of the two characters around the position is a word character and the
    /// other is not, or where that does not hold if `negated`.
    WordBoundary {
        word: WordCharacters,
        negated: bool,
        next: usize,
    },
    /// The pattern matched.
    Match,
}

/// Which characters a word boundary reads as word characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordCharacters {
    Ascii,
    Unicode,
}

/// What is before a position in the string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Before {
    /// Nothing, where `^` holds.
    Start,
    AsciiWord,
    /// A word character outside ASCII.
    UnicodeWord,
    /// A character no word boundary reads as a word character, or one no pattern asks about.
    Other,
}

impl Before {
    fn character(character: char) -> Self {
        if takes(&ASCII_WORD, u32::from(character)) {
            Before::AsciiWord
        } else if regex_syntax::is_word_character(character) {
            Before::UnicodeWord
        } else {
            Before::Other
        }
    }

    fn is_word(self, word: WordCharacters) -> bool {
        match self {
            Before::AsciiWord => true,
            Before::UnicodeWord => word == WordCharacters::Unicode,
            Before::Start | Before::Other => false,
        }
    }
}

/// What is known of the string after a position.
#[derive(Debug, Clone, Copy)]
enum After {
    /// Nothing yet: `$` and word boundaries wait for it.
    Unread,
    Character(char),
    End,
}

/// What may come after a position, one bit per kind of character and one for the end.
type Ahead = u8;

const AHEAD_ASCII_WORD: Ahead = 1;
const AHEAD_UNICODE_WORD: Ahead = 1 << 1;
const AHEAD_OTHER: Ahead = 1 << 2;
const AHEAD_END: Ahead = 1 << 3;
const AHEAD_ANY: Ahead = AHEAD_ASCII_WORD | AHEAD_UNICODE_WORD | AHEAD_OTHER | AHEAD_END;

/// Each kind of character, as it is seen from the position after it and from the one before it.
const CHARACTER_KINDS: [(Before, Ahead); 3] = [
    (Before::AsciiWord, AHEAD_ASCII_WORD),
    (Before::UnicodeWord, AHEAD_UNICODE_WORD),
    (Before::Other, AHEAD_OTHER),
];

/// A state reached between two characters.
#[derive(Clone, Copy)]
struct Reached {
    state: usize,
    before: Before,
    /// What the conditions passed at this position leave possible after it, never empty.
    ahead: Ahead,
}

/// A pattern as states that take characters and states that move between them.
struct Automaton {
    states: Vec<State>,
    /// The ranges of characters each class holds, sorted and apart.
    classes: Vec<Vec<(u32, u32)>>,
    /// The classes of the word characters its word boundaries read.
    word_classes: BTreeSet<usize>,
    start: usize,
}

impl Automaton {
    /// The automaton of a pattern, or `None` where it holds a construct other than characters,
    /// repetition, alternation, word boundaries and the `^` and `$` of a single-line search.
    fn compile(hir: &Hir) -> Option<Self> {
        let mut builder = Builder {
            states: vec![State::Match],
            classes: Vec::new(),
            class_indices: AHashMap::default(),
            word_classes: BTreeSet::new(),
        };
        let start = compile_into(hir, 0, &mut builder)?;
        Some(Self {
            states: builder.states,
            classes: builder.classes,
            word_classes: builder.word_classes,
            start,
        })
    }

    /// The states taking a character next from `seeds`, beside whether one of them reaches a
    /// match first. A `$` or a word boundary is held while what follows is unread.
    fn close(&self, seeds: &[usize], before: Before, after: After) -> Run {
        let mut seen = vec![false; self.states.len()];
        let mut pending: Vec<usize> = seeds.to_vec();
        let mut held = Vec::new();
        let mut matched = false;
        while let Some(index) = pending.pop() {
            if mem::replace(&mut seen[index], true) {
                continue;
            }
            match &self.states[index] {
                State::Class { .. } => held.push(index),
                State::Split(targets) => pending.extend(targets),
                State::Start(next) => {
                    if before == Before::Start {
                        pending.push(*next);
                    }
                }
                State::End(next) => match after {
                    After::Unread => held.push(index),
                    After::Character(_) => {}
                    After::End => pending.push(*next),
                },
                State::WordBoundary {
                    word,
                    negated,
                    next,
                } => {
                    let word_after = match after {
                        After::Unread => {
                            held.push(index);
                            continue;
                        }
                        After::Character(character) => Before::character(character).is_word(*word),
                        After::End => false,
                    };
                    if (before.is_word(*word) != word_after) != *negated {
                        pending.push(*next);
                    }
                }
                State::Match => matched = true,
            }
        }
        if matched {
            return Run::matched();
        }
        held.sort_unstable();
        Run {
            states: held,
            matched: false,
        }
    }

    /// Whether some string leads from the start state to a match. `None` where the word characters
    /// are not known.
    fn reaches_match(&self) -> Option<bool> {
        let kinds = self.class_kinds()?;
        // One bit per value of `before` and `ahead` a state was reached with.
        let mut seen = vec![0_u64; self.states.len()];
        // A match may start at any position, so anything may be before it.
        let mut pending: Vec<Reached> = [Before::Start]
            .into_iter()
            .chain(CHARACTER_KINDS.map(|(before, _)| before))
            .map(|before| Reached {
                state: self.start,
                before,
                ahead: AHEAD_ANY,
            })
            .collect();
        while let Some(reached) = pending.pop() {
            let Reached {
                state,
                before,
                ahead,
            } = reached;
            let bit = 1 << (16 * before as u32 + u32::from(ahead));
            if seen[state] & bit != 0 {
                continue;
            }
            seen[state] |= bit;
            let (next, ahead) = match &self.states[state] {
                State::Match => return Some(true),
                State::Class { class, next } => {
                    for (before, kind) in CHARACTER_KINDS {
                        if kinds[*class] & ahead & kind != 0 {
                            pending.push(Reached {
                                state: *next,
                                before,
                                ahead: AHEAD_ANY,
                            });
                        }
                    }
                    continue;
                }
                State::Split(targets) => {
                    pending.extend(targets.iter().map(|&state| Reached { state, ..reached }));
                    continue;
                }
                State::Start(next) if before == Before::Start => (*next, ahead),
                State::Start(_) => continue,
                State::End(next) => (*next, ahead & AHEAD_END),
                State::WordBoundary {
                    word,
                    negated,
                    next,
                } => {
                    let words = CHARACTER_KINDS
                        .iter()
                        .filter(|(kind, _)| kind.is_word(*word))
                        .fold(0, |words, (_, kind)| words | kind);
                    let is_word_ahead = before.is_word(*word) == *negated;
                    (*next, ahead & if is_word_ahead { words } else { !words })
                }
            };
            if ahead != 0 {
                pending.push(Reached {
                    state: next,
                    before,
                    ahead,
                });
            }
        }
        Some(false)
    }

    /// The kinds of characters each class holds. Only word boundaries tell the kinds apart, so
    /// without one every character is [`AHEAD_OTHER`].
    fn class_kinds(&self) -> Option<Vec<Ahead>> {
        if self.word_classes.is_empty() {
            let kind = |ranges: &Vec<_>| if ranges.is_empty() { 0 } else { AHEAD_OTHER };
            return Some(self.classes.iter().map(kind).collect());
        }
        let words = unicode_word()?;
        let mut others = Vec::with_capacity(words.len() + 1);
        let mut first = 0;
        for &(word_first, word_last) in &words {
            if first < word_first {
                others.push((first, word_first - 1));
            }
            first = word_last + 1;
        }
        others.push((first, LAST_CHARACTER));
        let past_ascii = words.partition_point(|(first, _)| *first <= 0x7F);
        let kinds: [(&[(u32, u32)], Ahead); 3] = [
            (&ASCII_WORD, AHEAD_ASCII_WORD),
            (&words[past_ascii..], AHEAD_UNICODE_WORD),
            (&others, AHEAD_OTHER),
        ];
        let kinds_in = |ranges: &Vec<(u32, u32)>| {
            kinds
                .iter()
                .filter(|(characters, _)| {
                    ranges
                        .iter()
                        .any(|(first, last)| overlaps(characters, *first, *last))
                })
                .fold(0, |held, (_, kind)| held | kind)
        };
        Some(self.classes.iter().map(kinds_in).collect())
    }

    /// Where a search stands before reading any character.
    fn initial(&self) -> Run {
        self.close(&[self.start], Before::Start, After::Unread)
    }

    /// Where a search stands after reading `character` from `run`. A match may start at any
    /// position, so the start state joins the states the character leads to.
    fn step(&self, run: &Run, before: Before, character: char) -> Run {
        if run.matched {
            return Run::matched();
        }
        let decided;
        let states = if self.word_classes.is_empty() {
            &run.states
        } else {
            decided = self.close(&run.states, before, After::Character(character));
            if decided.matched {
                return decided;
            }
            &decided.states
        };
        let mut seeds = vec![self.start];
        for &index in states {
            if let State::Class { class, next } = &self.states[index] {
                if takes(&self.classes[*class], u32::from(character)) {
                    seeds.push(*next);
                }
            }
        }
        self.close(&seeds, Before::character(character), After::Unread)
    }

    /// Whether a string ending where the search stands holds a match.
    fn accepts_at_end(&self, run: &Run, before: Before) -> bool {
        run.matched
            || (self.holds_condition(run) && self.close(&run.states, before, After::End).matched)
    }

    /// Whether `run` holds a `$` or a word boundary.
    fn holds_condition(&self, run: &Run) -> bool {
        run.states
            .iter()
            .any(|index| !matches!(self.states[*index], State::Class { .. }))
    }

    /// Whether what is before the position can change where `run` leads.
    fn reads_before(&self, run: &Run) -> bool {
        !self.word_classes.is_empty() && self.holds_condition(run)
    }

    /// The classes telling apart the characters `run` may read next: those its states take, also
    /// behind a word boundary, and those the word boundaries read.
    fn classes_ahead(&self, run: &Run) -> BTreeSet<usize> {
        if run.matched {
            return BTreeSet::new();
        }
        let mut classes = self.word_classes.clone();
        let mut seen = vec![false; self.states.len()];
        let mut pending = run.states.clone();
        while let Some(index) = pending.pop() {
            if mem::replace(&mut seen[index], true) {
                continue;
            }
            match &self.states[index] {
                State::Class { class, next: _ } => {
                    classes.insert(*class);
                }
                State::Split(targets) => pending.extend(targets),
                State::Start(next) | State::WordBoundary { next, .. } => pending.push(*next),
                State::End(_) | State::Match => {}
            }
        }
        classes
    }
}

/// Write the states of `hir` in front of `next`, returning the first one.
fn compile_into(hir: &Hir, next: usize, builder: &mut Builder) -> Option<usize> {
    if builder.states.len() > PATTERN_STATES {
        return None;
    }
    match hir.kind() {
        HirKind::Empty => Some(next),
        HirKind::Literal(literal) => {
            let text = str::from_utf8(&literal.0).ok()?;
            Some(text.chars().rev().fold(next, |next, character| {
                let code = u32::from(character);
                let class = builder.class(vec![(code, code)]);
                builder.push(State::Class { class, next })
            }))
        }
        HirKind::Class(Class::Unicode(class)) => {
            let class = builder.class(character_ranges(class));
            Some(builder.push(State::Class { class, next }))
        }
        // A byte past ASCII stands for part of a character, which a search over characters
        // cannot take alone.
        HirKind::Class(Class::Bytes(class)) => {
            let ranges = class
                .ranges()
                .iter()
                .map(|range| {
                    range
                        .end()
                        .is_ascii()
                        .then(|| (u32::from(range.start()), u32::from(range.end())))
                })
                .collect::<Option<Vec<_>>>()?;
            let class = builder.class(ranges);
            Some(builder.push(State::Class { class, next }))
        }
        HirKind::Look(Look::Start) => Some(builder.push(State::Start(next))),
        HirKind::Look(Look::End) => Some(builder.push(State::End(next))),
        HirKind::Look(look) => {
            let (word, negated) = match look {
                Look::WordAscii => (WordCharacters::Ascii, false),
                Look::WordAsciiNegate => (WordCharacters::Ascii, true),
                Look::WordUnicode => (WordCharacters::Unicode, false),
                Look::WordUnicodeNegate => (WordCharacters::Unicode, true),
                _ => return None,
            };
            let ranges = match word {
                WordCharacters::Ascii => ASCII_WORD.to_vec(),
                WordCharacters::Unicode => unicode_word()?,
            };
            let class = builder.class(ranges);
            builder.word_classes.insert(class);
            Some(builder.push(State::WordBoundary {
                word,
                negated,
                next,
            }))
        }
        HirKind::Capture(capture) => compile_into(&capture.sub, next, builder),
        HirKind::Concat(parts) => parts
            .iter()
            .rev()
            .try_fold(next, |next, part| compile_into(part, next, builder)),
        HirKind::Alternation(branches) => {
            let targets = branches
                .iter()
                .map(|branch| compile_into(branch, next, builder))
                .collect::<Option<Vec<_>>>()?;
            Some(builder.push(State::Split(targets)))
        }
        HirKind::Repetition(repetition) => {
            // A part matching only the empty string adds no states, so the count is capped too.
            let copies = repetition.max.unwrap_or(repetition.min);
            if usize::try_from(copies).map_or(true, |copies| copies > PATTERN_STATES) {
                return None;
            }
            let mut next = next;
            if let Some(maximum) = repetition.max {
                for _ in repetition.min..maximum {
                    let body = compile_into(&repetition.sub, next, builder)?;
                    next = builder.push(State::Split(vec![body, next]));
                }
            } else {
                let ahead = next;
                let looped = builder.push(State::Split(Vec::new()));
                let body = compile_into(&repetition.sub, looped, builder)?;
                builder.states[looped] = State::Split(vec![body, ahead]);
                next = looped;
            }
            for _ in 0..repetition.min {
                next = compile_into(&repetition.sub, next, builder)?;
            }
            (builder.states.len() <= PATTERN_STATES).then_some(next)
        }
    }
}

/// The characters `\w` takes when it reads Unicode.
fn unicode_word() -> Option<Vec<(u32, u32)>> {
    let hir = regex_syntax::parse(r"\w").ok()?;
    let HirKind::Class(Class::Unicode(class)) = hir.kind() else {
        return None;
    };
    Some(character_ranges(class))
}

fn character_ranges(class: &ClassUnicode) -> Vec<(u32, u32)> {
    class
        .ranges()
        .iter()
        .map(|range| (u32::from(range.start()), u32::from(range.end())))
        .collect()
}

/// The states and classes of an automaton being compiled.
struct Builder {
    states: Vec<State>,
    classes: Vec<Vec<(u32, u32)>>,
    /// Where each class is, so a class written several times is held once.
    class_indices: AHashMap<Vec<(u32, u32)>, usize>,
    word_classes: BTreeSet<usize>,
}

impl Builder {
    /// Add `state`, returning where it is.
    fn push(&mut self, state: State) -> usize {
        self.states.push(state);
        self.states.len() - 1
    }

    /// Where the class of `ranges` is, added if it is new.
    fn class(&mut self, ranges: Vec<(u32, u32)>) -> usize {
        match self.class_indices.entry(ranges) {
            Entry::Occupied(occupied) => *occupied.get(),
            Entry::Vacant(vacant) => {
                self.classes.push(vacant.key().clone());
                *vacant.insert(self.classes.len() - 1)
            }
        }
    }
}

/// Where the search over one pattern stands: the states taking a character next, or a match
/// already found, which every longer string keeps.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Run {
    states: Vec<usize>,
    matched: bool,
}

impl Run {
    fn matched() -> Self {
        Self {
            states: Vec::new(),
            matched: true,
        }
    }
}

/// Where the search over every pattern stands after one string.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Combined {
    /// What is before the position. [`Before::Other`] past the start where no run reads it, so
    /// strings that differ only there lead to one combination.
    before: Before,
    /// The runs of the matching patterns, then of the failing ones.
    runs: Vec<Run>,
}

/// A visited combination and how the search reached it.
struct Visit {
    combined: Combined,
    /// The combination before it and the character read from there.
    reached_from: Option<(usize, char)>,
}

/// A breadth-first walk over the combinations of states the strings lead to, shortest first.
struct Search {
    matching: Vec<Automaton>,
    failing: Vec<Automaton>,
    visited: AHashMap<Combined, usize>,
    visits: Vec<Visit>,
    steps: usize,
}

impl Search {
    fn run(mut self) -> StringSearch {
        let initial = Combined {
            before: Before::Start,
            runs: self.automata().map(Automaton::initial).collect(),
        };
        let mut queue = VecDeque::new();
        self.visit(initial, None, &mut queue);
        while let Some(index) = queue.pop_front() {
            let combined = self.visits[index].combined.clone();
            if self.accepts(&combined) {
                return StringSearch::Found(self.string_to(index));
            }
            let Some(characters) = self.characters(&combined) else {
                return StringSearch::Undecided;
            };
            for character in characters {
                let runs: Vec<Run> = self
                    .automata()
                    .zip(&combined.runs)
                    .map(|(automaton, run)| automaton.step(run, combined.before, character))
                    .collect();
                let is_read = self
                    .automata()
                    .zip(&runs)
                    .any(|(automaton, run)| automaton.reads_before(run));
                let before = if is_read {
                    Before::character(character)
                } else {
                    Before::Other
                };
                let next = Combined { before, runs };
                if !self.visit(next, Some((index, character)), &mut queue) {
                    return StringSearch::Undecided;
                }
            }
        }
        StringSearch::NoString
    }

    fn automata(&self) -> impl Iterator<Item = &Automaton> {
        self.matching.iter().chain(&self.failing)
    }

    /// Queue `combined` unless it was visited or no string through it can be found. `false` once
    /// the search visited all it may.
    fn visit(
        &mut self,
        combined: Combined,
        reached_from: Option<(usize, char)>,
        queue: &mut VecDeque<usize>,
    ) -> bool {
        // A failing pattern that matched matches every longer string too.
        if combined.runs[self.matching.len()..]
            .iter()
            .any(|run| run.matched)
        {
            return true;
        }
        let Entry::Vacant(vacant) = self.visited.entry(combined.clone()) else {
            return true;
        };
        if self.visits.len() == SEARCH_STATES {
            return false;
        }
        vacant.insert(self.visits.len());
        queue.push_back(self.visits.len());
        self.visits.push(Visit {
            combined,
            reached_from,
        });
        true
    }

    /// Whether the string leading to `combined` is one the search looks for.
    fn accepts(&self, combined: &Combined) -> bool {
        let (matching, failing) = combined.runs.split_at(self.matching.len());
        self.matching
            .iter()
            .zip(matching)
            .all(|(automaton, run)| automaton.accepts_at_end(run, combined.before))
            && !self
                .failing
                .iter()
                .zip(failing)
                .any(|(automaton, run)| automaton.accepts_at_end(run, combined.before))
    }

    /// One character per class of characters every state of `combined` reads alike, or `None`
    /// once the search stepped through all it may.
    fn characters(&mut self, combined: &Combined) -> Option<Vec<char>> {
        let mut held = BTreeSet::new();
        for (position, (automaton, run)) in self.automata().zip(&combined.runs).enumerate() {
            for class in automaton.classes_ahead(run) {
                held.insert((position, class));
            }
        }
        let automata: Vec<&Automaton> = self.automata().collect();
        let held: Vec<&[(u32, u32)]> = held
            .into_iter()
            .map(|(position, class)| automata[position].classes[class].as_slice())
            .collect();
        let mut bounds = BTreeSet::from([0, LAST_CHARACTER + 1]);
        for &(first, last) in held.iter().copied().flatten() {
            bounds.insert(first);
            bounds.insert(last + 1);
        }
        let bounds: Vec<u32> = bounds.into_iter().collect();
        // Characters taken by the same states lead to the same combination, so one of them is read.
        let mut classes: AHashMap<Vec<bool>, char> = AHashMap::default();
        for window in bounds.windows(2) {
            let Some(character) = representative(window[0], window[1] - 1) else {
                continue;
            };
            let taken_by = held.iter().map(|ranges| takes(ranges, window[0])).collect();
            classes
                .entry(taken_by)
                .and_modify(|kept| {
                    if preference(character) < preference(*kept) {
                        *kept = character;
                    }
                })
                .or_insert(character);
        }
        let mut characters: Vec<char> = classes.into_values().collect();
        characters.sort_unstable_by_key(|character| (preference(*character), *character));
        self.steps = self.steps.checked_sub(characters.len())?;
        Some(characters)
    }

    /// The string read from the start to the combination at `index`.
    fn string_to(&self, mut index: usize) -> String {
        let mut reversed = Vec::new();
        while let Some((before, character)) = self.visits[index].reached_from {
            reversed.push(character);
            index = before;
        }
        reversed.into_iter().rev().collect()
    }
}

/// Whether `character` lies in one of `ranges`, sorted and apart.
fn takes(ranges: &[(u32, u32)], character: u32) -> bool {
    overlaps(ranges, character, character)
}

/// Whether a character from `first` to `last` lies in one of `ranges`, sorted and apart.
fn overlaps(ranges: &[(u32, u32)], first: u32, last: u32) -> bool {
    let after = ranges.partition_point(|(start, _)| *start <= last);
    after > 0 && first <= ranges[after - 1].1
}

/// The characters a found string is preferably written with, most preferred first.
const PREFERRED: [(u32, u32); 4] = [
    (0x61, 0x7A), // a-z
    (0x30, 0x39), // 0-9
    (0x20, 0x7E), // printable ASCII
    (0xA0, LAST_CHARACTER),
];

/// A character between `first` and `last`, the most preferred one there, or `None` where the
/// range holds only surrogates.
fn representative(first: u32, last: u32) -> Option<char> {
    PREFERRED
        .iter()
        .chain([&(first, last)])
        .find_map(|(start, end)| (first.max(*start)..=last.min(*end)).find_map(char::from_u32))
}

/// Where `character` stands among the preferred characters; lower is preferred.
fn preference(character: char) -> usize {
    let code = u32::from(character);
    PREFERRED
        .iter()
        .position(|(start, end)| (*start..=*end).contains(&code))
        .unwrap_or(PREFERRED.len())
}

#[cfg(test)]
mod tests {
    use hegel::{generators as gs, TestCase};
    use regex::Regex;
    use test_case::test_case;

    use super::{matches_no_string, string_matching, StringSearch};

    fn found(text: &str) -> StringSearch {
        StringSearch::Found(text.to_owned())
    }

    #[test_case(&["^[a-z]+$"], &["^[a-c]+$"], &found("d"); "a wider class")]
    #[test_case(&["^[a-c]+$"], &["^[a-z]+$"], &StringSearch::NoString; "a narrower class")]
    #[test_case(&["^[a-z]+$"], &["^[a-z]+$"], &StringSearch::NoString; "the same pattern")]
    #[test_case(&["^a"], &["^ab"], &found("a"); "a shorter prefix")]
    #[test_case(&["^ab"], &["^a"], &StringSearch::NoString; "a longer prefix")]
    #[test_case(&["a"], &["^a"], &found("ba"); "an unanchored search")]
    #[test_case(&["^(foo|bar)$"], &["^[a-z]{3}$"], &StringSearch::NoString; "alternatives of one length")]
    #[test_case(&["^[a-z]{3}$"], &["^(foo|bar)$"], &found("aaa"); "a class wider than alternatives")]
    #[test_case(&["^[0-9]{2,4}$"], &["^[0-9]+$"], &StringSearch::NoString; "a bounded repetition")]
    #[test_case(&["^[0-9]+$"], &["^[0-9]{2,4}$"], &found("0"); "an unbounded repetition")]
    #[test_case(&["^a", "b$"], &[], &found("ab"); "two patterns both matching")]
    #[test_case(&["^a$", "^b$"], &[], &StringSearch::NoString; "two patterns matching apart")]
    #[test_case(&["$^"], &[], &found(""); "both anchors on the empty string")]
    #[test_case(&[""], &["x*"], &StringSearch::NoString; "two patterns matching every string")]
    #[test_case(&[r"\bword"], &[], &found("word"); "a word boundary at the start")]
    #[test_case(&[r"a\b."], &[], &found("a "); "a word boundary between characters")]
    #[test_case(&[r"a\bb"], &[], &StringSearch::NoString; "a word boundary inside a word")]
    #[test_case(&[r"a\Bb"], &[], &found("ab"); "no word boundary inside a word")]
    #[test_case(&[r"a\B$"], &[], &StringSearch::NoString; "no word boundary at the end of a word")]
    #[test_case(&[r"^\b"], &[], &found("a"); "a word boundary beside the start anchor")]
    #[test_case(&[r"\b^a$\b"], &[], &found("a"); "word boundaries outside the anchors")]
    #[test_case(&[r"^\B$"], &[], &found(""); "no word boundary in the empty string")]
    #[test_case(&[r"\b\B"], &[], &StringSearch::NoString; "a word boundary and none at one position")]
    #[test_case(&[""], &[r"^(?:[^a]|a|\b)*$"], &StringSearch::NoString; "a word boundary as an alternative")]
    #[test_case(&[r"^a\b.$"], &[r"^a(?-u:\b).$"], &StringSearch::NoString; "an ASCII word boundary where a Unicode one is")]
    #[test_case(&[r"^a(?-u:\b).$"], &[r"^a\b.$"], &found("a\u{AA}"); "a letter outside ASCII after a word boundary")]
    #[test_case(&[r"\b{start}a"], &[], &StringSearch::Undecided; "the start of a word")]
    #[test_case(&["^(?:){1000000000}$"], &[], &found(""); "an empty part repeated many times")]
    #[test_case(&["^ab$"], &["a$"], &found("ab"); "an end anchor before the end")]
    #[test_case(&["a", "$^"], &[], &StringSearch::NoString; "both anchors on a longer string")]
    #[test_case(&["^a+$"], &["^a{0,2}$"], &found("aaa"); "one more than a bounded repetition")]
    #[test_case(&["^ab?c$"], &["b"], &found("ac"); "an optional part left out")]
    #[test_case(&["(?-u:[a-c])"], &["[ab]"], &found("c"); "a class of bytes")]
    #[test_case(&[r"^[\x00-\x1F]$"], &[], &found("\0"); "a class of control characters")]
    #[test_case(&[r"^[\x{E000}-\x{F8FF}]$"], &[r"[\x00-\x{D7FF}]"], &found("\u{E000}"); "classes on both sides of the surrogates")]
    #[test_case(&["("], &[], &StringSearch::Undecided; "an invalid pattern")]
    #[test_case(&["a"], &["("], &StringSearch::Undecided; "an invalid failing pattern")]
    #[test_case(&["^a{5000}$"], &[], &StringSearch::Undecided; "a part repeated past the states")]
    #[test_case(&["^(a{3000}|b)$"], &[], &StringSearch::Undecided; "a count past the states beside a short string")]
    #[test_case(&["^((a{1500}){2}|b)$"], &[], &StringSearch::Undecided; "nested counts past the states beside a short string")]
    // Telling the strings apart takes the last 13 characters, 2^13 combinations of states.
    #[test_case(&["^[ab]*a[ab]{12}$"], &["^[ab]{13,}$"], &StringSearch::Undecided; "more combinations than a search visits")]
    fn finds_a_string_matching_some_patterns_and_not_others(
        matching: &[&str],
        failing: &[&str],
        expected: &StringSearch,
    ) {
        assert_eq!(&string_matching(matching, failing), expected);
    }

    #[test_case("a", false; "a letter")]
    #[test_case("", false; "the empty pattern")]
    #[test_case("$^", false; "both anchors on the empty string")]
    #[test_case("a^", true; "a start anchor after a letter")]
    #[test_case("$a", true; "an end anchor before a letter")]
    #[test_case("(a^|b)", false; "an alternative that matches")]
    #[test_case("(a^|$b)", true; "alternatives that never match")]
    #[test_case("(a^)*b", false; "a part that never matches left out")]
    #[test_case("(a^)+b", true; "a part that never matches required")]
    #[test_case("a[^\\x{0}-\\x{10FFFF}]", true; "a class of no characters")]
    #[test_case(r"a\bb", true; "a word boundary inside a word")]
    #[test_case(r"a\Bb", false; "no word boundary inside a word")]
    #[test_case(r"\Ba", false; "no word boundary before a letter")]
    #[test_case(r"a\B$", true; "no word boundary at the end of a word")]
    #[test_case(r"X$\bY", true; "an end anchor before a word boundary and a letter")]
    #[test_case(r"\b\B", true; "a word boundary and none at one position")]
    #[test_case(r"(\b)*\B", false; "a repeated word boundary left out")]
    #[test_case(r"\b^a$\b", false; "word boundaries outside the anchors")]
    #[test_case(r"^\B$", false; "no word boundary in the empty string")]
    #[test_case(r"^\b$", true; "a word boundary in the empty string")]
    #[test_case(r"\b(?-u:\B)", false; "a Unicode word boundary where no ASCII one is")]
    #[test_case(r"[a-z]\b(?-u:\B)", true; "a Unicode word boundary where no ASCII one is, after an ASCII letter")]
    #[test_case("(", false; "an invalid pattern")]
    #[test_case(r"\b{start}a^", false; "the start of a word")]
    #[test_case("^a{5000}b^", false; "a part repeated past the states")]
    #[test_case("^[ab]*a[ab]{12}c^", true; "more combinations than a search visits")]
    fn tells_patterns_matching_no_string(pattern: &str, expected: bool) {
        assert_eq!(matches_no_string(pattern), expected);
    }

    #[hegel::test(test_cases = 5_000)]
    fn matches_no_string_agrees_with_the_search(tc: TestCase) {
        let pattern = draw_pattern(&tc, 4);
        assert_eq!(
            matches_no_string(&pattern),
            string_matching(&[&pattern], &[]) == StringSearch::NoString,
            "{pattern:?}"
        );
    }

    fn draw_pattern(tc: &TestCase, depth: u8) -> String {
        let nested = if depth == 0 { 0 } else { 3 };
        match tc.draw(gs::integers::<u8>().max_value(2 + nested)) {
            0..=2 => tc
                .draw(gs::sampled_from(vec![
                    "a",
                    "b",
                    "ab",
                    "[ab]",
                    "[^a]",
                    ".",
                    "(?s:.)",
                    "(?-u:[bc])",
                    "^",
                    "$",
                    r"\b",
                    r"\B",
                    r"(?-u:\b)",
                    r"(?-u:\B)",
                    "",
                ]))
                .to_owned(),
            3 => draw_pattern(tc, depth - 1) + &draw_pattern(tc, depth - 1),
            4 => format!(
                "({}|{})",
                draw_pattern(tc, depth - 1),
                draw_pattern(tc, depth - 1)
            ),
            _ => format!(
                "({}){}",
                draw_pattern(tc, depth - 1),
                tc.draw(gs::sampled_from(vec![
                    "*", "+", "?", "{2}", "{1,2}", "{2,}"
                ]))
            ),
        }
    }

    fn draw_patterns(tc: &TestCase) -> Vec<String> {
        let count = tc.draw(gs::integers::<u8>().max_value(2));
        (0..count).map(|_| draw_pattern(tc, 3)).collect()
    }

    /// Every string of up to `length` characters the drawn patterns tell apart, shortest first.
    fn strings_up_to(length: usize) -> Vec<String> {
        let mut strings = vec![String::new()];
        let mut start = 0;
        for _ in 0..length {
            let end = strings.len();
            for index in start..end {
                for character in ['a', 'b', 'c', 'd', ' ', '\n', '\u{E9}'] {
                    strings.push(format!("{}{character}", strings[index]));
                }
            }
            start = end;
        }
        strings
    }

    #[hegel::test(test_cases = 2_000)]
    fn agrees_with_the_regex_engine(tc: TestCase) {
        let matching = draw_patterns(&tc);
        let failing = draw_patterns(&tc);
        let compile = |patterns: &[String]| -> Vec<Regex> {
            patterns
                .iter()
                .map(|pattern| Regex::new(pattern).expect("a valid pattern"))
                .collect()
        };
        let (matching_regexes, failing_regexes) = (compile(&matching), compile(&failing));
        // `is_match` misses the match that `find` returns for `[^a]|(?-u:\B)` in "a\u{E9}a"
        let has_match = |regex: &Regex, text: &str| regex.find(text).is_some();
        let is_such = |text: &str| {
            matching_regexes.iter().all(|regex| has_match(regex, text))
                && !failing_regexes.iter().any(|regex| has_match(regex, text))
        };
        let shortest = strings_up_to(4).into_iter().find(|text| is_such(text));
        let matching: Vec<&str> = matching.iter().map(String::as_str).collect();
        let failing: Vec<&str> = failing.iter().map(String::as_str).collect();
        match string_matching(&matching, &failing) {
            StringSearch::Found(text) => {
                assert!(is_such(&text), "{text:?} is not such a string");
                if let Some(shortest) = shortest {
                    assert_eq!(text.chars().count(), shortest.chars().count());
                }
            }
            StringSearch::NoString => assert_eq!(shortest, None),
            StringSearch::Undecided => panic!("undecided"),
        }
    }
}
