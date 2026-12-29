//! Which keywords of a schema object apply under its draft, and where they hold subschemas.

use std::iter;

use referencing::Draft;
use serde_json::{Map, Value};

/// A keyword that applies the schema it refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ReferenceKeyword {
    Ref,
    DynamicRef,
    RecursiveRef,
}

impl ReferenceKeyword {
    pub(crate) const ALL: [Self; 3] = [Self::Ref, Self::DynamicRef, Self::RecursiveRef];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Ref => "$ref",
            Self::DynamicRef => "$dynamicRef",
            Self::RecursiveRef => "$recursiveRef",
        }
    }

    /// The reference that `map`, a schema object of `draft`, holds under this keyword.
    pub(crate) fn read(self, map: &Map<String, Value>, draft: Draft) -> Option<&str> {
        if self.is_read(draft) {
            map.get(self.name())?.as_str()
        } else {
            None
        }
    }

    fn is_read(self, draft: Draft) -> bool {
        match self {
            Self::Ref => true,
            Self::DynamicRef => matches!(draft, Draft::Draft202012 | Draft::Unknown),
            Self::RecursiveRef => draft == Draft::Draft201909,
        }
    }
}

/// The references a schema object of `draft` holds, each with its keyword.
pub(crate) fn references(
    map: &Map<String, Value>,
    draft: Draft,
) -> impl Iterator<Item = (ReferenceKeyword, &str)> {
    ReferenceKeyword::ALL
        .into_iter()
        .filter_map(move |keyword| Some((keyword, keyword.read(map, draft)?)))
}

/// Whether the `$ref` of a schema object of `draft` replaces the keywords beside it.
pub(crate) fn ref_replaces_siblings(map: &Map<String, Value>, draft: Draft) -> bool {
    matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7)
        && map.get("$ref").is_some_and(Value::is_string)
}

/// Whether a validator of `draft` reads `keyword`. Meta-schemas also list keywords that are kept
/// for older documents or only annotate.
pub(crate) fn is_read(keyword: &str, draft: Draft) -> bool {
    match keyword {
        "$recursiveRef" | "$recursiveAnchor" => ReferenceKeyword::RecursiveRef.is_read(draft),
        "additionalItems" => !matches!(draft, Draft::Draft202012 | Draft::Unknown),
        "contentEncoding" | "contentMediaType" => draft == Draft::Draft7,
        "contentSchema" => false,
        _ => draft.is_known_keyword(keyword),
    }
}

/// The keyword that `keyword` says nothing without.
pub(crate) fn needed_by(keyword: &str) -> Option<&'static str> {
    match keyword {
        "additionalItems" => Some("items"),
        "minContains" | "maxContains" => Some("contains"),
        "then" | "else" => Some("if"),
        _ => None,
    }
}

/// Whether `map` holds what `keyword` says nothing without. `items` has to be a tuple.
pub(crate) fn has_what_it_needs(keyword: &str, map: &Map<String, Value>) -> bool {
    needed_by(keyword).is_none_or(|needed| {
        map.get(needed)
            .is_some_and(|value| needed != "items" || value.is_array())
    })
}

/// Whether the keyword of a tuple is `prefixItems` in `draft`, rather than an array under `items`.
pub(crate) fn tuple_is_prefix_items(draft: Draft) -> bool {
    matches!(draft, Draft::Draft202012 | Draft::Unknown)
}

/// Whether `contains` annotates the items it matches, which `unevaluatedItems` then skips. Before
/// 2020-12 it annotates none. A document of an unknown dialect stays raw and is never parsed.
pub(crate) fn contains_evaluates_items(draft: Draft) -> bool {
    draft == Draft::Draft202012
}

/// What a keyword applies the subschemas it holds to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppliedTo {
    /// The value the keyword itself reads.
    SameValue,
    /// A part of that value: an item, a property or a property name.
    PartOfValue,
    /// Nothing: only references lead to these subschemas.
    Nothing,
}

/// How a keyword holds subschemas.
#[derive(Clone, Copy)]
enum Holds {
    One,
    Each,
    Named,
}

/// The subschemas that the keywords of `map`, a schema object of `draft`, hold.
pub(crate) fn subschemas(
    map: &Map<String, Value>,
    draft: Draft,
) -> impl Iterator<Item = (AppliedTo, &Value)> {
    let replaces_siblings = ref_replaces_siblings(map, draft);
    map.iter()
        .filter(move |(key, _)| !replaces_siblings || *key == "definitions")
        .filter(move |(key, _)| is_read(key, draft))
        .filter_map(|(key, entry)| {
            let (holds, applied_to) = match key.as_str() {
                "not" | "if" | "then" | "else" => (Holds::One, AppliedTo::SameValue),
                "allOf" | "anyOf" | "oneOf" => (Holds::Each, AppliedTo::SameValue),
                "dependencies" | "dependentSchemas" => (Holds::Named, AppliedTo::SameValue),
                "items" if entry.is_array() => (Holds::Each, AppliedTo::PartOfValue),
                "prefixItems" => (Holds::Each, AppliedTo::PartOfValue),
                "additionalItems" if !has_what_it_needs(key, map) => {
                    (Holds::One, AppliedTo::Nothing)
                }
                "items"
                | "additionalItems"
                | "contains"
                | "unevaluatedItems"
                | "additionalProperties"
                | "propertyNames"
                | "unevaluatedProperties" => (Holds::One, AppliedTo::PartOfValue),
                "properties" | "patternProperties" => (Holds::Named, AppliedTo::PartOfValue),
                "$defs" | "definitions" => (Holds::Named, AppliedTo::Nothing),
                _ => return None,
            };
            let held: Box<dyn Iterator<Item = &Value>> = match (holds, entry) {
                (Holds::One, value) => Box::new(iter::once(value)),
                (Holds::Each, Value::Array(items)) => Box::new(items.iter()),
                (Holds::Named, Value::Object(entries)) => Box::new(entries.values()),
                (Holds::Each | Holds::Named, _) => return None,
            };
            Some(held.map(move |subschema| (applied_to, subschema)))
        })
        .flatten()
        .filter(|(_, subschema)| subschema.is_object() || subschema.is_boolean())
}
