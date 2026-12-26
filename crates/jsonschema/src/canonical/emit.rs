//! IR -> JSON Schema emit.

use std::{borrow::Cow, cell::Cell, iter::Zip, sync::Arc, vec::Drain};

use referencing::Draft;
use serde_json::{json, Map, Value};

use crate::{
    canonical::{
        context::IntegerRule,
        draft4, emptiness,
        ir::{
            ArrayLeaf, BoundCardinality, BoundRational, CanonicalJson, ContainsConstraint,
            Distinctness, Divisors, ExcludedDivisors, IntegerLeaf, NumberLeaf, ObjectLeaf,
            ObjectViolation, Schema, SchemaKind, StringFormat, StringLeaf,
        },
        DefinitionMap, CANONICAL_REFERENCE_PREFIX, ROOT_DEFINITION_KEY,
    },
    JsonTypeSet,
};

const CANONICAL_REFERENCE_SEGMENT: &percent_encoding::AsciiSet =
    &percent_encoding::CONTROLS.add(b'%');

/// The one-key object `{key: value}`. `json!` would re-copy an already-built `Value` through
/// `to_value` at every level of the recursion.
fn single_key_object(key: &str, value: Value) -> Value {
    let mut map = Map::new();
    map.insert(key.to_owned(), value);
    Value::Object(map)
}

/// The definitions `node` can reach, out of everything the document holds.
///
/// Parsing already drops what the document root never names, so this narrows things only for a node
/// below that root: a definition read on its own would otherwise keep the whole document's map.
pub(crate) fn reachable_definitions<'a>(
    node: &Schema,
    document_root: &Schema,
    definitions: &'a DefinitionMap,
) -> Cow<'a, DefinitionMap> {
    if definitions.is_empty() {
        return Cow::Borrowed(definitions);
    }
    let reachable = emptiness::reachable_definition_keys(node, Some(document_root), definitions);
    if reachable.len() == definitions.len() {
        return Cow::Borrowed(definitions);
    }
    Cow::Owned(
        definitions
            .iter()
            .filter(|(uri, _)| reachable.contains(*uri))
            .map(|(uri, schema)| (Arc::clone(uri), schema.clone()))
            .collect(),
    )
}

/// Whether `draft` has a keyword for everything `schema` holds. Written out all the same, what it
/// lacks would be a keyword the draft ignores.
// e.g.  Draft 7 has no `minContains`, and Draft 4 no way to say "every key is at most 3 long"
pub(crate) fn has_keywords_for(schema: &Schema, draft: Draft) -> bool {
    let holds = |schema: &Schema| has_keywords_for(schema, draft);
    let names_keys =
        |names: &Schema| !matches!(draft, Draft::Draft4) || draft4_key_clauses(names).is_some();
    match schema.kind() {
        SchemaKind::Not(inner) | SchemaKind::TypedGroup { body: inner, .. } => holds(inner),
        SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => {
            branches.as_slice().iter().all(holds)
        }
        SchemaKind::OneOf(branches) => branches.iter().all(holds),
        SchemaKind::Array(leaf) => {
            let leaf = leaf.get();
            let counts_matches = !matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7);
            leaf.contains
                .iter()
                .all(|entry| counts_matches || (entry.minimum.is_none() && entry.maximum.is_none()))
                && leaf
                    .prefix
                    .iter()
                    .chain(&leaf.items)
                    .chain(leaf.contains.iter().map(|entry| &entry.schema))
                    .all(holds)
        }
        SchemaKind::Object(leaf) => {
            let leaf = leaf.get();
            leaf.property_names.iter().all(names_keys)
                && leaf.violations.iter().all(|violation| match violation {
                    ObjectViolation::NameFails(names) => names_keys(names) && holds(names),
                    ObjectViolation::PatternValueFails { schema, .. } => holds(schema),
                    ObjectViolation::UndeclaredValueFails { additional, .. } => holds(additional),
                })
                && leaf
                    .property_names
                    .iter()
                    .chain(leaf.properties.values())
                    .chain(leaf.pattern_properties.values())
                    .chain(&leaf.additional)
                    .all(holds)
        }
        SchemaKind::MultiType(_)
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::Reference(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => true,
    }
}

/// How a form writes what its own draft has no keyword for: as a resource of a draft that has.
pub(crate) struct OtherDrafts {
    /// Whether the draft the form is written in asserts `format`.
    asserted: bool,
    /// Which numbers an `integer` of the schema accepts.
    integers: IntegerRule,
    /// How many resources of another draft were written. Names the next one.
    resources: Cell<u32>,
}

impl OtherDrafts {
    pub(crate) fn new(asserted: bool, integers: IntegerRule) -> Self {
        Self {
            asserted,
            integers,
            resources: Cell::new(0),
        }
    }

    /// `written` as a resource of `draft` named after `prefix`.
    fn resource(&self, mut written: Map<String, Value>, prefix: &str, draft: Draft) -> Value {
        let resource = self.resources.get();
        self.resources.set(resource + 1);
        written.insert("$id".into(), Value::String(format!("{prefix}{resource}")));
        if let Some(uri) = schema_uri(draft) {
            written.insert("$schema".into(), Value::String(uri.into()));
        }
        Value::Object(written)
    }

    /// `written`, the keywords of a number `leaf` holding whole numbers only, under `integer`.
    /// A draft after 4 means the same by both, and its own documents say `integer`.
    // e.g.  2020-12: {"type": "number", "multipleOf": 1, "minimum": 0}
    //       =>  {"type": "integer", "minimum": 0}
    fn naming_integers(
        &self,
        mut written: Map<String, Value>,
        leaf: &NumberLeaf,
        draft: Draft,
    ) -> Value {
        let whole_only = leaf
            .multiple_of
            .sole()
            .is_some_and(BoundRational::accepts_only_whole);
        if !matches!(draft, Draft::Draft4)
            && self.integers == IntegerRule::WrittenWithoutFraction
            && whole_only
        {
            written.insert("type".into(), Value::String("integer".into()));
            if written.get("multipleOf").and_then(Value::as_u64) == Some(1) {
                written.remove("multipleOf");
            }
        }
        Value::Object(written)
    }

