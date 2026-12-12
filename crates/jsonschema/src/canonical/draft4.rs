//! Reading a schema of a later draft in Draft 4 terms.

use std::sync::Arc;

use serde_json::Number;

use crate::{
    canonical::{
        algebra,
        context::CanonicalizationContext,
        emit,
        ir::{
            type_set_schema, BoundInteger, BoundNumber, BoundRational, Divisors, IntegerLeaf,
            NumberLeaf, Schema, SchemaKind,
        },
        rename::{self, Replacement},
    },
    types::JsonType,
};

/// `schema`, written under a draft that counts `1.0` as an integer, accepting the same values under
/// Draft 4, which does not.
/// ```text
/// e.g.  draft 7: {"type": "integer", "minimum": 0}
///       =>  draft 4: {"type": "number", "multipleOf": 1, "minimum": 0}
/// ```
pub(crate) fn under_draft4(schema: &Schema, draft4: &CanonicalizationContext) -> Schema {
    rename::replace_references(schema, &IntegersAsNumbers { draft4 })
}

/// The numbers a draft counting `1.0` as an integer calls integers, said under Draft 4.
pub(crate) fn integer_valued_numbers(draft4: &CanonicalizationContext) -> Schema {
    IntegersAsNumbers { draft4 }.as_number(&IntegerLeaf::default())
}

/// Whether `kind` itself, under Draft 4, accepts one of `1` and `1.0` and not the other.
pub(crate) fn tells_integers_apart(kind: &SchemaKind) -> bool {
    match kind {
        SchemaKind::Integer(_) => true,
        SchemaKind::TypedGroup { ty, .. } => *ty == JsonType::Integer,
        SchemaKind::MultiType(set) => {
            set.contains(JsonType::Integer) && !set.contains(JsonType::Number)
        }
        SchemaKind::Number(leaf) => leaf.get().excludes_integers,
        SchemaKind::String(_)
        | SchemaKind::Array(_)
        | SchemaKind::Object(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::AnyOf(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => false,
    }
}

/// Whether `schema` or anything below it tells `1` from `1.0`.
pub(crate) fn tells_integers_apart_anywhere(schema: &Schema) -> bool {
    let mut pending = vec![schema];
    while let Some(schema) = pending.pop() {
        if tells_integers_apart(schema.kind()) {
            return true;
        }
        emit::list_subschemas(schema.kind(), &mut pending);
    }
    false
}

struct IntegersAsNumbers<'a> {
    draft4: &'a CanonicalizationContext,
}

impl IntegersAsNumbers<'_> {
    fn as_number(&self, leaf: &IntegerLeaf) -> Schema {
        let end = |bound: &BoundInteger| BoundNumber::new(&bound.to_number(), true);
        let whole = BoundRational::new(&Number::from(1)).expect("one is a representable divisor");
        algebra::number_leaf(
            NumberLeaf {
                minimum: leaf.bounds.minimum.as_ref().map(end),
                maximum: leaf.bounds.maximum.as_ref().map(end),
                multiple_of: leaf.multiple_of.clone().intersect(Divisors::one(whole)),
                not_multiple_of: leaf.not_multiple_of.clone(),
                excludes_integers: false,
            },
            self.draft4,
        )
    }
}

impl Replacement for IntegersAsNumbers<'_> {
    fn reference(&self, _: &Arc<str>) -> Option<Schema> {
        None
    }

    fn integer_type(&self, schema: &Schema) -> Option<Schema> {
        match schema.kind() {
            SchemaKind::Integer(leaf) => Some(self.as_number(leaf.get())),
            SchemaKind::MultiType(set) if set.contains(JsonType::Integer) => {
                let rest = set.remove(JsonType::Integer);
                let whole = self.as_number(&IntegerLeaf::default());
                Some(if rest.is_empty() {
                    whole
                } else {
                    algebra::union(vec![type_set_schema(rest), whole], self.draft4)
                })
            }
            SchemaKind::MultiType(_)
            | SchemaKind::TypedGroup { .. }
            | SchemaKind::String(_)
            | SchemaKind::Number(_)
            | SchemaKind::Array(_)
            | SchemaKind::Object(_)
            | SchemaKind::Const(_)
            | SchemaKind::Enum(_)
            | SchemaKind::Not(_)
            | SchemaKind::AllOf(_)
            | SchemaKind::AnyOf(_)
            | SchemaKind::OneOf(_)
            | SchemaKind::Reference(_)
            | SchemaKind::True
            | SchemaKind::False
            | SchemaKind::Raw(_) => None,
        }
    }

    fn all_of(&self, branches: Vec<Schema>) -> Schema {
        branches
            .into_iter()
            .reduce(|left, right| algebra::intersect(left, right, self.draft4))
            .expect("an `allOf` holds branches")
    }

    fn any_of(&self, branches: Vec<Schema>) -> Schema {
        algebra::union(branches, self.draft4)
    }
}
