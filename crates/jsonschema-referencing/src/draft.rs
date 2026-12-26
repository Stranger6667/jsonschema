use core::{convert::Infallible, ops::ControlFlow};

use serde_json::{Map, Value};

use crate::{
    anchor,
    path::{write_escaped_str, write_index, JsonPointerSegment},
    spec::{self, draft201909, draft202012, draft4, draft6, draft7, ObjectAnalysis},
    vocabularies::{VocabularySet, DRAFT_2019_09_VOCABULARIES, DRAFT_2020_12_VOCABULARIES},
    Anchor, Resource, ResourceRef, Segments,
};

/// JSON Schema specification versions.
#[non_exhaustive]
#[derive(Debug, Default, PartialEq, Copy, Clone, Hash, Eq, PartialOrd, Ord)]
pub enum Draft {
    /// JSON Schema Draft 4
    Draft4,
    /// JSON Schema Draft 6
    Draft6,
    /// JSON Schema Draft 7
    Draft7,
    /// JSON Schema Draft 2019-09
    Draft201909,
    /// JSON Schema Draft 2020-12
    #[default]
    Draft202012,
    /// A `$schema` naming a meta-schema other than the bundled drafts; handled with Draft
    /// 2020-12 rules.
    #[doc(hidden)]
    Unknown,
}