    /// `kind` as a Draft 4 resource where it tells `1` from `1.0` and the draft around it cannot.
    // e.g.  2020-12: an integer that excludes `1.0`
    //       =>  {"$id": "urn:jsonschema:draft4-integer:0",
    //            "$schema": "http://json-schema.org/draft-04/schema#",
    //            "type": "integer"}
    fn telling_integers_apart(&self, kind: &SchemaKind, draft: Draft) -> Option<Value> {
        if matches!(draft, Draft::Draft4)
            || self.integers == IntegerRule::WholeNumbers
            || !draft4::tells_integers_apart(kind)
        {
            return None;
        }
        match emit(kind, Draft::Draft4, self) {
            Value::Object(written) => {
                Some(self.resource(written, DRAFT4_INTEGER_PREFIX, Draft::Draft4))
            }
            other @ (Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_)) => unreachable!("a typed schema emits an object: {other:?}"),
        }
    }

    /// `written`, the keywords of `leaf`, as a resource of a draft that asserts the formats and
    /// content keywords it holds, where `draft`, the one around it, reads them as annotations.
    // e.g.  2020-12: {"type": "string", "format": "ipv4"}
    //       =>  {"$id": "urn:jsonschema:asserted-format:0",
    //            "$schema": "http://json-schema.org/draft-07/schema#",
    //            "type": "string", "format": "ipv4"}
    fn asserting(&self, written: Map<String, Value>, leaf: &StringLeaf, draft: Draft) -> Value {
        if asserts_keywords_of(leaf, draft, self.asserted) {
            return Value::Object(written);
        }
        let asserting = asserting_draft(leaf);
        debug_assert!(
            asserting.is_some(),
            "a document whose strings no asserting draft reads alike stays unmodeled"
        );
        let prefix = if has_content_keywords(leaf) {
            ASSERTED_CONTENT_PREFIX
        } else {
            ASSERTED_FORMAT_PREFIX
        };
        self.resource(written, prefix, asserting.unwrap_or(Draft::Draft7))
    }
}

fn has_content_keywords(leaf: &StringLeaf) -> bool {
    !leaf.content_media_types.is_empty()
        || !leaf.content_encodings.is_empty()
        || !leaf.encoded_contents.is_empty()
}

/// Whether `draft` reads every format of `leaf` as the leaf holds it. A name one draft checks may
/// be unknown to another, or checked differently.
fn reads_formats_of(leaf: &StringLeaf, draft: Draft) -> bool {
    leaf.formats
        .iter()
        .chain(&leaf.excluded_formats)
        .all(|format| {
            matches!(format, StringFormat::Custom(_))
                || StringFormat::from_name(draft, format.as_str()) == *format
        })
}

/// Whether a form written in `draft` asserts every keyword `leaf` holds. `asserts_formats` says
/// whether that form asserts `format`.
fn asserts_keywords_of(leaf: &StringLeaf, draft: Draft, asserts_formats: bool) -> bool {
    let asserts_content = matches!(draft, Draft::Draft7);
    let holds_formats = !leaf.formats.is_empty() || !leaf.excluded_formats.is_empty();
    (!holds_formats || (asserts_formats && reads_formats_of(leaf, draft)))
        && (asserts_content || !has_content_keywords(leaf))
}

/// The draft asserting `format` by default that reads every format of `leaf` as the leaf holds
/// it. Only Draft 7 asserts the content keywords.
fn asserting_draft(leaf: &StringLeaf) -> Option<Draft> {
    let candidates: &[Draft] = if has_content_keywords(leaf) {
        &[Draft::Draft7]
    } else {
        &[Draft::Draft7, Draft::Draft6, Draft::Draft4]
    };
    candidates
        .iter()
        .copied()
        .find(|draft| reads_formats_of(leaf, *draft))
}

/// Whether a form written in `draft` can write each string at or below `schema`: in that draft
/// where it asserts every keyword the string holds, else in one that asserts them all and reads
/// them as the string does. `asserts_formats` says whether the form asserts `format`.
pub(crate) fn strings_have_an_asserting_draft(
    schema: &Schema,
    draft: Draft,
    asserts_formats: bool,
) -> bool {
    let mut pending = vec![schema];
    while let Some(schema) = pending.pop() {
        if let SchemaKind::String(leaf) = schema.kind() {
            let leaf = leaf.get();
            if !asserts_keywords_of(leaf, draft, asserts_formats) && asserting_draft(leaf).is_none()
            {
                return false;
            }
        }
        list_subschemas(schema.kind(), &mut pending);
    }
    true
}

/// Starts the `$id` of a schema written as a Draft 4 resource to tell `1` from `1.0`.
const DRAFT4_INTEGER_PREFIX: &str = "urn:jsonschema:draft4-integer:";

/// Starts the `$id` of a string written as a resource of a draft that asserts `format`.
const ASSERTED_FORMAT_PREFIX: &str = "urn:jsonschema:asserted-format:";

/// Starts the `$id` of a string written as a resource of the draft that asserts `contentEncoding`
/// and `contentMediaType`.
const ASSERTED_CONTENT_PREFIX: &str = "urn:jsonschema:asserted-content:";

pub(crate) fn to_json_schema(
    root: &Schema,
    draft: Draft,
    definitions: &DefinitionMap,
    resources: &OtherDrafts,
) -> Value {
    let value = emit(root.kind(), draft, resources);
    if matches!(root.kind(), SchemaKind::Raw(_)) {
        return value;
    }
    // The root takes the `$schema` of the form.
    let value = with_resource_below(value);
    let value = attach_definitions(value, definitions, draft, resources);
    match schema_uri(draft) {
        Some(uri) => with_schema_uri(value, uri),
        None => value,
    }
}

/// How many levels of subschemas are emitted on the call stack. Deeper ones are emitted from a
/// list, so the call stack stays this shallow however deep the schema nests.
const CALL_STACK_LEVELS: u8 = 16;

fn emit(root: &SchemaKind, draft: Draft, resources: &OtherDrafts) -> Value {
    emit_holder(
        root,
        draft,
        resources,
        Subschemas::Called {
            draft,
            resources,
            levels: CALL_STACK_LEVELS,
        },
    )
}

/// Where the values of a schema's subschemas come from.
enum Subschemas<'a, 'b> {
    /// Each is emitted by a call, under which `levels` more may nest.
    Called {
        draft: Draft,
        resources: &'b OtherDrafts,
        levels: u8,
    },
    /// All are emitted already, in the order they are listed.
    Listed(Zip<Drain<'b, &'a Schema>, Drain<'b, Value>>),
}

impl Subschemas<'_, '_> {
    fn take(&mut self, schema: &Schema) -> Value {
        match self {
            Self::Called {
                draft,
                resources,
                levels,
            } => match levels.checked_sub(1) {
                Some(levels) => emit_holder(
                    schema.kind(),
                    *draft,
                    resources,
                    Subschemas::Called {
                        draft: *draft,
                        resources,
                        levels,
                    },
                ),
                None => emit_listed(schema.kind(), *draft, resources),
            },
            // A schema may leave a listed subschema unplaced, so the ones ahead are passed over.
            Self::Listed(listed) => listed
                .find(|(listed, _)| std::ptr::eq(*listed, schema))
                .map(|(_, value)| value)
                .expect("a schema places its subschemas in the order they are listed"),
        }
    }
}

/// A schema whose subschemas are being emitted.
struct Holder<'a> {
    kind: &'a SchemaKind,
    /// Where its subschemas start among the listed ones.
    first_subschema: usize,
    /// Where their values start among the emitted ones.
    first_value: usize,
}

