use crate::codegen::emit::ValueEmitter;
use referencing::{Draft, Vocabulary};
use serde_json::{Map, Value};

use crate::context::CompileContext;

/// Draft-dependent keyword and format availability.
pub(crate) trait DraftExt {
    fn supports_adjacent_validation(self) -> bool;
    fn supports_const_keyword(self) -> bool;
    fn supports_dependent_schemas_keyword(self) -> bool;
    fn supports_dependent_required_keyword(self) -> bool;
    fn supports_prefix_items_keyword(self) -> bool;
    fn supports_recursive_ref_keyword(self) -> bool;
    fn supports_if_then_else_keyword(self) -> bool;
    fn supports_dynamic_ref_keyword(self) -> bool;
    fn supports_property_names_keyword(self) -> bool;
    fn supports_content_validation_keywords(self) -> bool;
    fn supports_draft6_plus_formats(self) -> bool;
    fn supports_draft7_plus_formats(self) -> bool;
    fn supports_draft201909_plus_formats(self) -> bool;
    fn supports_contains_keyword(self) -> bool;
    fn supports_contains_bounds_keyword(self) -> bool;
}

impl DraftExt for Draft {
    #[inline]
    fn supports_adjacent_validation(self) -> bool {
        !matches!(self, Draft::Draft4 | Draft::Draft6 | Draft::Draft7)
    }

    #[inline]
    fn supports_const_keyword(self) -> bool {
        !matches!(self, Draft::Draft4)
    }

    #[inline]
    fn supports_dependent_schemas_keyword(self) -> bool {
        matches!(
            self,
            Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
        )
    }

    #[inline]
    fn supports_dependent_required_keyword(self) -> bool {
        matches!(
            self,
            Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
        )
    }

    #[inline]
    fn supports_prefix_items_keyword(self) -> bool {
        matches!(self, Draft::Draft202012 | Draft::Unknown)
    }

    #[inline]
    fn supports_recursive_ref_keyword(self) -> bool {
        matches!(self, Draft::Draft201909)
    }

    #[inline]
    fn supports_if_then_else_keyword(self) -> bool {
        matches!(
            self,
            Draft::Draft7 | Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
        )
    }

    #[inline]
    fn supports_dynamic_ref_keyword(self) -> bool {
        matches!(self, Draft::Draft202012 | Draft::Unknown)
    }

    #[inline]
    fn supports_property_names_keyword(self) -> bool {
        !matches!(self, Draft::Draft4)
    }

    #[inline]
    fn supports_content_validation_keywords(self) -> bool {
        self == Draft::Draft7
    }

    #[inline]
    fn supports_draft6_plus_formats(self) -> bool {
        matches!(
            self,
            Draft::Draft6
                | Draft::Draft7
                | Draft::Draft201909
                | Draft::Draft202012
                | Draft::Unknown
        )
    }

    #[inline]
    fn supports_draft7_plus_formats(self) -> bool {
        matches!(
            self,
            Draft::Draft7 | Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
        )
    }

    #[inline]
    fn supports_draft201909_plus_formats(self) -> bool {
        matches!(
            self,
            Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
        )
    }

    #[inline]
    fn supports_contains_keyword(self) -> bool {
        !matches!(self, Draft::Draft4)
    }

    #[inline]
    fn supports_contains_bounds_keyword(self) -> bool {
        matches!(
            self,
            Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
        )
    }
}

/// Vocabulary-gated availability: depends on the active meta-schema, not the draft alone.
impl<E: ValueEmitter> CompileContext<'_, E> {
    fn has_vocabulary(&self, vocabulary: &Vocabulary) -> bool {
        if self.draft < Draft::Draft201909 || vocabulary == &Vocabulary::Core {
            true
        } else {
            self.vocabularies.contains(vocabulary)
        }
    }

    /// The meta-schema requires `format` to be an assertion.
    #[inline]
    pub(crate) fn asserts_formats_by_dialect(&self) -> bool {
        // Not `has_vocabulary`: that reports every vocabulary as present below Draft 2019-09.
        // Draft 2019-09 writes the requirement as its Format vocabulary declared `true`.
        self.vocabularies.contains(&Vocabulary::FormatAssertion)
            || self.vocabularies.contains(&Vocabulary::Format)
    }

    #[inline]
    pub(crate) fn supports_validation_vocabulary(&self) -> bool {
        self.has_vocabulary(&Vocabulary::Validation)
    }

    #[inline]
    pub(crate) fn supports_applicator_vocabulary(&self) -> bool {
        self.has_vocabulary(&Vocabulary::Applicator)
    }

    /// Whether the active vocabularies give `keyword`, one the draft knows, any effect.
    pub(crate) fn keyword_in_vocabulary(&self, keyword: &str) -> bool {
        let vocabulary = match keyword {
            "additionalItems"
            | "additionalProperties"
            | "allOf"
            | "anyOf"
            | "contains"
            | "dependencies"
            | "dependentSchemas"
            | "if"
            | "items"
            | "not"
            | "oneOf"
            | "patternProperties"
            | "prefixItems"
            | "properties"
            | "propertyNames" => Vocabulary::Applicator,
            "const" | "dependentRequired" | "enum" | "exclusiveMaximum" | "exclusiveMinimum"
            | "maxItems" | "maxLength" | "maxProperties" | "maximum" | "minItems" | "minLength"
            | "minProperties" | "minimum" | "multipleOf" | "pattern" | "required" | "type"
            | "uniqueItems" => Vocabulary::Validation,
            "contentEncoding" | "contentMediaType" | "contentSchema" => Vocabulary::Content,
            "unevaluatedItems" => return self.supports_unevaluated_items(),
            "unevaluatedProperties" => return self.supports_unevaluated_properties(),
            _ => return true,
        };
        self.has_vocabulary(&vocabulary)
    }

    /// The value of `keyword` in `schema`, unless the draft or vocabularies of `schema` ignore it.
    pub(crate) fn keyword<'s>(
        &self,
        schema: &'s Map<String, Value>,
        keyword: &str,
    ) -> Option<&'s Value> {
        let value = schema.get(keyword)?;
        // Drafts 4-7 ignore every keyword beside `$ref`
        if keyword != "$ref"
            && !self.draft.supports_adjacent_validation()
            && schema.contains_key("$ref")
        {
            return None;
        }
        (self.draft.is_known_keyword(keyword) && self.keyword_in_vocabulary(keyword))
            .then_some(value)
    }

    #[inline]
    pub(crate) fn supports_unevaluated_items(&self) -> bool {
        match self.draft {
            Draft::Draft201909 => self.supports_applicator_vocabulary(),
            Draft::Draft202012 | Draft::Unknown => self.has_vocabulary(&Vocabulary::Unevaluated),
            _ => false,
        }
    }

    #[inline]
    pub(crate) fn supports_unevaluated_properties(&self) -> bool {
        match self.draft {
            Draft::Draft201909 => self.supports_applicator_vocabulary(),
            Draft::Draft202012 | Draft::Unknown => self.has_vocabulary(&Vocabulary::Unevaluated),
            _ => false,
        }
    }
}