impl Draft {
    /// Wraps `contents` in a [`Resource`] tagged with this draft version.
    #[must_use]
    pub fn create_resource(self, contents: Value) -> Resource {
        Resource::new(contents, self)
    }
    /// Wraps a reference to `contents` in a [`ResourceRef`] tagged with this draft version.
    #[must_use]
    pub fn create_resource_ref(self, contents: &Value) -> ResourceRef<'_> {
        ResourceRef::new(contents, self)
    }
    /// Detect a draft from a `$schema` URI string.
    ///
    /// Accepts the URI with or without a trailing `#`. An Open API dialect builds on Draft 2020-12.
    /// Returns `Draft::Unknown` for custom/unknown meta-schema URIs.
    #[must_use]
    pub fn from_schema_uri(uri: &str) -> Draft {
        match uri.trim_end_matches('#') {
            // Accept both HTTPS and HTTP for all known drafts
            "https://json-schema.org/draft/2020-12/schema"
            | "http://json-schema.org/draft/2020-12/schema" => Draft::Draft202012,
            "https://json-schema.org/draft/2019-09/schema"
            | "http://json-schema.org/draft/2019-09/schema" => Draft::Draft201909,
            "https://json-schema.org/draft-07/schema"
            | "http://json-schema.org/draft-07/schema" => Draft::Draft7,
            "https://json-schema.org/draft-06/schema"
            | "http://json-schema.org/draft-06/schema" => Draft::Draft6,
            "https://json-schema.org/draft-04/schema"
            | "http://json-schema.org/draft-04/schema" => Draft::Draft4,
            // The version-less URI names whichever draft is current rather than a custom meta-schema.
            "https://json-schema.org/schema" | "http://json-schema.org/schema" => Draft::default(),
            uri if spec::openapi::is_dialect(uri) => Draft::Draft202012,
            // Registry building rejects a custom `$schema` absent from the registry
            _ => Draft::Unknown,
        }
    }
    /// Detect the draft of `contents` from its `$schema`.
    ///
    /// Without a string `$schema`, returns `self`.
    ///
    /// Returns `Draft::Unknown` for custom/unknown `$schema` values.
    /// Registry building rejects a custom `$schema` absent from the registry.
    #[must_use]
    pub fn detect(self, contents: &Value) -> Draft {
        if let Some(uri) = contents
            .as_object()
            .and_then(|contents| contents.get("$schema"))
            .and_then(|schema| schema.as_str())
        {
            Draft::from_schema_uri(uri)
        } else {
            self
        }
    }
    /// Returns the schema identifier keyword used by this draft.
    #[must_use]
    pub const fn id_keyword(self) -> &'static str {
        match self {
            Draft::Draft4 => "id",
            Draft::Draft6
            | Draft::Draft7
            | Draft::Draft201909
            | Draft::Draft202012
            | Draft::Unknown => "$id",
        }
    }
    /// The identifier `contents` declares for itself under the rules of this draft.
    ///
    /// `None` when it declares none, including when the draft reads the value as an anchor or
    /// ignores it beside `$ref`.
    #[must_use]
    pub fn id_of(self, contents: &Value) -> Option<&str> {
        match self {
            Draft::Draft4 => spec::ids::legacy_id(contents),
            Draft::Draft6 | Draft::Draft7 => spec::ids::legacy_dollar_id(contents),
            Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown => {
                spec::ids::dollar_id(contents)
            }
        }
    }

    /// Whether the identifier of `contents` is a URI with an anchor in the schema it names.
    pub(crate) fn has_anchor_in_id(self, contents: &Value) -> bool {
        self.id_of(contents).is_some()
            && match self {
                Draft::Draft4 | Draft::Draft6 | Draft::Draft7 => {
                    self.anchors(contents).next().is_some()
                }
                Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown => false,
            }
    }

    pub fn subresources_of(self, contents: &Value) -> impl Iterator<Item = &Value> {
        match contents.as_object() {
            Some(schema) => {
                let object_iter = match self {
                    Draft::Draft4 => draft4::object_iter,
                    Draft::Draft6 => draft6::object_iter,
                    Draft::Draft7 => draft7::object_iter,
                    Draft::Draft201909 => draft201909::object_iter,
                    Draft::Draft202012 | Draft::Unknown => draft202012::object_iter,
                };
                draft202012::ChildIter::Object(schema.iter().flat_map(object_iter))
            }
            None => draft202012::ChildIter::Empty,
        }
    }
    /// The direct subschemas of `contents`, each with its JSON Pointer relative to `contents`.
    ///
    /// ```
    /// use referencing::Draft;
    /// use serde_json::json;
    ///
    /// let schema = json!({"properties": {"a/b": {"type": "string"}, "c": {}}});
    /// let locations = Draft::Draft202012.subresource_locations(&schema);
    /// assert_eq!(
    ///     locations,
    ///     [
    ///         (&json!({"type": "string"}), "/properties/a~1b".to_string()),
    ///         (&json!({}), "/properties/c".to_string()),
    ///     ]
    /// );
    /// ```
    #[must_use]
    pub fn subresource_locations(self, contents: &Value) -> Vec<(&Value, String)> {
        let mut locations = Vec::new();
        if let Some(object) = contents.as_object() {
            let Ok(()) = self.walk_children(object, &mut |key, segment, child, _| {
                let mut pointer = String::new();
                push_child_segments(&mut pointer, key, segment);
                locations.push((child, pointer));
                Ok::<(), Infallible>(())
            });
        }
        locations
    }
    pub(crate) fn analyze_object(self, contents: &Map<String, Value>) -> ObjectAnalysis<'_> {
        match self {
            Draft::Draft4 => spec::analyze_object_classic(contents, "id"),
            Draft::Draft6 | Draft::Draft7 => spec::analyze_object_classic(contents, "$id"),
            Draft::Draft201909 => spec::analyze_object_modern(contents, false),
            Draft::Draft202012 | Draft::Unknown => spec::analyze_object_modern(contents, true),
        }
    }
    pub(crate) fn walk_children<'a, E>(
        self,
        contents: &'a Map<String, Value>,
        f: &mut impl FnMut(&'a str, Option<JsonPointerSegment<'a>>, &'a Value, Draft) -> Result<(), E>,
    ) -> Result<(), E> {
        match self {
            Draft::Draft4 => spec::walk_children(contents, self, draft4::children, f),
            Draft::Draft6 => spec::walk_children(contents, self, draft6::children, f),
            Draft::Draft7 => spec::walk_children(contents, self, draft7::children, f),
            Draft::Draft201909 => spec::walk_children(contents, self, draft201909::children, f),
            Draft::Draft202012 | Draft::Unknown => {
                spec::walk_children(contents, self, draft202012::children, f)
            }
        }
    }
    /// How the value of `key` holds subschemas in a schema object of this draft.
    pub(crate) fn children(self, key: &str, value: &Value) -> spec::Children {
        match self {
            Draft::Draft4 => draft4::children(key, value),
            Draft::Draft6 => draft6::children(key, value),
            Draft::Draft7 => draft7::children(key, value),
            Draft::Draft201909 => draft201909::children(key, value),
            Draft::Draft202012 | Draft::Unknown => draft202012::children(key, value),
        }
    }
    pub(crate) fn anchors(self, contents: &Value) -> impl Iterator<Item = Anchor<'_>> {
        match self {
            Draft::Draft4 => anchor::legacy_anchor_in_id(self, contents),
            Draft::Draft6 | Draft::Draft7 => anchor::legacy_anchor_in_dollar_id(self, contents),
            Draft::Draft201909 => anchor::anchor_2019(self, contents),
            Draft::Draft202012 | Draft::Unknown => anchor::anchor(self, contents),
        }
    }
    /// The JSON Pointer, relative to `contents`, of the subschema that declares the anchor `name`.
    ///
    /// Only subschemas of `contents` are searched, each by the rules of its own draft. One with an
    /// identifier of its own is left out with everything below it: its anchors belong to another
    /// resource.
    ///
    /// ```
    /// use referencing::Draft;
    /// use serde_json::json;
    ///
    /// let schema = json!({"$defs": {"Pet": {"$anchor": "pet"}}});
    /// let location = Draft::Draft202012.anchor_location(&schema, "pet");
    /// assert_eq!(location.as_deref(), Some("/$defs/Pet"));
    /// ```
    #[must_use]
    pub fn anchor_location(self, contents: &Value, name: &str) -> Option<String> {
        match self.walk_anchors(contents, &mut |anchor, pointer| {
            if anchor == name {
                ControlFlow::Break(pointer.to_owned())
            } else {
                ControlFlow::Continue(())
            }
        }) {
            ControlFlow::Break(pointer) => Some(pointer),
            ControlFlow::Continue(()) => None,
        }
    }
    /// Every anchor `contents` declares, each with the JSON Pointer, relative to `contents`, of the
    /// subschema that declares it.
    ///
    /// The search is that of [`anchor_location`](Self::anchor_location), which finds the first of
    /// several anchors with one name.
    #[must_use]
    pub fn anchor_locations(self, contents: &Value) -> Vec<(&str, String)> {
        let mut locations = Vec::new();
        let ControlFlow::Continue(()) = self.walk_anchors(contents, &mut |anchor, pointer| {
            locations.push((anchor, pointer.to_owned()));
            ControlFlow::<Infallible>::Continue(())
        });
        locations
    }
    /// Calls `f` with each anchor of `contents` and the pointer of its subschema, depth first.
    fn walk_anchors<'a, B>(
        self,
        contents: &'a Value,
        f: &mut impl FnMut(&'a str, &str) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        // One buffer holds the pointer of the subschema being visited. Everything popped between a
        // subschema and its child descends from that subschema, so cutting the buffer back to the
        // subschema's length restores its pointer before the child's segments are appended.
        let mut pointer = String::new();
        let mut stack = vec![(contents, self, 0, None)];
        while let Some((schema, draft, parent_len, step)) = stack.pop() {
            pointer.truncate(parent_len);
            if let Some((key, segment)) = step {
                push_child_segments(&mut pointer, key, segment);
            }
            for anchor in draft.anchors(schema) {
                f(anchor.name(), &pointer)?;
            }
            let Some(object) = schema.as_object() else {
                continue;
            };
            let len = pointer.len();
            let Ok(()) = draft.walk_children(object, &mut |key, segment, child, child_draft| {
                let child_draft = child_draft.detect(child);
                if child_draft.id_of(child).is_none() {
                    stack.push((child, child_draft, len, Some((key, segment))));
                }
                Ok::<(), Infallible>(())
            });
        }
        ControlFlow::Continue(())
    }
    /// Whether the value at `segments` below a schema in this draft is a subschema.
    pub(crate) fn is_subschema(self, segments: &Segments) -> bool {
        match self {
            Draft::Draft4 => draft4::is_subschema(segments),
            Draft::Draft6 => draft6::is_subschema(segments),
            Draft::Draft7 => draft7::is_subschema(segments),
            Draft::Draft201909 => draft201909::is_subschema(segments),
            Draft::Draft202012 | Draft::Unknown => draft202012::is_subschema(segments),
        }
    }
    /// Whether this draft defines `keyword`; `$comment` and meta-data keywords such as `title`
    /// return `false`.
    #[must_use]
    pub fn is_known_keyword(&self, keyword: &str) -> bool {
        match keyword {
            "$ref"
            | "$schema"
            | "additionalItems"
            | "additionalProperties"
            | "allOf"
            | "anyOf"
            | "definitions"
            | "dependencies"
            | "enum"
            | "exclusiveMaximum"
            | "exclusiveMinimum"
            | "format"
            | "items"
            | "maxItems"
            | "maxLength"
            | "maxProperties"
            | "maximum"
            | "minItems"
            | "minLength"
            | "minProperties"
            | "minimum"
            | "multipleOf"
            | "not"
            | "oneOf"
            | "pattern"
            | "patternProperties"
            | "properties"
            | "required"
            | "type"
            | "uniqueItems" => true,

            "id" if *self == Draft::Draft4 => true,

            "$id" | "const" | "contains" | "propertyNames"
                if *self >= Draft::Draft6 || *self == Draft::Unknown =>
            {
                true
            }

            "contentEncoding" | "contentMediaType" if *self == Draft::Draft7 => true,

            "contentEncoding" | "contentMediaType" | "contentSchema"
                if matches!(
                    self,
                    Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
                ) =>
            {
                true
            }

            "else" | "if" | "then" if *self >= Draft::Draft7 || *self == Draft::Unknown => true,

            "$anchor"
            | "$defs"
            | "$recursiveAnchor"
            | "$recursiveRef"
            | "dependentRequired"
            | "dependentSchemas"
            | "maxContains"
            | "minContains"
            | "unevaluatedItems"
            | "unevaluatedProperties"
                if *self >= Draft::Draft201909 || *self == Draft::Unknown =>
            {
                true
            }

            // `prefixItems` is 2020-12 only; 2019-09 and earlier use array-form `items`.
            "$dynamicAnchor" | "$dynamicRef" | "prefixItems"
                if *self == Draft::Draft202012 || *self == Draft::Unknown =>
            {
                true
            }

            _ => false,
        }
    }

    pub(crate) fn default_vocabularies(self) -> VocabularySet {
        VocabularySet::from_known(self.known_vocabularies())
    }

    #[inline]
    fn known_vocabularies(self) -> u16 {
        match self {
            Draft::Draft4 | Draft::Draft6 | Draft::Draft7 => 0,
            Draft::Draft201909 => DRAFT_2019_09_VOCABULARIES,
            Draft::Draft202012 | Draft::Unknown => DRAFT_2020_12_VOCABULARIES,
        }
    }

    /// Whether the meta-schema of this draft declares exactly `vocabularies`.
    ///
    /// Always `false` for `Draft::Unknown`, which has no meta-schema.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn declares(self, vocabularies: &VocabularySet) -> bool {
        self != Draft::Unknown && vocabularies.is_only(self.known_vocabularies())
    }
}