/// Emit `root`, keeping the schemas still waiting for their subschemas in a list instead of on the
/// call stack.
fn emit_listed(root: &SchemaKind, draft: Draft, resources: &OtherDrafts) -> Value {
    let mut subschemas = Vec::new();
    let mut values = Vec::new();
    list_subschemas(root, &mut subschemas);
    let mut holders = vec![Holder {
        kind: root,
        first_subschema: 0,
        first_value: 0,
    }];
    loop {
        let holder = holders.last().expect("the root is emitted last");
        let next = holder.first_subschema + (values.len() - holder.first_value);
        if let Some(subschema) = subschemas.get(next) {
            let kind = subschema.kind();
            let first_subschema = subschemas.len();
            list_subschemas(kind, &mut subschemas);
            holders.push(Holder {
                kind,
                first_subschema,
                first_value: values.len(),
            });
            continue;
        }
        let listed = Subschemas::Listed(
            subschemas
                .drain(holder.first_subschema..)
                .zip(values.drain(holder.first_value..)),
        );
        let value = emit_holder(holder.kind, draft, resources, listed);
        holders.pop();
        if holders.is_empty() {
            return value;
        }
        values.push(value);
    }
}

/// Append the subschemas `kind` holds, in the order emitting it places them.
pub(crate) fn list_subschemas<'a>(kind: &'a SchemaKind, listed: &mut Vec<&'a Schema>) {
    match kind {
        SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::MultiType(_)
        | SchemaKind::Reference(_)
        | SchemaKind::Raw(_) => {}
        SchemaKind::TypedGroup { body, .. } => listed.push(body),
        SchemaKind::Not(schema) => listed.push(schema),
        SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => {
            listed.extend(branches.as_slice());
        }
        SchemaKind::OneOf(branches) => listed.extend(branches.iter()),
        SchemaKind::Array(leaf) => {
            let leaf = leaf.get();
            listed.extend(&leaf.prefix);
            listed.extend(&leaf.items);
            listed.extend(leaf.contains.iter().map(|entry| &entry.schema));
        }
        SchemaKind::Object(leaf) => {
            let leaf = leaf.get();
            listed.extend(&leaf.property_names);
            listed.extend(leaf.properties.values());
            listed.extend(leaf.pattern_properties.values());
            listed.extend(&leaf.additional);
            listed.extend(leaf.violations.iter().map(|violation| match violation {
                ObjectViolation::NameFails(schema)
                | ObjectViolation::UndeclaredValueFails {
                    additional: schema, ..
                }
                | ObjectViolation::PatternValueFails { schema, .. } => schema,
            }));
        }
    }
}

fn emit_true(draft: Draft) -> Value {
    if matches!(draft, Draft::Draft4) {
        Value::Object(Map::new())
    } else {
        Value::Bool(true)
    }
}

/// Emit `kind` around the values of its subschemas.
fn emit_holder(
    kind: &SchemaKind,
    draft: Draft,
    resources: &OtherDrafts,
    mut subschemas: Subschemas<'_, '_>,
) -> Value {
    if let Some(resource) = resources.telling_integers_apart(kind, draft) {
        return resource;
    }
    let subschemas = &mut subschemas;
    match kind {
        SchemaKind::True => emit_true(draft),
        SchemaKind::False if matches!(draft, Draft::Draft4) => json!({"not": {}}),
        SchemaKind::False => Value::Bool(false),
        // `{"const": null}` is identical to `{"type": "null"}` - prefer the type form.
        SchemaKind::Const(value) if value.as_value().is_null() => json!({"type": "null"}),
        SchemaKind::Const(value) if matches!(draft, Draft::Draft4) => {
            single_key_object("enum", Value::Array(vec![value.to_value()]))
        }
        SchemaKind::Const(value) => single_key_object("const", value.to_value()),
        SchemaKind::Enum(values) => emit_enum(values.as_slice()),
        SchemaKind::String(leaf) => resources.asserting(emit_string(leaf.get()), leaf.get(), draft),
        SchemaKind::Integer(leaf) => emit_integer(leaf.get()),
        SchemaKind::Number(leaf) => {
            resources.naming_integers(emit_number(leaf.get(), draft), leaf.get(), draft)
        }
        SchemaKind::Array(leaf) => emit_array(leaf.get(), draft, subschemas),
        SchemaKind::Object(leaf) => emit_object(leaf.get(), draft, subschemas),
        SchemaKind::MultiType(set) => emit_multi_type(*set),
        // The body emits a `const`/`enum` object without a `type` key, so adding `type` beside it
        // expresses "both must hold" and re-parses to the same IR.
        SchemaKind::TypedGroup { ty, body } => {
            let mut map = match subschemas.take(body) {
                Value::Object(map) => map,
                other @ (Value::Null
                | Value::Bool(_)
                | Value::Number(_)
                | Value::String(_)
                | Value::Array(_)) => unreachable!("value-set body emits an object: {other:?}"),
            };
            map.insert("type".into(), Value::String(ty.to_string()));
            Value::Object(map)
        }
        SchemaKind::Not(schema) => single_key_object("not", subschemas.take(schema)),
        SchemaKind::AllOf(branches) => {
            single_key_object("allOf", emit_branches(branches.as_slice(), subschemas))
        }
        SchemaKind::AnyOf(branches) => {
            single_key_object("anyOf", emit_branches(branches.as_slice(), subschemas))
        }
        SchemaKind::OneOf(branches) => {
            single_key_object("oneOf", emit_branches(branches, subschemas))
        }
        SchemaKind::Reference(uri) => emit_reference(uri, draft),
        SchemaKind::Raw(value) => value.get().clone(),
    }
}

fn emit_branches(branches: &[Schema], subschemas: &mut Subschemas<'_, '_>) -> Value {
    Value::Array(
        branches
            .iter()
            .map(|branch| subschemas.take(branch))
            .collect(),
    )
}

fn emit_reference(uri: &str, draft: Draft) -> Value {
    if !uri.starts_with(CANONICAL_REFERENCE_PREFIX) {
        return single_key_object("$ref", Value::String(uri.to_owned()));
    }
    let mut reference = format!("#/{}/", definition_keyword(draft));
    let mut segment = String::with_capacity(uri.len());
    referencing::write_escaped_str(&mut segment, uri);
    reference.extend(percent_encoding::utf8_percent_encode(
        &segment,
        CANONICAL_REFERENCE_SEGMENT,
    ));
    single_key_object("$ref", Value::String(reference))
}

