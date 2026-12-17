use jsonschema_value::{Json, Node, Object, SerdeJson};
use serde_json::Value;

use crate::{
    node::{element, NodeOf},
    path::{JsonPointerNode, JsonPointerSegment},
    resource::unescape_segment,
};

#[derive(Debug, Clone, Default)]
pub(crate) struct ParsedPointer {
    pub(crate) segments: Vec<ParsedPointerSegment>,
}

impl ParsedPointer {
    pub(crate) fn from_json_pointer(pointer: &str) -> Option<Self> {
        if pointer.is_empty() {
            return Some(Self::default());
        }
        if !pointer.starts_with('/') {
            return None;
        }

        let mut segments = Vec::new();
        for token in pointer.split('/').skip(1).map(unescape_segment) {
            if let Some(index) = parse_index(&token) {
                segments.push(ParsedPointerSegment::Index(index));
            } else {
                segments.push(ParsedPointerSegment::Key(
                    token.into_owned().into_boxed_str(),
                ));
            }
        }
        Some(Self { segments })
    }

    pub(crate) fn from_pointer_node(path: &JsonPointerNode<'_, '_>) -> Self {
        let mut segments = Vec::new();
        let mut head = path;

        while let Some(parent) = head.parent() {
            segments.push(match head.segment() {
                JsonPointerSegment::Key(key) => ParsedPointerSegment::Key(key.as_ref().into()),
                JsonPointerSegment::Index(idx) => ParsedPointerSegment::Index(*idx),
            });
            head = parent;
        }

        segments.reverse();
        Self { segments }
    }

    pub(crate) fn lookup<'a>(&self, document: &'a Value) -> Option<&'a Value> {
        self.segments
            .iter()
            .try_fold(document, |target, token| token.step::<SerdeJson>(&target))
    }
}

#[derive(Debug, Clone)]
pub(crate) enum ParsedPointerSegment {
    Key(Box<str>),
    Index(usize),
}

impl ParsedPointerSegment {
    /// The child of `target` this segment names.
    #[inline]
    pub(crate) fn step<'a, J: Json>(&self, target: &NodeOf<'a, J>) -> Option<NodeOf<'a, J>> {
        match self {
            ParsedPointerSegment::Key(key) => target.as_object()?.member(key),
            ParsedPointerSegment::Index(index) => match target.as_object() {
                // A numeric token also names an object member, e.g. `/responses/200`
                Some(object) => object.member(itoa::Buffer::new().format(*index)),
                None => element::<J>(target, *index),
            },
        }
    }
}

/// Look up a value by a JSON Pointer.
///
/// Same lookup as `serde_json::Value::pointer`.
#[must_use]
pub fn pointer<'a>(document: &'a Value, pointer: &str) -> Option<&'a Value> {
    pointer_node::<SerdeJson>(document, pointer)
}

/// [`pointer`] for a node of `J`.
pub(crate) fn pointer_node<'a, J: Json>(
    document: NodeOf<'a, J>,
    pointer: &str,
) -> Option<NodeOf<'a, J>> {
    if pointer.is_empty() {
        return Some(document);
    }
    if !pointer.starts_with('/') {
        return None;
    }
    pointer.split('/').skip(1).map(unescape_segment).try_fold(
        document,
        |target, token| match target.as_object() {
            Some(object) => object.member(&token),
            None => parse_index(&token).and_then(|index| element::<J>(&target, index)),
        },
    )
}

#[must_use]
pub fn parse_index(s: &str) -> Option<usize> {
    if s.starts_with('+') || (s.starts_with('0') && s.len() != 1) {
        return None;
    }
    s.parse().ok()
}