/// Append the segments that lead from a schema to its subschema under `key`.
fn push_child_segments(pointer: &mut String, key: &str, segment: Option<JsonPointerSegment<'_>>) {
    pointer.push('/');
    write_escaped_str(pointer, key);
    match segment {
        Some(JsonPointerSegment::Key(key)) => {
            pointer.push('/');
            write_escaped_str(pointer, &key);
        }
        Some(JsonPointerSegment::Index(index)) => {
            pointer.push('/');
            write_index(pointer, index);
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use crate::Draft;
    use serde_json::{json, Value};
    use std::sync::LazyLock;
    use test_case::test_case;

    // Only `not` holds a subschema: the other values are not what their keywords take.
    static MALFORMED: LazyLock<Value> = LazyLock::new(|| {
        json!({
            "allOf": {"minimum": 1},
            "properties": [{"minimum": 1}],
            "dependencies": [{"minimum": 1}],
            "not": {"type": "string"}
        })
    });

    #[test_case(&json!({"$schema": "https://json-schema.org/draft/2020-12/schema"}), Draft::Draft202012; "detect Draft 2020-12")]
    #[test_case(&json!({"$schema": "https://json-schema.org/draft/2020-12/schema#"}), Draft::Draft202012; "detect Draft 2020-12 with fragment")]
    #[test_case(&json!({"$schema": "https://json-schema.org/draft/2019-09/schema"}), Draft::Draft201909; "detect Draft 2019-09")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-07/schema"}), Draft::Draft7; "detect Draft 7")]
    #[test_case(&json!({"$schema": "https://json-schema.org/draft-07/schema"}), Draft::Draft7; "detect Draft 7 https")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-06/schema"}), Draft::Draft6; "detect Draft 6")]
    #[test_case(&json!({"$schema": "https://json-schema.org/draft-06/schema"}), Draft::Draft6; "detect Draft 6 https")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-04/schema"}), Draft::Draft4; "detect Draft 4")]
    #[test_case(&json!({"$schema": "https://json-schema.org/draft-04/schema"}), Draft::Draft4; "detect Draft 4 https")]
    #[test_case(&json!({"$schema": "http://json-schema.org/schema"}), Draft::Draft202012; "detect the version-less URI")]
    #[test_case(&json!({"$schema": "http://json-schema.org/schema#"}), Draft::Draft202012; "detect the version-less URI with fragment")]
    #[test_case(&json!({"$schema": "https://json-schema.org/schema"}), Draft::Draft202012; "detect the version-less URI https")]
    #[test_case(&json!({"$schema": "https://spec.openapis.org/oas/3.1/dialect/base"}), Draft::Draft202012; "detect the Open API 3.1 base dialect")]
    #[test_case(&json!({"$schema": "https://spec.openapis.org/oas/3.1/dialect/base#"}), Draft::Draft202012; "detect the Open API 3.1 base dialect with fragment")]
    #[test_case(&json!({"$schema": "https://spec.openapis.org/oas/3.1/dialect/2024-11-10"}), Draft::Draft202012; "detect a dated Open API 3.1 dialect")]
    #[test_case(&json!({"$schema": "https://spec.openapis.org/oas/3.2/dialect/2025-09-17"}), Draft::Draft202012; "detect a dated Open API 3.2 dialect")]
    #[test_case(&json!({"$schema": "https://spec.openapis.org/oas/3.1/schema/2022-10-07"}), Draft::Unknown; "Open API document schema is no dialect")]
    #[test_case(&json!({"$schema": "https://spec.openapis.org/oas/3.0/dialect/base"}), Draft::Unknown; "Open API 3.0 has no dialect")]
    #[test_case(&json!({}), Draft::Draft7; "default to Draft 7 when no $schema")]
    fn test_detect(contents: &serde_json::Value, expected: Draft) {
        let result = Draft::Draft7.detect(contents);
        assert_eq!(result, expected);
    }

    #[test]
    fn test_unknown_specification() {
        let draft = Draft::Draft7.detect(&json!({"$schema": "invalid"}));
        assert_eq!(draft, Draft::Unknown);
    }

    // `prefixItems` is a 2020-12 keyword; 2019-09 and earlier use array-form `items`.
    #[test_case(Draft::Draft7, false; "draft7 unknown")]
    #[test_case(Draft::Draft201909, false; "draft2019-09 unknown")]
    #[test_case(Draft::Draft202012, true; "draft2020-12 known")]
    fn prefix_items_known_only_in_2020_12(draft: Draft, expected: bool) {
        assert_eq!(draft.is_known_keyword("prefixItems"), expected);
    }

    // `contentEncoding` and `contentMediaType` exist from Draft 7 on.
    #[test_case(Draft::Draft4, false; "draft4 unknown")]
    #[test_case(Draft::Draft6, false; "draft6 unknown")]
    #[test_case(Draft::Draft7, true; "draft7 known")]
    #[test_case(Draft::Draft201909, true; "draft2019-09 known")]
    #[test_case(Draft::Draft202012, true; "draft2020-12 known")]
    fn content_keywords_known_from_draft_7(draft: Draft, expected: bool) {
        assert_eq!(
            [
                draft.is_known_keyword("contentEncoding"),
                draft.is_known_keyword("contentMediaType")
            ],
            [expected, expected]
        );
    }

    #[test_case(Draft::Draft4; "Draft 4 stays Draft 4")]
    #[test_case(Draft::Draft6; "Draft 6 stays Draft 6")]
    #[test_case(Draft::Draft7; "Draft 7 stays Draft 7")]
    #[test_case(Draft::Draft201909; "Draft 2019-09 stays Draft 2019-09")]
    #[test_case(Draft::Draft202012; "Draft 2020-12 stays Draft 2020-12")]
    fn test_detect_no_change(draft: Draft) {
        let contents = json!({});
        let result = draft.detect(&contents);
        assert_eq!(result, draft);
    }

    #[test_case(Draft::Draft6, &json!({"items": [{"type": "string"}, {"type": "integer"}]}), &json!([{"type": "string"}, {"type": "integer"}]); "draft 6 items written as an array")]
    #[test_case(Draft::Draft6, &json!({"dependencies": {"a": ["b"], "c": {"type": "object"}}}), &json!([{"type": "object"}]); "draft 6 dependencies beside a property list")]
    #[test_case(Draft::Draft201909, &json!({"dependencies": {"a": ["b"], "c": {"type": "object"}}}), &json!([{"type": "object"}]); "draft 2019-09 dependencies beside a property list")]
    #[test_case(Draft::Draft202012, &json!({"dependencies": {"a": ["b"], "c": {"type": "object"}}}), &json!([{"type": "object"}]); "draft 2020-12 dependencies beside a property list")]
    #[test_case(Draft::Draft4, &MALFORMED, &json!([{"type": "string"}]); "draft 4 malformed keywords")]
    #[test_case(Draft::Draft6, &MALFORMED, &json!([{"type": "string"}]); "draft 6 malformed keywords")]
    #[test_case(Draft::Draft7, &MALFORMED, &json!([{"type": "string"}]); "draft 7 malformed keywords")]
    #[test_case(Draft::Draft201909, &MALFORMED, &json!([{"type": "string"}]); "draft 2019-09 malformed keywords")]
    #[test_case(Draft::Draft202012, &MALFORMED, &json!([{"type": "string"}]); "draft 2020-12 malformed keywords")]
    fn subresources_are_the_subschemas(draft: Draft, contents: &Value, expected: &Value) {
        let subresources: Value = draft.subresources_of(contents).cloned().collect();
        assert_eq!(&subresources, expected);
    }

    #[test_case(Draft::Draft202012, &json!({"not": {"type": "string"}}), &["/not"]; "a keyword with a subschema")]
    #[test_case(Draft::Draft202012, &json!({"allOf": [true, {"items": {}}]}), &["/allOf/0", "/allOf/1"]; "a keyword with an array")]
    #[test_case(Draft::Draft202012, &json!({"properties": {"a/b": {"items": {}}, "c~d": false, "": {}}}), &["/properties/", "/properties/a~1b", "/properties/c~0d"]; "a keyword with an object")]
    #[test_case(Draft::Draft7, &json!({"items": [{}, {}]}), &["/items/0", "/items/1"]; "a tuple in items")]
    #[test_case(Draft::Draft7, &json!({"items": {}}), &["/items"]; "one schema in items")]
    #[test_case(Draft::Draft7, &json!({"dependencies": {"a": ["b"], "c": {}}}), &["/dependencies/c"]; "dependencies beside a property list")]
    #[test_case(Draft::Draft7, &json!({"prefixItems": [{}], "x-extension": {"a": {}}, "const": {"not": {}}}), &[]; "keywords without subschemas")]
    #[test_case(Draft::Draft202012, &json!(true), &[]; "a boolean schema")]
    fn subresource_locations(draft: Draft, contents: &Value, expected: &[&str]) {
        let locations = draft.subresource_locations(contents);
        for (subschema, pointer) in &locations {
            assert_eq!(contents.pointer(pointer), Some(*subschema));
        }
        let mut pointers = Vec::from_iter(locations.iter().map(|(_, pointer)| pointer.as_str()));
        pointers.sort_unstable();
        assert_eq!(pointers, expected);
    }

    #[test_case(Draft::Draft202012, &json!({"$anchor": "pet"}), Some(""); "anchor at the root")]
    #[test_case(Draft::Draft202012, &json!({"$defs": {"a": {"properties": {"b": {"$anchor": "pet"}}}}}), Some("/$defs/a/properties/b"); "anchor at depth")]
    #[test_case(Draft::Draft202012, &json!({"allOf": [true, {"items": {"$anchor": "pet"}}]}), Some("/allOf/1/items"); "anchor under an array keyword")]
    #[test_case(Draft::Draft202012, &json!({"properties": {"a/b": {"properties": {"c~d": {"$anchor": "pet"}}}}}), Some("/properties/a~1b/properties/c~0d"); "escaped property names")]
    #[test_case(Draft::Draft202012, &json!({"$defs": {"a": {"$dynamicAnchor": "pet"}}}), Some("/$defs/a"); "dynamic anchor")]
    #[test_case(Draft::Draft201909, &json!({"$defs": {"a": {"$anchor": "pet"}}}), Some("/$defs/a"); "draft 2019-09 anchor")]
    #[test_case(Draft::Draft201909, &json!({"$defs": {"a": {"$dynamicAnchor": "pet"}}}), None; "draft 2019-09 has no dynamic anchors")]
    #[test_case(Draft::Draft7, &json!({"definitions": {"a": {"$id": "#pet"}}}), Some("/definitions/a"); "draft 7 fragment id")]
    #[test_case(Draft::Draft4, &json!({"definitions": {"a": {"id": "#pet"}}}), Some("/definitions/a"); "draft 4 fragment id")]
    #[test_case(Draft::Draft7, &json!({"definitions": {"a": {"$anchor": "pet"}}}), None; "draft 7 has no anchor keyword")]
    #[test_case(Draft::Draft202012, &json!({"$defs": {"a": {"$anchor": "dog"}}}), None; "undeclared anchor")]
    #[test_case(Draft::Draft202012, &json!({"enum": [{"$anchor": "pet"}]}), None; "anchor inside enum")]
    #[test_case(Draft::Draft202012, &json!({"const": {"$anchor": "pet"}}), None; "anchor inside const")]
    #[test_case(Draft::Draft202012, &json!({"examples": [{"$anchor": "pet"}]}), None; "anchor inside examples")]
    #[test_case(Draft::Draft202012, &json!({"default": {"$anchor": "pet"}}), None; "anchor inside default")]
    #[test_case(Draft::Draft202012, &json!({"x-extension": {"$anchor": "pet"}}), None; "anchor inside an unknown keyword")]
    #[test_case(Draft::Draft202012, &json!({"$defs": {"a": {"$id": "https://example.com/a", "$defs": {"b": {"$anchor": "pet"}}}}}), None; "anchor behind a nested id")]
    #[test_case(Draft::Draft202012, &json!({"$defs": {"a": {"$id": "https://example.com/a", "$anchor": "pet"}}}), None; "anchor on a nested resource")]
    #[test_case(Draft::Draft202012, &json!({"$id": "https://example.com/root", "$defs": {"a": {"$anchor": "pet"}}}), Some("/$defs/a"); "root with its own id")]
    #[test_case(Draft::Draft202012, &json!({"$defs": {"a": {"$schema": "http://json-schema.org/draft-07/schema#", "$id": "#pet"}}}), Some("/$defs/a"); "nested draft 7 fragment id")]
    #[test_case(Draft::Draft202012, &json!({"$defs": {"a": {"$schema": "http://json-schema.org/draft-07/schema#", "definitions": {"b": {"$id": "#pet"}}}}}), Some("/$defs/a/definitions/b"); "fragment id below a nested draft 7 schema")]
    #[test_case(Draft::Draft7, &json!({"definitions": {"a": {"$schema": "https://json-schema.org/draft/2020-12/schema", "$anchor": "pet"}}}), Some("/definitions/a"); "nested draft 2020-12 anchor")]
    #[test_case(Draft::Draft202012, &json!({"$defs": {"a": {"$schema": "http://json-schema.org/draft-04/schema#", "id": "https://example.com/a", "$anchor": "pet"}}}), None; "anchor on a nested draft 4 resource")]
    fn anchor_location(draft: Draft, contents: &Value, expected: Option<&str>) {
        assert_eq!(draft.anchor_location(contents, "pet").as_deref(), expected);
    }

    #[test]
    fn anchor_locations_across_siblings_and_depths() {
        let contents = json!({
            "$anchor": "root",
            "$defs": {
                "a": {"properties": {"x": {"$anchor": "deep"}, "y": {"items": {"$anchor": "deeper"}}}},
                "b": {"prefixItems": [{"$anchor": "first"}, {"$anchor": "second"}]},
                "c": {"$anchor": "shallow", "$dynamicAnchor": "dynamic"}
            }
        });
        let mut locations = Draft::Draft202012.anchor_locations(&contents);
        locations.sort_unstable();
        let expected = vec![
            ("deep", "/$defs/a/properties/x".to_string()),
            ("deeper", "/$defs/a/properties/y/items".to_string()),
            ("dynamic", "/$defs/c".to_string()),
            ("first", "/$defs/b/prefixItems/0".to_string()),
            ("root", String::new()),
            ("second", "/$defs/b/prefixItems/1".to_string()),
            ("shallow", "/$defs/c".to_string()),
        ];
        assert_eq!(locations, expected);
    }
}