/// `value`, with a resource of another draft moved into an `allOf` branch, for a place that cannot
/// hold the `$schema` of that resource.
// e.g.  {"$id": "...", "$schema": "...", "type": "integer"}
//       =>  {"allOf": [{"$id": "...", "$schema": "...", "type": "integer"}]}
fn with_resource_below(value: Value) -> Value {
    if value.get("$schema").is_some() {
        single_key_object("allOf", Value::Array(vec![value]))
    } else {
        value
    }
}

fn attach_definitions(
    mut value: Value,
    definitions: &DefinitionMap,
    draft: Draft,
    resources: &OtherDrafts,
) -> Value {
    if definitions.is_empty() {
        return value;
    }
    let Value::Object(root) = &mut value else {
        return value;
    };
    let generated_keyword = definition_keyword(draft);
    for (keyword, prefix) in [("$defs", "#/$defs/"), ("definitions", "#/definitions/")] {
        // JSON Schema leaves a `$ref` undefined where no keyword of the draft leads to its target,
        // so a `$schema` goes below a keyword there.
        let reads_schema_uri = draft.is_known_keyword(keyword);
        let mut entries: Map<_, _> = definitions
            .iter()
            .filter_map(|(uri, schema)| {
                let name = definition_name(uri, prefix)?;
                let value = emit(schema.kind(), draft, resources);
                let value = if reads_schema_uri {
                    value
                } else {
                    with_resource_below(value)
                };
                Some((name, value))
            })
            .collect();
        if keyword == generated_keyword {
            for (uri, schema) in definitions {
                if uri.starts_with(CANONICAL_REFERENCE_PREFIX) {
                    entries.insert(
                        uri.as_ref().to_owned(),
                        emit(schema.kind(), draft, resources),
                    );
                }
            }
        }
        if !entries.is_empty() {
            root.insert(keyword.into(), Value::Object(entries));
        }
    }
    value
}

/// The name the document root takes when a node below it is emitted on its own.
const ROOT_DEFINITION_NAME: &str = "root";

/// Instance data, not schemas: a `$ref` written inside one is a value that happens to look like a
/// pointer.
const VALUE_KEYWORDS: [&str; 2] = ["const", "enum"];

/// Keyword values holding a name-to-schema map rather than a schema.
const SCHEMA_MAP_KEYWORDS: [&str; 4] = ["properties", "patternProperties", "$defs", "definitions"];

/// Give the document root a name of its own inside `value`, so the pointers a node holds keep
/// naming that root once the node is read as a document. A node naming no root stands alone
/// already and takes no copy of one.
pub(crate) fn rebind_document_root(
    mut value: Value,
    root: &Schema,
    draft: Draft,
    resources: &OtherDrafts,
) -> Value {
    let keyword = definition_keyword(draft);
    let name = free_definition_name(value.get(keyword));
    let pointer = format!("#/{keyword}/{name}");
    if !rebind_root_pointers(&mut value, &pointer) {
        return value;
    }
    let mut body = emit(root.kind(), draft, resources);
    rebind_root_pointers(&mut body, &pointer);
    if let Value::Object(map) = &mut value {
        if let Some(Value::Object(entries)) = map.get_mut(keyword) {
            entries.insert(name, body);
        } else {
            map.insert(keyword.to_owned(), single_key_object(&name, body));
        }
    }
    value
}

fn free_definition_name(entries: Option<&Value>) -> String {
    let Some(entries) = entries.and_then(Value::as_object) else {
        return ROOT_DEFINITION_NAME.to_owned();
    };
    if !entries.contains_key(ROOT_DEFINITION_NAME) {
        return ROOT_DEFINITION_NAME.to_owned();
    }
    // One more name than the map holds leaves one of them free.
    (0..=entries.len())
        .map(|suffix| format!("{ROOT_DEFINITION_NAME}{suffix}"))
        .find(|name| !entries.contains_key(name))
        .expect("names outnumber the entries a map holds")
}

/// Point every root pointer in a schema at `pointer`, reporting whether it found one.
fn rebind_root_pointers(value: &mut Value, pointer: &str) -> bool {
    let Value::Object(map) = value else {
        return false;
    };
    let mut found = false;
    if map.get("$ref").and_then(Value::as_str) == Some(ROOT_DEFINITION_KEY) {
        map.insert("$ref".to_owned(), Value::String(pointer.to_owned()));
        found = true;
    }
    for (keyword, child) in map.iter_mut() {
        if VALUE_KEYWORDS.contains(&keyword.as_str()) {
            continue;
        }
        let children: Box<dyn Iterator<Item = &mut Value>> =
            if SCHEMA_MAP_KEYWORDS.contains(&keyword.as_str()) {
                match child {
                    Value::Object(entries) => Box::new(entries.values_mut()),
                    Value::Null
                    | Value::Bool(_)
                    | Value::Number(_)
                    | Value::String(_)
                    | Value::Array(_) => continue,
                }
            } else {
                match child {
                    Value::Array(items) => Box::new(items.iter_mut()),
                    child @ (Value::Null
                    | Value::Bool(_)
                    | Value::Number(_)
                    | Value::String(_)
                    | Value::Object(_)) => Box::new(std::iter::once(child)),
                }
            };
        for child in children {
            found |= rebind_root_pointers(child, pointer);
        }
    }
    found
}

fn definition_name(uri: &str, prefix: &str) -> Option<String> {
    let encoded = uri.strip_prefix(prefix)?;
    let decoded = percent_encoding::percent_decode_str(encoded)
        .decode_utf8()
        .ok()?;
    Some(referencing::unescape_segment(&decoded).into_owned())
}

const fn definition_keyword(draft: Draft) -> &'static str {
    if matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) {
        "definitions"
    } else {
        "$defs"
    }
}

