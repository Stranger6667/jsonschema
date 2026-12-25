use std::borrow::Cow;

use serde_json::Value;

/// JSON Pointer segments walked since the last subresource boundary.
pub(crate) struct Segments<'a>(Vec<Step<'a>>);

#[derive(Clone)]
struct Step<'a> {
    segment: Segment<'a>,
    /// What the segment leads to.
    value: &'a Value,
}

impl<'a> Segments<'a> {
    pub(crate) fn new() -> Self {
        Self(Vec::new())
    }

    pub(crate) fn push(&mut self, segment: impl Into<Segment<'a>>, value: &'a Value) {
        self.0.push(Step {
            segment: segment.into(),
            value,
        });
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Segment<'a>> {
        self.0.iter().map(|step| &step.segment)
    }

    /// The last value `matches` accepts, with the segments after it.
    pub(crate) fn split_at_last(
        &self,
        matches: impl Fn(&Value) -> bool,
    ) -> Option<(&'a Value, Self)> {
        let index = self.0.iter().rposition(|step| matches(step.value))?;
        Some((self.0[index].value, Self(self.0[index + 1..].to_vec())))
    }
}

/// Represents a single segment in a JSON pointer.
#[derive(Debug, PartialEq, Eq, Clone)]
pub(crate) enum Segment<'a> {
    /// A string key for object properties.
    Key(Cow<'a, str>),
    /// A numeric index for array elements.
    Index(usize),
}

impl<'a> From<Cow<'a, str>> for Segment<'a> {
    fn from(value: Cow<'a, str>) -> Self {
        Segment::Key(value)
    }
}

impl From<usize> for Segment<'_> {
    fn from(value: usize) -> Self {
        Segment::Index(value)
    }
}