/// Emit a string leaf as `{"type":"string"}` plus its length bounds and keywords. A single pattern
/// or format is inline; the rest become `allOf` branches, since one leaf holds only one `pattern`,
/// one `format`, and one `not`.
fn emit_string(leaf: &StringLeaf) -> Map<String, Value> {
    debug_assert!(
        leaf.excluded_formats
            .iter()
            .all(|format| !leaf.formats.contains(format)),
        "a format both required and excluded leaves no string, which is `False`"
    );
    debug_assert!(
        leaf.excluded_patterns
            .iter()
            .all(|pattern| !leaf.patterns.contains(pattern)),
        "a pattern both required and excluded leaves no string, which is `False`"
    );
    let mut map = Map::new();
    map.insert("type".into(), Value::String("string".into()));
    if let Some(min) = &leaf.lengths.minimum {
        map.insert("minLength".into(), Value::Number(min.to_number()));
    }
    if let Some(max) = &leaf.lengths.maximum {
        map.insert("maxLength".into(), Value::Number(max.to_number()));
    }
    let mut all_of: Vec<Value> = Vec::new();
    match leaf.patterns.as_slice() {
        [] => {}
        [pattern] => {
            map.insert("pattern".into(), Value::String(pattern.as_ref().to_owned()));
        }
        patterns => all_of.extend(patterns.iter().map(|pattern| {
            single_key_object("pattern", Value::String(pattern.as_ref().to_owned()))
        })),
    }
    match leaf.formats.as_slice() {
        [] => {}
        [format] => {
            map.insert("format".into(), Value::String(format.as_str().to_owned()));
        }
        formats => {
            all_of.extend(formats.iter().map(|format| {
                single_key_object("format", Value::String(format.as_str().to_owned()))
            }));
        }
    }
    // Every excluded keyword goes into its own `allOf` branch: the main object already says what a
    // string must satisfy, and one `not` slot cannot hold several of them.
    all_of.extend(leaf.excluded_formats.iter().map(|format| {
        let mut inner = Map::new();
        inner.insert("format".into(), Value::String(format.as_str().to_owned()));
        single_key_object("not", Value::Object(inner))
    }));
    all_of.extend(leaf.excluded_patterns.iter().map(|pattern| {
        let mut inner = Map::new();
        inner.insert("pattern".into(), Value::String(pattern.as_ref().to_owned()));
        single_key_object("not", Value::Object(inner))
    }));
    // In one object, `contentMediaType` checks the string decoded from the `contentEncoding` beside
    // it. So a single content constraint goes beside `type`, and several each go into their own
    // `allOf` branch.
    let mut contents: Vec<Map<String, Value>> =
        leaf.content_media_types
            .iter()
            .map(|media_type| content_keywords(Some(media_type), None))
            .chain(
                leaf.content_encodings
                    .iter()
                    .map(|encoding| content_keywords(None, Some(encoding))),
            )
            .chain(leaf.encoded_contents.iter().map(|content| {
                content_keywords(Some(&content.media_type), Some(&content.encoding))
            }))
            .collect();
    if contents.len() == 1 {
        map.extend(contents.remove(0));
    } else {
        all_of.extend(contents.into_iter().map(Value::Object));
    }
    // `enum` in every draft, so one form covers Draft 4 as well.
    if !leaf.excluded.is_empty() {
        let members = Value::Array(
            leaf.excluded
                .iter()
                .map(|value| Value::String(value.as_ref().to_owned()))
                .collect(),
        );
        let mut inner = Map::new();
        inner.insert("enum".into(), members);
        map.insert("not".into(), Value::Object(inner));
    }
    if !all_of.is_empty() {
        map.insert("allOf".into(), Value::Array(all_of));
    }
    map
}

fn content_keywords(
    media_type: Option<&Arc<str>>,
    encoding: Option<&Arc<str>>,
) -> Map<String, Value> {
    [
        ("contentMediaType", media_type),
        ("contentEncoding", encoding),
    ]
    .into_iter()
    .filter_map(|(keyword, name)| {
        Some((keyword.to_owned(), Value::String(name?.as_ref().to_owned())))
    })
    .collect()
}

/// Emit a number leaf as `{"type":"number"}` plus its interval bounds, using the exclusive keyword
/// for an endpoint the interval excludes.
fn emit_number(leaf: &NumberLeaf, draft: Draft) -> Map<String, Value> {
    debug_assert!(
        !leaf.excludes_integers || matches!(draft, Draft::Draft4),
        "the integer exclusion survives normalization only under Draft 4"
    );
    let mut map = Map::new();
    map.insert("type".into(), Value::String("number".into()));
    // Draft 4 writes exclusivity as a boolean flag beside the bound; later drafts give it its own
    // numeric keyword.
    let draft4 = matches!(draft, Draft::Draft4);
    for (bound, inclusive_key, exclusive_key) in [
        (leaf.minimum.as_ref(), "minimum", "exclusiveMinimum"),
        (leaf.maximum.as_ref(), "maximum", "exclusiveMaximum"),
    ] {
        let Some(bound) = bound else {
            continue;
        };
        let limit = Value::Number(bound.to_number());
        if bound.is_inclusive() {
            map.insert(inclusive_key.into(), limit);
        } else if draft4 {
            map.insert(inclusive_key.into(), limit);
            map.insert(exclusive_key.into(), Value::Bool(true));
        } else {
            map.insert(exclusive_key.into(), limit);
        }
    }
    emit_divisors(
        &mut map,
        &leaf.multiple_of,
        &leaf.not_multiple_of,
        leaf.excludes_integers,
    );
    map
}

/// Emit an array leaf as `{"type":"array"}` plus its length bounds, distinctness and element schemas.
/// A tuple prefix is named `prefixItems` with an `items` tail in 2020-12, and array-form `items`
/// with an `additionalItems` tail in 2019-09 and earlier.
fn emit_array(leaf: &ArrayLeaf, draft: Draft, subschemas: &mut Subschemas<'_, '_>) -> Value {
    let mut map = Map::new();
    map.insert("type".into(), Value::String("array".into()));
    let tuple_draft = matches!(draft, Draft::Draft202012 | Draft::Unknown);
    if !leaf.prefix.is_empty() {
        let prefix: Vec<Value> = leaf
            .prefix
            .iter()
            .map(|schema| subschemas.take(schema))
            .collect();
        let key = if tuple_draft { "prefixItems" } else { "items" };
        map.insert(key.into(), Value::Array(prefix));
    }
    if let Some(items) = &leaf.items {
        let key = if leaf.prefix.is_empty() || tuple_draft {
            "items"
        } else {
            "additionalItems"
        };
        map.insert(key.into(), subschemas.take(items));
    }
    // What cannot share a key with the leaf's own map takes a clause of its own. The clauses
    // become `allOf` branches beside it, so the leaf's `type` reaches every one of them.
    let mut surplus: Vec<Value> = Vec::new();
    debug_assert!(
        leaf.contains
            .windows(2)
            .all(|pair| pair[0].schema < pair[1].schema),
        "contains entries are sorted and schema-deduplicated"
    );
    debug_assert!(
        !leaf
            .contains
            .iter()
            .any(|entry| entry.minimum.as_ref() == Some(&BoundCardinality::from(1))),
        "a default contains minimum is written as absent"
    );
    let mut entries = leaf.contains.iter();
    if let Some(first) = entries.next() {
        // `contains` holds one schema, so the first entry sits inline and the rest become `allOf`
        // branches.
        insert_contains(&mut map, first, draft, subschemas);
        surplus.extend(entries.map(|other| {
            let mut entry = Map::new();
            insert_contains(&mut entry, other, draft, subschemas);
            Value::Object(entry)
        }));
    }
    match leaf.distinctness {
        Distinctness::Unconstrained => {}
        Distinctness::AllDistinct => {
            map.insert("uniqueItems".into(), Value::Bool(true));
        }
        // A bare `uniqueItems` holds on every non-array, so the negated clause needs the type
        // beside it or it would reject every value that is not an array.
        Distinctness::SomeRepeated => {
            surplus.push(json!({"not": {"type": "array", "uniqueItems": true}}));
        }
    }
    if let Some(min) = &leaf.lengths.minimum {
        map.insert("minItems".into(), Value::Number(min.to_number()));
    }
    if let Some(max) = &leaf.lengths.maximum {
        map.insert("maxItems".into(), Value::Number(max.to_number()));
    }
    if !surplus.is_empty() {
        map.insert("allOf".into(), Value::Array(surplus));
    }
    // An element schema holds over a non-array, so negating one rejects every non-array; the type
    // is what keeps the `contains` entries to arrays.
    debug_assert_eq!(
        map.get("type"),
        Some(&Value::String("array".to_owned())),
        "an array leaf emits its type beside the clauses conjoined with it"
    );
    Value::Object(map)
}

/// Emit one `contains` entry into `map`, written as the draft has it; the count window keys appear
/// only where a draft put them.
///
/// ```text
/// e.g.  `contains: {"type": "string"}` under Draft 4
///       =>  {"not": {"items": {"not": {"type": "string"}}}}
/// ```
fn insert_contains(
    map: &mut Map<String, Value>,
    entry: &ContainsConstraint,
    draft: Draft,
    subschemas: &mut Subschemas<'_, '_>,
) {
    let schema = subschemas.take(&entry.schema);
    if matches!(draft, Draft::Draft4) {
        // Draft 4 has no `contains`: an array holds a matching element exactly when its elements
        // do not all fail the `contains` schema, which `not` and `items` express between them.
        debug_assert!(
            entry.minimum.is_none(),
            "a Draft 4 `contains` has no `minContains`"
        );
        debug_assert!(
            entry.maximum.is_none(),
            "a Draft 4 `contains` has no `maxContains`"
        );
        map.insert(
            "not".into(),
            single_key_object("items", single_key_object("not", schema)),
        );
        return;
    }
    map.insert("contains".into(), schema);
    if let Some(minimum) = &entry.minimum {
        map.insert("minContains".into(), Value::Number(minimum.to_number()));
    }
    if let Some(maximum) = &entry.maximum {
        map.insert("maxContains".into(), Value::Number(maximum.to_number()));
    }
}

/// Emit an object leaf as `{"type":"object"}` plus its key constraint, required keys and bounds.
fn emit_object(leaf: &ObjectLeaf, draft: Draft, subschemas: &mut Subschemas<'_, '_>) -> Value {
    let mut map = Map::new();
    map.insert("type".into(), Value::String("object".into()));
    // Draft 4 has no `propertyNames`, so a key constraint is written as the closed maps it takes to
    // name exactly the keys it accepts.
    let draft4_keys = if matches!(draft, Draft::Draft4) {
        draft4_keys(leaf)
    } else {
        None
    };
    if let Some(names) = &leaf.property_names {
        if draft4_keys.is_none() {
            // Draft 4 ignores `propertyNames`, so reaching it there would silently widen the
            // emitted schema; every key constraint Draft 4 can hold has a closed-map form.
            debug_assert!(
                !matches!(draft, Draft::Draft4),
                "a Draft 4 key constraint reached emit without a closed-map form"
            );
            map.insert("propertyNames".into(), subschemas.take(names));
        }
    }
    match &draft4_keys {
        // One closed map names every accepted key, so the entries sit inside it.
        Some(Draft4Keys::Fused(clause)) => insert_fused_map(&mut map, clause, leaf, subschemas),
        // No single closed map names them, so the constraint gets maps of its own and the entries
        // stay beside them, saying what values the keys hold without closing anything.
        Some(Draft4Keys::Split(clauses)) => {
            insert_entries(&mut map, leaf, subschemas);
            map.insert(
                "allOf".into(),
                Value::Array(clauses.iter().map(emit_closed_clause).collect()),
            );
        }
        None => insert_entries(&mut map, leaf, subschemas),
    }
    if !leaf.required.is_empty() {
        map.insert(
            "required".into(),
            Value::Array(
                leaf.required
                    .iter()
                    .map(|key| Value::String(key.as_ref().to_owned()))
                    .collect(),
            ),
        );
    }
    if let Some(min) = &leaf.sizes.minimum {
        map.insert("minProperties".into(), Value::Number(min.to_number()));
    }
    if let Some(max) = &leaf.sizes.maximum {
        map.insert("maxProperties".into(), Value::Number(max.to_number()));
    }
    let mut violated: Vec<Value> = leaf
        .violations
        .iter()
        .map(|violation| match violation {
            ObjectViolation::NameFails(violated) => {
                single_key_object("not", emit_every_key_holds(violated, draft, subschemas))
            }
            ObjectViolation::UndeclaredValueFails {
                names,
                patterns,
                additional,
            } => {
                let mut inner = Map::new();
                if !names.is_empty() {
                    inner.insert(
                        "properties".into(),
                        Value::Object(
                            names
                                .iter()
                                .map(|name| (name.as_ref().to_owned(), emit_true(draft)))
                                .collect(),
                        ),
                    );
                }
                if !patterns.is_empty() {
                    inner.insert(
                        "patternProperties".into(),
                        Value::Object(
                            patterns
                                .iter()
                                .map(|pattern| (pattern.as_ref().to_owned(), emit_true(draft)))
                                .collect(),
                        ),
                    );
                }
                inner.insert("additionalProperties".into(), subschemas.take(additional));
                single_key_object("not", Value::Object(inner))
            }
            ObjectViolation::PatternValueFails { pattern, schema } => single_key_object(
                "not",
                single_key_object(
                    "patternProperties",
                    Value::Object(
                        [(pattern.as_ref().to_owned(), subschemas.take(schema))]
                            .into_iter()
                            .collect(),
                    ),
                ),
            ),
        })
        .collect();
    if violated.len() == 1 {
        let Value::Object(wrapper) = violated.remove(0) else {
            unreachable!("violation wrappers are objects")
        };
        map.extend(wrapper);
    } else if !violated.is_empty() {
        // A violation can sit beside the split form of a Draft 4 key constraint, which has an
        // `allOf` of its own. Both are `allOf` branches of one leaf, so the lists merge rather than
        // one replacing the other.
        let all_of = match map.remove("allOf") {
            Some(Value::Array(existing)) => existing.into_iter().chain(violated).collect(),
            Some(_) => unreachable!("every `allOf` this module writes is an array"),
            None => violated,
        };
        map.insert("allOf".into(), Value::Array(all_of));
    }
    Value::Object(map)
}

/// Emit the entries closed over `clause`, with one restored for each key or pattern the clause
/// names that has no entry of its own.
fn insert_fused_map(
    map: &mut Map<String, Value>,
    clause: &KeyClause,
    leaf: &ObjectLeaf,
    subschemas: &mut Subschemas<'_, '_>,
) {
    let mut entries: Map<String, Value> = clause
        .keys
        .iter()
        .map(|key| (key.clone(), Value::Object(Map::new())))
        .collect();
    entries.extend(
        leaf.properties
            .iter()
            .map(|(key, schema)| (key.as_ref().to_owned(), subschemas.take(schema))),
    );
    if !entries.is_empty() {
        map.insert("properties".into(), Value::Object(entries));
    }
    let mut patterns: Map<String, Value> = clause
        .patterns
        .iter()
        .map(|pattern| (pattern.clone(), Value::Object(Map::new())))
        .collect();
    patterns.extend(
        leaf.pattern_properties
            .iter()
            .map(|(pattern, schema)| (pattern.as_ref().to_owned(), subschemas.take(schema))),
    );
    if !patterns.is_empty() {
        map.insert("patternProperties".into(), Value::Object(patterns));
    }
    map.insert("additionalProperties".into(), Value::Bool(false));
}

/// Emit the entries that say what a key holds without saying which keys may be present.
fn insert_entries(
    map: &mut Map<String, Value>,
    leaf: &ObjectLeaf,
    subschemas: &mut Subschemas<'_, '_>,
) {
    if !leaf.properties.is_empty() {
        let entries: Map<String, Value> = leaf
            .properties
            .iter()
            .map(|(key, schema)| (key.as_ref().to_owned(), subschemas.take(schema)))
            .collect();
        map.insert("properties".into(), Value::Object(entries));
    }
    if !leaf.pattern_properties.is_empty() {
        let entries: Map<String, Value> = leaf
            .pattern_properties
            .iter()
            .map(|(pattern, schema)| (pattern.as_ref().to_owned(), subschemas.take(schema)))
            .collect();
        map.insert("patternProperties".into(), Value::Object(entries));
    }
    if let Some(additional) = &leaf.additional {
        map.insert("additionalProperties".into(), subschemas.take(additional));
    }
}

/// A closed map over the clause's keys and patterns, saying nothing about the values they hold.
fn emit_closed_clause(clause: &KeyClause) -> Value {
    let mut map = Map::new();
    if !clause.keys.is_empty() {
        let entries: Map<String, Value> = clause
            .keys
            .iter()
            .map(|key| (key.clone(), Value::Object(Map::new())))
            .collect();
        map.insert("properties".into(), Value::Object(entries));
    }
    if !clause.patterns.is_empty() {
        let entries: Map<String, Value> = clause
            .patterns
            .iter()
            .map(|pattern| (pattern.clone(), Value::Object(Map::new())))
            .collect();
        map.insert("patternProperties".into(), Value::Object(entries));
    }
    map.insert("additionalProperties".into(), Value::Bool(false));
    Value::Object(map)
}

/// The schema accepting an object exactly when every key it has satisfies `names`.
///
/// ```text
/// e.g.  {"const": "a"}  under Draft 4
///       =>  {"properties": {"a": {}}, "additionalProperties": false}
/// ```
fn emit_every_key_holds(
    names: &Schema,
    draft: Draft,
    subschemas: &mut Subschemas<'_, '_>,
) -> Value {
    // Draft 4 has no `propertyNames`, so the constraint is written as the closed maps it takes to
    // name exactly the keys it accepts.
    let clauses = matches!(draft, Draft::Draft4)
        .then(|| draft4_key_clauses(names))
        .flatten();
    let Some(clauses) = clauses else {
        // Draft 4 ignores `propertyNames`, so reaching it there would leave a requirement no object
        // can break; every key constraint Draft 4 can hold has a closed-map form.
        debug_assert!(
            !matches!(draft, Draft::Draft4),
            "a Draft 4 key constraint reached emit without a closed-map form"
        );
        return single_key_object("propertyNames", subschemas.take(names));
    };
    debug_assert!(
        !clauses.is_empty(),
        "a key constraint has at least one closed map"
    );
    match clauses.as_slice() {
        [clause] => emit_closed_clause(clause),
        several => single_key_object(
            "allOf",
            Value::Array(several.iter().map(emit_closed_clause).collect()),
        ),
    }
}

/// The keys and patterns one closed map names: a key is accepted when it is named or matched.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
struct KeyClause {
    keys: Vec<String>,
    patterns: Vec<String>,
}

impl KeyClause {
    /// The clause accepting every key either one accepts.
    fn merged(&self, other: &Self) -> Self {
        let mut keys = self.keys.clone();
        keys.extend_from_slice(&other.keys);
        keys.sort_unstable();
        keys.dedup();
        let mut patterns = self.patterns.clone();
        patterns.extend_from_slice(&other.patterns);
        patterns.sort_unstable();
        patterns.dedup();
        Self { keys, patterns }
    }
}

/// How Draft 4 writes an object leaf's key constraint.
enum Draft4Keys {
    /// One closed map names every accepted key, so the leaf's entries fit inside it.
    Fused(KeyClause),
    /// Several closed maps are needed, so the leaf's entries stay outside them.
    Split(Vec<KeyClause>),
}

/// The closed maps expressing `leaf`'s key constraint, or `None` when none of them name it exactly.
fn draft4_keys(leaf: &ObjectLeaf) -> Option<Draft4Keys> {
    let names = leaf.property_names.as_ref()?;
    let clauses = draft4_key_clauses(names)?;
    debug_assert!(
        !clauses.is_empty(),
        "a key constraint has at least one closed map"
    );
    // A lone clause takes the entries in only when it already names every pattern among them: one
    // it leaves out would accept the keys that pattern matches, and an `additionalProperties`
    // beside it would take the place of the `additionalProperties: false` closing the map.
    if let [clause] = clauses.as_slice() {
        if leaf.additional.is_none()
            && leaf.pattern_properties.keys().all(|pattern| {
                clause
                    .patterns
                    .iter()
                    .any(|named| named.as_str() == &**pattern)
            })
        {
            return Some(Draft4Keys::Fused(clause.clone()));
        }
    }
    Some(Draft4Keys::Split(clauses))
}

/// The closed maps every accepted key is named by and no other key is, or `None` for a constraint
/// closed maps cannot name.
fn draft4_key_clauses(names: &Schema) -> Option<Vec<KeyClause>> {
    match names.kind() {
        SchemaKind::Const(value) => Some(vec![KeyClause {
            keys: vec![value.as_value().as_str()?.to_owned()],
            patterns: Vec::new(),
        }]),
        SchemaKind::Enum(values) => {
            let mut keys = Vec::with_capacity(values.as_slice().len());
            for value in values.as_slice() {
                keys.push(value.as_value().as_str()?.to_owned());
            }
            keys.sort_unstable();
            keys.dedup();
            Some(vec![KeyClause {
                keys,
                patterns: Vec::new(),
            }])
        }
        // A key matches every pattern the leaf has, so each pattern closes the map on its own.
        SchemaKind::String(leaf) => {
            let leaf = leaf.get();
            let only_patterns = StringLeaf {
                patterns: leaf.patterns.clone(),
                ..StringLeaf::default()
            };
            // Draft 4 can list the keys an object may hold by name or by pattern, not by length or
            // format.
            if *leaf != only_patterns || leaf.patterns.is_empty() {
                return None;
            }
            Some(
                leaf.patterns
                    .iter()
                    .map(|pattern| KeyClause {
                        keys: Vec::new(),
                        patterns: vec![pattern.as_ref().to_owned()],
                    })
                    .collect(),
            )
        }
        // A key holds the union by holding one branch, so taking one clause from each branch and
        // merging them gives a map every accepted key is named by - one such map per combination.
        // e.g.  anyOf [{"type": "string", "pattern": "^a"}, {"enum": ["x"]}]
        //       intersected with
        //       anyOf [{"type": "string", "pattern": "^b"}, {"enum": ["x"]}]
        //       =>  allOf [
        //             {"properties": {"x": {}}, "patternProperties": {"^a": {}}, "additionalProperties": false},
        //             {"properties": {"x": {}}, "patternProperties": {"^b": {}}, "additionalProperties": false}
        //           ]
        SchemaKind::AnyOf(branches) => {
            let mut clauses = vec![KeyClause::default()];
            for branch in branches.as_slice() {
                let alternatives = draft4_key_clauses(branch)?;
                clauses = clauses
                    .iter()
                    .flat_map(|clause| {
                        alternatives
                            .iter()
                            .map(|alternative| clause.merged(alternative))
                    })
                    .collect();
            }
            clauses.sort_unstable();
            clauses.dedup();
            Some(clauses)
        }
        SchemaKind::True
        | SchemaKind::False
        | SchemaKind::MultiType(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Array(_)
        | SchemaKind::Object(_)
        | SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::Raw(_) => None,
    }
}

/// Emit an integer leaf as `{"type":"integer"}` plus its interval bounds.
fn emit_integer(leaf: &IntegerLeaf) -> Value {
    let mut map = Map::new();
    map.insert("type".into(), Value::String("integer".into()));
    if let Some(min) = &leaf.bounds.minimum {
        map.insert("minimum".into(), Value::Number(min.to_number()));
    }
    if let Some(max) = &leaf.bounds.maximum {
        map.insert("maximum".into(), Value::Number(max.to_number()));
    }
    emit_divisors(&mut map, &leaf.multiple_of, &leaf.not_multiple_of, false);
    Value::Object(map)
}

/// A lone divisor sits beside the other keywords, and a lone excluded constraint under `not`;
/// several of either are written as an `allOf`, since one keyword slot cannot hold them.
fn emit_divisors(
    map: &mut Map<String, Value>,
    divisors: &Divisors,
    excluded: &ExcludedDivisors,
    excludes_integers: bool,
) {
    let step_object = |step: &BoundRational| {
        let mut object = Map::new();
        object.insert("multipleOf".into(), Value::Number(step.to_number()));
        Value::Object(object)
    };
    let mut all_of: Vec<Value> = Vec::new();
    match divisors.as_slice() {
        [] => {}
        [step] => {
            map.insert("multipleOf".into(), Value::Number(step.to_number()));
        }
        steps => all_of.extend(steps.iter().map(step_object)),
    }
    let mut negated: Vec<Value> = Vec::new();
    if excludes_integers {
        negated.push(single_key_object("type", Value::String("integer".into())));
    }
    negated.extend(excluded.as_slice().iter().map(step_object));
    match <[Value; 1]>::try_from(negated) {
        Ok([sole]) => {
            map.insert("not".into(), sole);
        }
        Err(negated) => all_of.extend(
            negated
                .into_iter()
                .map(|inner| single_key_object("not", inner)),
        ),
    }
    if !all_of.is_empty() {
        map.insert("allOf".into(), Value::Array(all_of));
    }
}

/// Emit a standalone `Enum`; collapse to `type:[...]` when the value set saturates one or more JSON types.
fn emit_enum(values: &[CanonicalJson]) -> Value {
    if let Some(set) = SchemaKind::finite_values_saturated_domain(values) {
        return emit_multi_type(set);
    }
    single_key_object(
        "enum",
        Value::Array(values.iter().map(CanonicalJson::to_value).collect()),
    )
}

/// Emit a type set as `{"type": "x"}` for a singleton or `{"type": [...]}` otherwise.
fn emit_multi_type(set: JsonTypeSet) -> Value {
    // `set.iter()` yields in canonical order (null, boolean, integer, ...).
    let mut names = set.iter().map(|ty| ty.to_string());
    match (names.next(), names.next()) {
        (Some(only), None) => single_key_object("type", Value::String(only)),
        (first, second) => {
            let names: Vec<Value> = first
                .into_iter()
                .chain(second)
                .chain(names)
                .map(Value::String)
                .collect();
            single_key_object("type", Value::Array(names))
        }
    }
}

pub(crate) fn schema_uri(draft: Draft) -> Option<&'static str> {
    match draft {
        Draft::Draft4 => Some("http://json-schema.org/draft-04/schema#"),
        Draft::Draft6 => Some("http://json-schema.org/draft-06/schema#"),
        Draft::Draft7 => Some("http://json-schema.org/draft-07/schema#"),
        Draft::Draft201909 => Some("https://json-schema.org/draft/2019-09/schema"),
        Draft::Draft202012 => Some("https://json-schema.org/draft/2020-12/schema"),
        // `Draft::Unknown` (unrecognised `$schema`) has no canonical meta-schema; omit `$schema`.
        _ => None,
    }
}

/// Insert `$schema` into the document, first rewriting a boolean form into its object shape.
fn with_schema_uri(value: Value, uri: &'static str) -> Value {
    let mut map = match value {
        Value::Object(map) => map,
        Value::Bool(true) => Map::new(),
        Value::Bool(false) => {
            let mut map = Map::new();
            map.insert("not".into(), Value::Object(Map::new()));
            map
        }
        other @ (Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_)) => {
            unreachable!("emit yields only objects or booleans: {other:?}")
        }
    };
    map.insert("$schema".into(), Value::String(uri.into()));
    Value::Object(map)
}
