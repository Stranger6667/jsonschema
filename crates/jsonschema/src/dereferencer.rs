use std::{borrow::Cow, mem, ops::Index, ptr, slice, sync::Arc};

use ahash::{AHashMap, AHashSet};
use jsonschema_value::Json;
#[cfg(feature = "resolve-async")]
use referencing::AsyncRetrieve;
use referencing::{Draft, Resolved, Resolver, ResourceRef, Retrieve, Uri};
use serde_json::{Map, Value};

use crate::{
    bundler::is_ignored_conditional_branch, canonical::emit::schema_uri, compiler,
    options::ValidationOptions,
};

fn dereference_from_registry(
    schema: &Value,
    draft: Draft,
    registry: &referencing::Registry<'_>,
    given_registry: Option<&referencing::Registry<'_>>,
    base_uri: &Uri<String>,
) -> Result<Value, referencing::Error> {
    let draft = compiler::settled_draft(draft, registry, base_uri)?;
    let mut separate = AHashSet::default();
    let mut kept = AHashSet::default();
    let mut keeps_overridden = true;
    loop {
        let output = registry.resolver(base_uri.clone());
        let resolver = output.in_subresource(draft.create_resource_ref(schema))?;
        let mut dereferencer = Dereferencer {
            kept,
            separate,
            ..Dereferencer::default()
        };
        let root = Place {
            value: schema,
            draft,
            is_ignored: false,
            resolver: dereferencer.resolvers.add(resolver),
            output: dereferencer.resolvers.add(output),
        };
        let output = dereferencer.run(root)?;
        // Which references stay is known only at the end
        let repeated = dereferencer.take_repeated();
        let more = if keeps_overridden {
            dereferencer.schemas_to_keep(registry, given_registry)?
        } else {
            Some(AHashSet::default())
        };
        let Some(more) = more else {
            // Without the kept schemas, the output may not need what they refer to
            keeps_overridden = false;
            kept = AHashSet::default();
            separate = AHashSet::default();
            continue;
        };
        if repeated.is_empty() && more.is_empty() {
            return dereferencer.write(output);
        }
        separate = dereferencer.separate;
        separate.extend(repeated);
        kept = dereferencer.kept;
        kept.extend(more);
    }
}

pub(crate) fn dereference_with_options<F: Json>(
    config: &ValidationOptions<'_, Arc<dyn Retrieve>, F>,
    schema: &Value,
) -> Result<Value, referencing::Error> {
    let draft = config.draft_for(schema)?;
    let resource = draft.create_resource_ref(schema);
    if let Some(registry) = config.registry {
        let base_uri =
            compiler::resolve_base_uri(config.base_uri.as_ref(), compiler::root_id(resource))?;
        let registry = registry
            .add(base_uri.as_str(), resource)?
            .retriever(config.retriever.clone())
            .draft(draft)
            .skip_ignored_conditionals()
            .prepare()?;
        let base_uri = compiler::normalize_base_uri(&registry, &base_uri);
        return dereference_from_registry(schema, draft, &registry, config.registry, &base_uri);
    }
    let (registry, base_uri) = compiler::build_registry(config, draft, resource)?;
    dereference_from_registry(schema, draft, &registry, None, &base_uri)
}

#[cfg(feature = "resolve-async")]
pub(crate) async fn dereference_with_options_async<F: Json>(
    config: &ValidationOptions<'_, Arc<dyn AsyncRetrieve>, F>,
    schema: &Value,
) -> Result<Value, referencing::Error> {
    let draft = config.draft_for(schema).await?;
    let resource = draft.create_resource_ref(schema);
    if let Some(registry) = config.registry {
        let base_uri =
            compiler::resolve_base_uri(config.base_uri.as_ref(), compiler::root_id(resource))?;
        let registry = registry
            .add(base_uri.as_str(), resource)?
            .async_retriever(config.retriever.clone())
            .draft(draft)
            .skip_ignored_conditionals()
            .async_prepare()
            .await?;
        let base_uri = compiler::normalize_base_uri(&registry, &base_uri);
        return dereference_from_registry(schema, draft, &registry, config.registry, &base_uri);
    }
    let (registry, base_uri) = compiler::build_registry_async(config, draft, resource).await?;
    dereference_from_registry(schema, draft, &registry, None, &base_uri)
}

// Most real schemas stay far below; an output of this size can take over a gigabyte
const MAX_OUTPUT_VALUES: usize = 5_000_000;

// Most real schemas stay below a hundred levels. Parts that are the same as in the schema are not
// counted.
const MAX_OUTPUT_DEPTH: usize = 500;

// `$ref` siblings that neither validate nor change how adjacent keywords apply
const MERGEABLE_SIBLINGS: &[&str] = &[
    "$schema",
    "$id",
    "$anchor",
    "$comment",
    "$defs",
    "definitions",
    "title",
    "description",
    "default",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
];

// `$ref` siblings whose meaning depends on the resource and the draft they are written in
const RESOURCE_SIBLINGS: &[&str] = &["$id", "$anchor", "$defs", "definitions"];

// Whether `evaluate` reports `keyword`, one of `MERGEABLE_SIBLINGS`
fn is_annotation(keyword: &str) -> bool {
    !keyword.starts_with('$') && keyword != "definitions"
}

// The URI of `schema` that its copies share. `resolver` has the base URI inside `schema`
fn identifier_uri(schema: ResourceRef<'_>, resolver: &Resolver<'_>) -> Option<String> {
    let base_uri = resolver.base_uri();
    if schema.id().is_some() {
        return Some(base_uri.to_string());
    }
    let keyword = schema.draft().id_keyword();
    let object = schema.contents().as_object()?;
    let anchor = object.get(keyword)?.as_str()?;
    is_anchor(keyword, object, schema.draft()).then(|| format!("{base_uri}{anchor}"))
}

// The meta-schema that `contents` is written under: a custom one by its own URI, otherwise that of
// `draft`
fn meta_schema_uri<'a>(
    draft: Draft,
    resolver: &'a Resolver<'_>,
    contents: &'a Value,
) -> Option<&'a str> {
    resolver
        .dialect(contents)
        .filter(|uri| Draft::from_schema_uri(uri) == Draft::Unknown)
        .or_else(|| schema_uri(draft))
}

/// The resolvers in use, by index. Those of an inner schema come after those around it.
#[derive(Default)]
struct Resolvers<'a>(Vec<Resolver<'a>>);

impl<'a> Resolvers<'a> {
    fn add(&mut self, resolver: Resolver<'a>) -> usize {
        self.0.push(resolver);
        self.0.len() - 1
    }

    /// The resolver inside `resource`; most subschemas have no identifier and share the one around
    /// them.
    fn descend(
        &mut self,
        resolver: usize,
        resource: ResourceRef<'_>,
    ) -> Result<usize, referencing::Error> {
        if resource.id().is_none() {
            return Ok(resolver);
        }
        let inner = self[resolver].descend_into(resource)?;
        Ok(self.add(inner))
    }
}

impl<'a> Index<usize> for Resolvers<'a> {
    type Output = Resolver<'a>;

    fn index(&self, index: usize) -> &Resolver<'a> {
        &self.0[index]
    }
}

/// A reference and the schema it leads to.
struct Reference<'a> {
    keyword: &'static str,
    /// The base URI that `uri` resolves against
    base_uri: Arc<Uri<String>>,
    uri: Cow<'a, str>,
    target: &'a Value,
    /// Has the base URI inside the target.
    resolver: usize,
    draft: Draft,
}

/// A `$dynamicRef` or `$recursiveRef`.
enum DynamicReference<'a> {
    /// Leads to the same target where the output goes, so it stays as written.
    Stays(RemainingReference<'a>),
    Moves(Box<Reference<'a>>),
}

impl<'a> DynamicReference<'a> {
    fn new(
        obj: &'a Map<String, Value>,
        place: &Place<'a>,
        resolvers: &mut Resolvers<'a>,
    ) -> Option<Self> {
        let resolver = &resolvers[place.resolver];
        let keyword = dynamic_keywords(place.draft)?.reference;
        let uri = obj.get(keyword)?.as_str()?;
        let lookup = |resolver: &Resolver<'a>| {
            if keyword == "$recursiveRef" {
                resolver.lookup_recursive_ref()
            } else {
                resolver.lookup_dynamic_ref(uri)
            }
        };
        // Building the schema reports one that does not resolve
        let (target, inner_resolver, inner_draft) = lookup(resolver).ok()?.into_inner();
        let is_target = |found: Resolved<'_>| ptr::eq(found.contents(), target);
        if lookup(&resolvers[place.output]).is_ok_and(is_target) {
            return Some(DynamicReference::Stays(RemainingReference {
                uri: Cow::Borrowed(uri),
                resolver: resolver.clone(),
                target: WrittenSchema {
                    value: target,
                    draft: inner_draft,
                    resolver: inner_resolver,
                },
            }));
        }
        let (base_uri, uri) = if resolver.lookup(uri).is_ok_and(is_target) {
            (resolver.base_uri(), Cow::Borrowed(uri))
        } else {
            // The dynamic scope leads to the same fragment of another resource
            let fragment = uri.rsplit_once('#').map_or("", |(_, fragment)| fragment);
            (
                inner_resolver.base_uri(),
                Cow::Owned(format!("#{fragment}")),
            )
        };
        Some(DynamicReference::Moves(Box::new(Reference {
            keyword,
            base_uri,
            uri,
            target,
            resolver: resolvers.add(inner_resolver),
            draft: inner_draft,
        })))
    }
}

impl Reference<'_> {
    /// The URI that leads to the target from where `output` is.
    fn uri_in(&self, output: &Resolver<'_>) -> Result<String, referencing::Error> {
        if output.base_uri() == self.base_uri {
            return Ok(self.uri.to_string());
        }
        let uri = output.resolve_uri(&self.base_uri.borrow(), &self.uri)?;
        Ok(uri.to_string())
    }

    /// Whether the target is a document whose identifier is also that of a different one, or one
    /// without an identifier that a `$dynamicRef` or `$recursiveRef` may need to name.
    fn needs_identifier(&self, resolver: &Resolver<'_>, output: &Resolver<'_>) -> bool {
        if self.draft.create_resource_ref(self.target).id().is_some() {
            return resolver.has_shared_id();
        }
        // A JSON Pointer leads into a document
        !self.uri.contains("#/")
            && output.base_uri() != resolver.base_uri()
            && has_dynamic_keyword(self.target, self.draft, resolver)
            && resolver
                .lookup("#")
                .is_ok_and(|root| ptr::eq(root.contents(), self.target))
    }
}

struct DynamicKeywords {
    reference: &'static str,
    anchor: &'static str,
}

fn dynamic_keywords(draft: Draft) -> Option<DynamicKeywords> {
    match draft {
        Draft::Draft201909 => Some(DynamicKeywords {
            reference: "$recursiveRef",
            anchor: "$recursiveAnchor",
        }),
        Draft::Draft202012 | Draft::Unknown => Some(DynamicKeywords {
            reference: "$dynamicRef",
            anchor: "$dynamicAnchor",
        }),
        _ => None,
    }
}

// Whether references in the resource of `schema` find it by its `keyword`
fn is_anchor(keyword: &str, schema: &Map<String, Value>, draft: Draft) -> bool {
    match draft {
        Draft::Draft4 | Draft::Draft6 | Draft::Draft7 => {
            keyword == draft.id_keyword()
                && schema[keyword]
                    .as_str()
                    .is_some_and(|id| id.starts_with('#'))
        }
        Draft::Draft201909 => matches!(keyword, "$anchor" | "$recursiveAnchor"),
        _ => matches!(keyword, "$anchor" | "$dynamicAnchor"),
    }
}

// Whether the resource with `value` has a keyword that reads or extends the dynamic scope
fn has_dynamic_keyword(value: &Value, draft: Draft, resolver: &Resolver<'_>) -> bool {
    let has_own = dynamic_keywords(draft).is_some_and(|keywords| {
        value.get(keywords.reference).is_some() || value.get(keywords.anchor).is_some()
    });
    has_own
        || draft.subresources_of(value).any(|subschema| {
            let draft = resolver.detect_draft(draft, subschema);
            draft.create_resource_ref(subschema).id().is_none()
                && has_dynamic_keyword(subschema, draft, resolver)
        })
}

fn count_values(value: &Value) -> usize {
    match value {
        Value::Object(object) => 1 + object.values().map(count_values).sum::<usize>(),
        Value::Array(array) => 1 + array.iter().map(count_values).sum::<usize>(),
        _ => 1,
    }
}

fn written_keywords(object: &Map<String, Value>) -> impl Iterator<Item = (&str, Output<'_>)> {
    object
        .iter()
        .map(|(keyword, value)| (keyword.as_str(), Output::Written(value)))
}

/// A part of the dereferenced schema.
#[derive(Clone, Copy)]
enum Output<'a> {
    /// The same as in the schema.
    Written(&'a Value),
    /// An index in [`Dereferencer::built`]. References to one target can share it.
    Built(usize),
}

impl Output<'_> {
    fn is_same(self, other: Self) -> bool {
        matches!((self, other), (Output::Written(left), Output::Written(right)) if ptr::eq(left, right))
    }
}

/// A value that differs from the schema. An index instead of the nested value keeps dropping it
/// from overflowing the stack.
enum Built<'a> {
    Object(Vec<(&'a str, Output<'a>)>),
    Array(Vec<Output<'a>>),
    Text(String),
}

/// A value where a schema can be, and where its dereferenced form goes.
struct Place<'a> {
    value: &'a Value,
    draft: Draft,
    /// The value never applies, and the registry may not hold its targets, so its references stay
    /// as written.
    is_ignored: bool,
    /// Has the base URI inside `value`.
    resolver: usize,
    /// Has the base URI around the dereferenced form. It differs from the one of `resolver` inside
    /// an inlined target.
    output: usize,
}

/// The addresses of the subschemas of a schema, sorted.
struct Subschemas(Vec<*const Value>);

impl Subschemas {
    fn new(schema: &Value, draft: Draft) -> Self {
        let mut addresses: Vec<_> = draft.subresources_of(schema).map(ptr::from_ref).collect();
        addresses.sort_unstable();
        Subschemas(addresses)
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn contains(&self, value: &Value) -> bool {
        self.0.binary_search(&ptr::from_ref(value)).is_ok()
    }
}

/// The members of a keyword value that holds schemas.
struct Members<'a> {
    /// The names, if the keyword value is an object.
    names: Option<&'a Map<String, Value>>,
    values: Vec<Output<'a>>,
    /// The first of `values` that is not dereferenced.
    position: usize,
    is_changed: bool,
}

impl<'a> Members<'a> {
    /// The members of `value`, if one of them is in `subschemas`.
    fn new(value: &'a Value, subschemas: &Subschemas) -> Option<Self> {
        let is_subschema = |value: &Value| subschemas.contains(value);
        let (names, values) = match value {
            Value::Object(object) if object.values().any(is_subschema) => {
                (Some(object), object.values().map(Output::Written).collect())
            }
            Value::Array(array) if array.iter().any(is_subschema) => {
                (None, array.iter().map(Output::Written).collect())
            }
            _ => return None,
        };
        Some(Members {
            names,
            values,
            position: 0,
            is_changed: false,
        })
    }

    fn into_built(self) -> Built<'a> {
        match self.names {
            Some(object) => {
                Built::Object(object.keys().map(String::as_str).zip(self.values).collect())
            }
            None => Built::Array(self.values),
        }
    }
}

/// A schema object that is being dereferenced.
struct Schema<'a> {
    place: Place<'a>,
    object: &'a Map<String, Value>,
    /// Only these are schemas; every other keyword value is data, even if it holds `$ref`.
    subschemas: Subschemas,
    /// The `$dynamicRef` or `$recursiveRef` that does not stay.
    moved_keyword: Option<&'static str>,
    drops_anchor: bool,
    /// The keywords of the dereferenced form.
    keywords: Vec<(&'a str, Output<'a>)>,
    /// The first of `keywords` that is not dereferenced.
    position: usize,
    /// The value of the keyword at `position`, if it holds schemas.
    members: Option<Members<'a>>,
    /// Whether the dereferenced form differs from the schema.
    is_changed: bool,
    /// The target of the reference, if it goes under `allOf`.
    target: Option<Output<'a>>,
    /// The `$dynamicRef` or `$recursiveRef` beside `$ref`, until it is being inlined.
    dynamic: Option<Box<Reference<'a>>>,
    are_siblings_dereferenced: bool,
    /// The number of [`Resolvers`] in use where the schemas inside it start.
    resolvers: usize,
}

impl<'a> Schema<'a> {
    fn stays(&self, keyword: &str) -> bool {
        Some(keyword) != self.moved_keyword
            && !(self.drops_anchor && is_anchor(keyword, self.object, self.place.draft))
    }

    // Since 2019-09 `$ref` applies next to its siblings; earlier drafts ignore them
    fn ignores_siblings(&self) -> bool {
        self.place.draft < Draft::Draft201909
    }

    // Earlier drafts keep only siblings that neither validate nor set the base URI
    fn keeps_beside(&self, reference: &Reference<'_>, keyword: &str) -> bool {
        keyword != reference.keyword
            && self.stays(keyword)
            && (!self.ignores_siblings()
                || (MERGEABLE_SIBLINGS.contains(&keyword) && keyword != "$id"))
    }

    /// The next of `keywords`, or of their members, that is a schema.
    fn next_subschema(
        &mut self,
        dereferencer: &mut Dereferencer<'a>,
    ) -> Result<Option<&'a Value>, referencing::Error> {
        loop {
            if let Some(mut members) = self.members.take() {
                while let Some(&mut Output::Written(value)) =
                    members.values.get_mut(members.position)
                {
                    if self.subschemas.contains(value) {
                        self.members = Some(members);
                        return Ok(Some(value));
                    }
                    dereferencer.count(count_values(value))?;
                    members.position += 1;
                }
                if members.is_changed {
                    self.keywords[self.position].1 = dereferencer.build(members.into_built());
                    self.is_changed = true;
                }
                self.position += 1;
            }
            let Some((_, output)) = self.keywords.get(self.position) else {
                return Ok(None);
            };
            if let Output::Written(value) = *output {
                if self.subschemas.contains(value) {
                    return Ok(Some(value));
                }
                if let Some(members) = Members::new(value, &self.subschemas) {
                    dereferencer.count(1)?;
                    self.members = Some(members);
                    continue;
                }
                dereferencer.count(count_values(value))?;
            }
            self.position += 1;
        }
    }

    /// Puts the dereferenced form of the value that `next_subschema` found in its place.
    fn replace_next(&mut self, output: Output<'a>) {
        let (value, is_changed) = if let Some(members) = &mut self.members {
            members.position += 1;
            (
                members.values.get_mut(members.position - 1),
                &mut members.is_changed,
            )
        } else {
            self.position += 1;
            let keyword = self.keywords.get_mut(self.position - 1);
            (keyword.map(|(_, value)| value), &mut self.is_changed)
        };
        *is_changed |= value.is_some_and(|value| !mem::replace(value, output).is_same(output));
    }
}

/// A target that is being inlined, and the state around it.
struct Target<'a> {
    /// The schema with the reference to it.
    schema: Box<Schema<'a>>,
    reference: Reference<'a>,
    /// The number of targets around it, with itself.
    depth: usize,
    values: usize,
    reference_uri: Option<Arc<Uri<String>>>,
    outermost: usize,
    /// The number of [`Resolvers`] in use around it.
    resolvers: usize,
    outer_resolvers: usize,
}

/// A schema or target that waits until the value inside it is dereferenced.
enum Pending<'a> {
    Schema(Box<Schema<'a>>),
    Target(Target<'a>),
    /// Takes the URI as its identifier.
    Identified(Arc<Uri<String>>, Draft),
}

enum Step<'a> {
    Enter(Place<'a>),
    /// The dereferenced form takes the base URI of the resolver as its identifier.
    EnterIdentified(Place<'a>),
    /// The value that the innermost [`Pending`] waits for.
    Finished(Output<'a>),
}

/// What stands where a reference was.
enum Inlined<'a> {
    /// The target is being inlined around the reference, so its URI stays.
    Circular(String),
    Target {
        schema: Output<'a>,
        is_other_draft: bool,
    },
}

/// A target that references led to.
struct Entered {
    base_uri: Arc<Uri<String>>,
    draft: Draft,
    /// The number of targets around it, with itself, while it is being inlined.
    depth: Option<usize>,
}

/// An inlined target and its size.
#[derive(Clone, Copy)]
struct Shared<'a> {
    schema: Output<'a>,
    values: usize,
}

/// A schema as it is written.
#[derive(Clone)]
struct WrittenSchema<'a> {
    value: &'a Value,
    draft: Draft,
    /// Has the base URI inside `value`.
    resolver: Resolver<'a>,
}

impl<'a> WrittenSchema<'a> {
    fn subschemas(&self) -> impl Iterator<Item = Self> + '_ {
        self.draft.subresources_of(self.value).filter_map(|value| {
            let draft = self.resolver.detect_draft(self.draft, value);
            let resource = draft.create_resource_ref(value);
            Some(WrittenSchema {
                value,
                draft,
                resolver: self.resolver.in_subresource(resource).ok()?,
            })
        })
    }

    fn reference(&self) -> Option<RemainingReference<'a>> {
        let uri = self.value.get("$ref")?.as_str()?;
        // Building the schema reports one that does not resolve
        let (value, resolver, draft) = self.resolver.lookup(uri).ok()?.into_inner();
        Some(RemainingReference {
            uri: Cow::Borrowed(uri),
            resolver: self.resolver.clone(),
            target: WrittenSchema {
                value,
                draft,
                resolver,
            },
        })
    }
}

/// Where a reference that stays is. A schema can have one in two keywords, and a dynamic one leads to
/// different targets in different copies.
#[derive(PartialEq, Eq, Hash)]
struct ReferencePlace {
    schema: *const Value,
    keyword: &'static str,
    target: *const Value,
}

/// A reference that stays in the output.
#[derive(Clone)]
struct RemainingReference<'a> {
    uri: Cow<'a, str>,
    /// Has the base URI that `uri` resolves against.
    resolver: Resolver<'a>,
    target: WrittenSchema<'a>,
}

impl<'a> RemainingReference<'a> {
    fn fragment(&self) -> &str {
        self.uri
            .split_once('#')
            .map_or("", |(_, fragment)| fragment)
    }

    /// The resource that `uri` leads into.
    fn resource(&self) -> Result<WrittenSchema<'a>, referencing::Error> {
        let document = self.uri.split_once('#').map_or(&*self.uri, |(uri, _)| uri);
        let document = if document.is_empty() { "#" } else { document };
        let (value, resolver, draft) = self.resolver.lookup(document)?.into_inner();
        Ok(WrittenSchema {
            value,
            draft,
            resolver,
        })
    }

    /// The URI that leads to copies of the target too. A JSON Pointer leads to the original.
    fn uri_of_copies(&self) -> Option<String> {
        let WrittenSchema {
            value,
            draft,
            resolver,
        } = &self.target;
        match self.fragment() {
            "" => Some(resolver.base_uri().to_string()),
            fragment if fragment.starts_with('/') => None,
            _ => identifier_uri(draft.create_resource_ref(value), resolver),
        }
    }
}

/// A schema whose `$ref` overrides the keywords beside it, so its dereferenced form lacks them.
struct OverridingSchema<'a> {
    schema: WrittenSchema<'a>,
    /// The values of these keywords.
    overridden: Vec<&'a Value>,
}

/// The values below overridden keywords, each with the index of the schema around those keywords,
/// sorted.
struct OverriddenValues(Vec<(*const Value, usize)>);

impl OverriddenValues {
    fn new(schemas: &[OverridingSchema<'_>]) -> Self {
        let mut addresses = Vec::new();
        for (index, schema) in schemas.iter().enumerate() {
            let mut values = schema.overridden.clone();
            while let Some(value) = values.pop() {
                addresses.push((ptr::from_ref(value), index));
                match value {
                    Value::Object(object) => values.extend(object.values()),
                    Value::Array(array) => values.extend(array),
                    _ => {}
                }
            }
        }
        addresses.sort_unstable();
        OverriddenValues(addresses)
    }

    /// The schemas whose `$ref` overrides `value`.
    fn schemas_around(&self, value: &Value) -> impl Iterator<Item = usize> + '_ {
        let value = ptr::from_ref(value);
        let start = self.0.partition_point(|(address, _)| *address < value);
        self.0[start..]
            .iter()
            .take_while(move |(address, _)| *address == value)
            .map(|(_, index)| *index)
    }
}

/// The references that stay in the output, with those in schemas as written.
struct AllRemaining<'a> {
    references: Vec<RemainingReference<'a>>,
    /// The schemas whose references are in `references`.
    written: AHashSet<*const Value>,
}

impl<'a> AllRemaining<'a> {
    fn extend_from(&mut self, schema: &WrittenSchema<'a>) {
        let mut schemas = vec![schema.clone()];
        while let Some(schema) = schemas.pop() {
            if self.written.insert(ptr::from_ref(schema.value)) {
                self.references.extend(schema.reference());
                schemas.extend(schema.subschemas());
            }
        }
    }
}

/// Dereferences a schema with a stack on the heap, as references can nest schemas deeper than the
/// call stack allows.
#[derive(Default)]
struct Dereferencer<'a> {
    pending: Vec<Pending<'a>>,
    resolvers: Resolvers<'a>,
    /// Finished schemas, whose memory the next ones take. The boxes move to and from `pending`.
    #[allow(clippy::vec_box)]
    spare: Vec<Box<Schema<'a>>>,
    built: Vec<Built<'a>>,
    /// Every reference to a schema finds it at the same address in the registry.
    targets: AHashMap<*const Value, Entered>,
    /// The inlined targets by the base URI where their references are.
    shared: AHashMap<(*const Value, Arc<Uri<String>>), Shared<'a>>,
    /// Whether some target has different base URIs or drafts, so what it leads to differs too.
    has_ambiguous_target: bool,
    /// The number of targets being inlined.
    depth: usize,
    /// The base URI where the reference to the innermost one is.
    reference_uri: Option<Arc<Uri<String>>>,
    /// The depth of the outermost target that decides how the innermost one is inlined: there a
    /// reference to it is circular, elsewhere it is inlined. A target that only refers to itself is
    /// not one, because it is circular everywhere.
    outermost: usize,
    /// The JSON values in the output.
    values: usize,
    /// The number of [`Resolvers`] in use around the innermost target. A schema in it with a later
    /// one is in a resource that is inlined with its identifier.
    outer_resolvers: usize,
    /// The schemas whose dereferenced form is where JSON Pointers to them lead.
    visited: Vec<*const Value>,
    remaining: AHashMap<ReferencePlace, RemainingReference<'a>>,
    overriding: Vec<OverridingSchema<'a>>,
    /// The addresses of the schemas that stay as written, with the keywords that `$ref` overrides.
    kept: AHashSet<*const Value>,
    kept_schemas: Vec<WrittenSchema<'a>>,
    /// The schemas in the output with an identifier.
    identified: AHashSet<*const Value>,
    /// The URIs of the targets that annotations beside a reference are merged into.
    annotated: AHashSet<String>,
    /// The URIs of the targets that go under `allOf` beside annotations.
    separate: AHashSet<String>,
}

impl<'a> Dereferencer<'a> {
    fn run(&mut self, root: Place<'a>) -> Result<Output<'a>, referencing::Error> {
        let mut step = Step::Enter(root);
        loop {
            step = match step {
                Step::Enter(place) => self.enter(place)?,
                Step::EnterIdentified(place) => self.enter_identified(place)?,
                Step::Finished(output) => match self.pending.pop() {
                    Some(Pending::Schema(mut schema)) => {
                        self.resolvers.0.truncate(schema.resolvers);
                        schema.replace_next(output);
                        self.dereference_next(schema)?
                    }
                    Some(Pending::Target(target)) => {
                        self.resolvers.0.truncate(target.resolvers);
                        self.leave_target(target, output)?
                    }
                    Some(Pending::Identified(uri, draft)) => {
                        Step::Finished(self.identify(output, &uri, draft)?)
                    }
                    None => return Ok(output),
                },
            }
        }
    }

    fn count(&mut self, values: usize) -> Result<(), referencing::Error> {
        self.values += values;
        if self.values > MAX_OUTPUT_VALUES {
            return Err(referencing::Error::DereferencedSchemaTooLarge {
                limit: MAX_OUTPUT_VALUES,
            });
        }
        Ok(())
    }

    /// The URIs in `annotated` that a reference may use, which repeats the annotations where it is.
    fn take_repeated(&mut self) -> AHashSet<String> {
        let mut annotated = mem::take(&mut self.annotated);
        if annotated.is_empty() {
            return annotated;
        }
        let visited: AHashSet<_> = self.visited.iter().copied().collect();
        // A target outside the output has its references as written, and they can use any URI
        let is_in_output = |reference: &RemainingReference<'_>| {
            let target = ptr::from_ref(reference.target.value);
            visited.contains(&target) || self.identified.contains(&target)
        };
        if self.remaining.values().all(is_in_output) {
            let used: AHashSet<_> = self
                .remaining
                .values()
                .filter_map(RemainingReference::uri_of_copies)
                .collect();
            annotated.retain(|uri| used.contains(uri));
        }
        annotated
    }

    fn build(&mut self, value: Built<'a>) -> Output<'a> {
        self.built.push(value);
        Output::Built(self.built.len() - 1)
    }

    fn enter(&mut self, mut place: Place<'a>) -> Result<Step<'a>, referencing::Error> {
        // An `$id` kept in the dereferenced form sets the base URI there. No relative one resolves
        // against a base URI such as a URN, so it becomes absolute.
        let resource = place.draft.create_resource_ref(place.value);
        match self.resolvers.descend(place.output, resource) {
            Ok(output) => {
                if output != place.output {
                    self.identified.insert(place.value);
                }
                place.output = output;
                self.enter_schema(place)
            }
            Err(_) => self.enter_identified(place),
        }
    }

    fn enter_identified(&mut self, mut place: Place<'a>) -> Result<Step<'a>, referencing::Error> {
        let uri = self.resolvers[place.resolver].base_uri();
        let (_, resolver, _) = self.resolvers[place.output]
            .enter_resource(&uri)?
            .into_inner();
        place.output = self.resolvers.add(resolver);
        self.pending.push(Pending::Identified(uri, place.draft));
        self.enter_schema(place)
    }

    fn identify(
        &mut self,
        output: Output<'a>,
        uri: &Uri<String>,
        draft: Draft,
    ) -> Result<Output<'a>, referencing::Error> {
        let Some(mut keywords) = self.keywords(output) else {
            return Ok(output);
        };
        let keyword = if draft == Draft::Draft4 { "id" } else { "$id" };
        let id = self.build(Built::Text(uri.to_string()));
        if let Some((_, replaced)) = keywords.iter_mut().find(|(name, _)| *name == keyword) {
            *replaced = id;
        } else {
            self.count(1)?;
            keywords.push((keyword, id));
        }
        Ok(self.build(Built::Object(keywords)))
    }

    /// Whether JSON Pointers to the value of `place` lead to its dereferenced form, which has
    /// `base_uri` around it. They do not lead to an inlined copy.
    fn is_original(&self, place: &Place<'a>, base_uri: &Uri<String>) -> bool {
        place.output >= self.outer_resolvers
            && *base_uri == *self.resolvers[place.resolver].base_uri()
    }

    // Dereferences the value of `place`, whose own identifier its resolvers already follow
    fn enter_schema(&mut self, place: Place<'a>) -> Result<Step<'a>, referencing::Error> {
        let value = place.value;
        let address = ptr::from_ref(value);
        let base_uri = self.resolvers[place.output].base_uri();
        let is_original = self.is_original(&place, &base_uri);
        if is_original && !place.is_ignored {
            self.visited.push(value);
        }
        let is_kept = is_original && self.kept.contains(&address);
        if is_kept {
            self.kept_schemas.push(WrittenSchema {
                value,
                draft: place.draft,
                resolver: self.resolvers[place.resolver].clone(),
            });
        }
        let object = match value {
            Value::Object(object) if !is_kept => object,
            _ => {
                self.count(count_values(value))?;
                return Ok(Step::Finished(Output::Written(value)));
            }
        };
        let mut dynamic = None;
        let mut static_reference = None;
        if !place.is_ignored {
            if let Some(keywords) = dynamic_keywords(place.draft)
                .filter(|keywords| object.contains_key(keywords.reference))
            {
                match DynamicReference::new(object, &place, &mut self.resolvers) {
                    Some(DynamicReference::Stays(reference)) => {
                        let place = ReferencePlace {
                            schema: address,
                            keyword: keywords.reference,
                            target: ptr::from_ref(reference.target.value),
                        };
                        self.remaining.entry(place).or_insert(reference);
                    }
                    Some(DynamicReference::Moves(reference)) => dynamic = Some(reference),
                    None => {}
                }
                // Where it leads depends on every schema around it
                self.outermost = 0;
            }
            static_reference = object.get("$ref").and_then(Value::as_str);
        }
        // The original keeps its anchor. References and dynamic scopes that use it could lead to a
        // copy that has it too. Before 2019-09 the original in the same resource may be below a
        // keyword that `$ref` overrides, so the output may hold only copies of it.
        let drops_anchor = self.reference_uri.as_ref() == Some(&base_uri)
            && (place.draft >= Draft::Draft201909
                || base_uri != self.resolvers[place.resolver].base_uri());
        let subschemas = Subschemas::new(value, place.draft);
        let has_reference = static_reference.is_some() || dynamic.is_some();
        if !has_reference && !drops_anchor && subschemas.is_empty() {
            self.count(count_values(value))?;
            return Ok(Step::Finished(Output::Written(value)));
        }

        let schema = Schema {
            object,
            subschemas,
            moved_keyword: dynamic.as_ref().map(|reference| reference.keyword),
            drops_anchor,
            keywords: Vec::new(),
            position: 0,
            members: None,
            is_changed: has_reference,
            target: None,
            dynamic,
            are_siblings_dereferenced: false,
            resolvers: 0,
            place,
        };
        let mut schema = match self.spare.pop() {
            Some(mut spare) => {
                *spare = schema;
                spare
            }
            None => Box::new(schema),
        };
        let reference = if let Some(uri) = static_reference {
            let resolver = &self.resolvers[schema.place.resolver];
            let (target, inner_resolver, inner_draft) = resolver.lookup(uri)?.into_inner();
            Some(Reference {
                keyword: "$ref",
                base_uri: resolver.base_uri(),
                uri: Cow::Borrowed(uri),
                target,
                resolver: self.resolvers.add(inner_resolver),
                draft: inner_draft,
            })
        } else {
            schema.dynamic.take().map(|reference| *reference)
        };
        if let Some(reference) = reference {
            return self.inline(schema, reference);
        }
        self.count(1)?;
        schema.keywords = written_keywords(object)
            .filter(|(k, _)| schema.stays(k))
            .collect();
        schema.is_changed = schema.keywords.len() < object.len();
        self.dereference_next(schema)
    }

    fn finish(&mut self, schema: Box<Schema<'a>>, output: Output<'a>) -> Step<'a> {
        self.spare.push(schema);
        Step::Finished(output)
    }

    // Dereferences the next schema inside `schema`
    fn dereference_next(
        &mut self,
        mut schema: Box<Schema<'a>>,
    ) -> Result<Step<'a>, referencing::Error> {
        if let Some(value) = schema.next_subschema(self)? {
            let place = &schema.place;
            // A `$schema` below the root switches the draft
            let draft = self.resolvers[place.resolver].detect_draft(place.draft, value);
            schema.resolvers = self.resolvers.0.len();
            let place = Place {
                value,
                draft,
                is_ignored: place.is_ignored || is_ignored_conditional_branch(schema.object, value),
                resolver: self
                    .resolvers
                    .descend(place.resolver, draft.create_resource_ref(value))?,
                output: place.output,
            };
            self.pending.push(Pending::Schema(schema));
            return Ok(Step::Enter(place));
        }
        if !schema.is_changed {
            let output = Output::Written(schema.place.value);
            return Ok(self.finish(schema, output));
        }
        schema.are_siblings_dereferenced = true;
        if let Some(target) = schema.target.take() {
            self.push_branch(&mut schema.keywords, target)?;
        }
        if let Some(reference) = schema.dynamic.take() {
            return self.inline(schema, *reference);
        }
        let output = self.build(Built::Object(mem::take(&mut schema.keywords)));
        Ok(self.finish(schema, output))
    }

    // Dereferences the target of a reference in `schema`
    fn inline(
        &mut self,
        schema: Box<Schema<'a>>,
        reference: Reference<'a>,
    ) -> Result<Step<'a>, referencing::Error> {
        let output = &self.resolvers[schema.place.output];
        let resolver = &self.resolvers[reference.resolver];
        let address = ptr::from_ref(reference.target);
        let base_uri = resolver.base_uri();
        let entered = self.targets.entry(address).or_insert_with(|| Entered {
            base_uri: Arc::clone(&base_uri),
            draft: reference.draft,
            depth: None,
        });
        self.has_ambiguous_target |=
            entered.base_uri != base_uri || entered.draft != reference.draft;
        if let Some(depth) = entered.depth {
            if depth < self.depth {
                self.outermost = self.outermost.min(depth);
            }
            let uri = reference.uri_in(output)?;
            self.remaining
                .entry(ReferencePlace {
                    schema: ptr::from_ref(schema.place.value),
                    keyword: reference.keyword,
                    target: address,
                })
                .or_insert_with(|| RemainingReference {
                    uri: reference.uri.clone(),
                    resolver: self.resolvers[schema.place.resolver].clone(),
                    target: WrittenSchema {
                        value: reference.target,
                        draft: reference.draft,
                        resolver: resolver.clone(),
                    },
                });
            return self.replace_reference(schema, &reference, Inlined::Circular(uri));
        }
        let reference_uri = output.base_uri();
        if !self.has_ambiguous_target {
            if let Some(shared) = self.shared.get(&(address, Arc::clone(&reference_uri))) {
                let Shared {
                    schema: target,
                    values,
                } = *shared;
                self.count(values)?;
                return self.inline_target(schema, &reference, target);
            }
        }
        let needs_identifier = reference.needs_identifier(resolver, output);
        self.depth += 1;
        entered.depth = Some(self.depth);
        let place = Place {
            value: reference.target,
            draft: reference.draft,
            is_ignored: false,
            resolver: reference.resolver,
            output: schema.place.output,
        };
        let resolvers = self.resolvers.0.len();
        self.pending.push(Pending::Target(Target {
            schema,
            reference,
            depth: self.depth,
            values: self.values,
            reference_uri: self.reference_uri.replace(reference_uri),
            outermost: mem::replace(&mut self.outermost, usize::MAX),
            resolvers,
            outer_resolvers: mem::replace(&mut self.outer_resolvers, resolvers),
        }));
        Ok(if needs_identifier {
            Step::EnterIdentified(place)
        } else {
            Step::Enter(place)
        })
    }

    fn leave_target(
        &mut self,
        target: Target<'a>,
        output: Output<'a>,
    ) -> Result<Step<'a>, referencing::Error> {
        let address = ptr::from_ref(target.reference.target);
        self.depth -= 1;
        self.outer_resolvers = target.outer_resolvers;
        self.targets
            .entry(address)
            .and_modify(|entered| entered.depth = None);
        let reference_uri = mem::replace(&mut self.reference_uri, target.reference_uri);
        let outermost = mem::replace(&mut self.outermost, target.outermost);
        if outermost < target.depth {
            self.outermost = self.outermost.min(outermost);
        }
        if let (true, Some(uri)) = (outermost > target.depth, reference_uri) {
            let shared = Shared {
                schema: output,
                values: self.values - target.values,
            };
            self.shared.insert((address, uri), shared);
        }
        self.inline_target(target.schema, &target.reference, output)
    }

    // Puts `target`, dereferenced, where `reference` is
    fn inline_target(
        &mut self,
        schema: Box<Schema<'a>>,
        reference: &Reference<'a>,
        mut target: Output<'a>,
    ) -> Result<Step<'a>, referencing::Error> {
        let Place { value, draft, .. } = schema.place;
        let resolver = &self.resolvers[schema.place.resolver];
        // The target keeps its draft where another one applies
        let mut is_other_draft = false;
        // In the same draft, only a custom meta-schema tells them apart
        if reference.draft != draft
            || resolver.has_nested_dialects()
            || value.get("$schema").is_some()
        {
            let target_resolver = &self.resolvers[reference.resolver];
            let uri = meta_schema_uri(reference.draft, target_resolver, reference.target)
                .map(ToString::to_string);
            is_other_draft = uri.as_deref() != meta_schema_uri(draft, resolver, value);
            if let (true, Some(uri), Some(mut keywords)) =
                (is_other_draft, uri, self.keywords(target))
            {
                if self.get(target, "$schema").is_none() {
                    self.count(1)?;
                    keywords.push(("$schema", self.build(Built::Text(uri))));
                    target = self.build(Built::Object(keywords));
                }
            }
        }
        if schema.ignores_siblings() {
            self.add_overriding(&schema, reference, target);
        }
        let inlined = Inlined::Target {
            schema: target,
            is_other_draft,
        };
        self.replace_reference(schema, reference, inlined)
    }

    fn replace_reference(
        &mut self,
        mut schema: Box<Schema<'a>>,
        reference: &Reference<'a>,
        inlined: Inlined<'a>,
    ) -> Result<Step<'a>, referencing::Error> {
        if schema.are_siblings_dereferenced {
            let branch = match inlined {
                Inlined::Circular(uri) => {
                    self.count(2)?;
                    let uri = self.build(Built::Text(uri));
                    self.build(Built::Object(vec![("$ref", uri)]))
                }
                Inlined::Target { schema, .. } => schema,
            };
            self.push_branch(&mut schema.keywords, branch)?;
            let output = self.build(Built::Object(mem::take(&mut schema.keywords)));
            return Ok(self.finish(schema, output));
        }
        let object = schema.object;
        match inlined {
            Inlined::Target { schema: target, .. } if object.len() == 1 => {
                return Ok(self.finish(schema, target));
            }
            Inlined::Circular(uri) => {
                self.count(2)?;
                let uri = self.build(Built::Text(uri));
                let ignores_siblings = schema.ignores_siblings();
                schema.keywords = object
                    .iter()
                    .filter_map(|(k, v)| {
                        if k == reference.keyword {
                            Some(("$ref", uri))
                        } else {
                            (ignores_siblings || schema.stays(k))
                                .then_some((k.as_str(), Output::Written(v)))
                        }
                    })
                    .collect();
                if ignores_siblings {
                    // What stays beside the reference never applies
                    schema.place.is_ignored = true;
                    if !schema.subschemas.is_empty() {
                        // `definitions` are dereferenced where the reference is not circular
                        self.outermost = 0;
                    }
                }
            }
            Inlined::Target {
                schema: target,
                is_other_draft,
            } => {
                let is_kept = |keyword: &str| schema.keeps_beside(reference, keyword);
                let keep_siblings = !schema.ignores_siblings() && object.len() > 1;
                let is_object = self.is_object(target);
                if !keep_siblings && !is_object {
                    return Ok(self.finish(schema, target));
                }
                let is_other_resource =
                    || is_other_draft || self.is_other_resource(target, schema.place.draft);
                let is_merged = is_object
                    && schema.dynamic.is_none()
                    && object.iter().filter(|(k, _)| is_kept(k)).all(|(k, v)| {
                        let is_free = || {
                            self.get(target, k)
                                .is_none_or(|keyword| self.is_equal(keyword, v))
                        };
                        if RESOURCE_SIBLINGS.contains(&k.as_str()) {
                            // Merged into a target with its own identifier or draft, these would be
                            // read as part of it
                            is_free() && !is_other_resource()
                        } else {
                            !keep_siblings
                                || (MERGEABLE_SIBLINGS.contains(&k.as_str()) && is_free())
                        }
                    });
                let adds_annotation = |keyword: &String| {
                    is_kept(keyword)
                        && is_annotation(keyword)
                        && self.get(target, keyword).is_none()
                };
                let annotated_uri = if is_merged && object.keys().any(adds_annotation) {
                    self.shared_uri(target, &schema.place)
                } else {
                    None
                };
                let is_merged = is_merged
                    && annotated_uri
                        .as_ref()
                        .is_none_or(|uri| !self.separate.contains(uri));
                let is_skipped = |keyword: &str| is_merged && self.get(target, keyword).is_some();
                let skips_definitions = !schema.subschemas.is_empty()
                    && object.keys().any(|k| is_kept(k) && is_skipped(k));
                let siblings: Vec<_> = written_keywords(object)
                    .filter(|(k, _)| is_kept(k) && !is_skipped(k))
                    .collect();
                if skips_definitions {
                    // They are dereferenced where the reference is circular
                    self.outermost = 0;
                }
                if !is_merged {
                    // Merging could lose a sibling, repeat it or change what it accepts, so the
                    // target goes under `allOf`
                    self.count(1)?;
                    schema.keywords = siblings;
                    schema.target = Some(target);
                } else if siblings.is_empty() {
                    return Ok(self.finish(schema, target));
                } else {
                    schema.keywords = self.keywords(target).unwrap_or_default();
                    schema.position = schema.keywords.len();
                    schema.keywords.extend(siblings);
                    self.annotated.extend(annotated_uri);
                }
            }
        }
        self.dereference_next(schema)
    }

    // `target` takes the place of `schema`
    fn add_overriding(
        &mut self,
        schema: &Schema<'a>,
        reference: &Reference<'a>,
        target: Output<'a>,
    ) {
        let base_uri = self.resolvers[schema.place.output].base_uri();
        if !self.is_original(&schema.place, &base_uri) {
            return;
        }
        let is_object = self.is_object(target);
        let overridden: Vec<_> = schema
            .object
            .iter()
            .filter(|(keyword, _)| {
                *keyword != "$ref" && !(is_object && schema.keeps_beside(reference, keyword))
            })
            .map(|(_, value)| value)
            .collect();
        if !overridden.is_empty() {
            self.overriding.push(OverridingSchema {
                schema: WrittenSchema {
                    value: schema.place.value,
                    draft: schema.place.draft,
                    resolver: self.resolvers[schema.place.resolver].clone(),
                },
                overridden,
            });
        }
    }

    /// The schemas that need the keywords their `$ref` overrides, as references that stay in the
    /// output lead below them. `None` if a kept schema refers by name to one that is not in the output.
    fn schemas_to_keep(
        &self,
        registry: &referencing::Registry<'_>,
        given_registry: Option<&referencing::Registry<'_>>,
    ) -> Result<Option<AHashSet<*const Value>>, referencing::Error> {
        let mut kept = AHashSet::new();
        if self.overriding.is_empty() && self.kept.is_empty() {
            return Ok(Some(kept));
        }
        let overridden = OverriddenValues::new(&self.overriding);
        let visited: AHashSet<_> = self.visited.iter().copied().collect();
        let mut remaining = AllRemaining {
            references: self.remaining.values().cloned().collect(),
            written: AHashSet::new(),
        };
        for schema in &self.kept_schemas {
            remaining.extend_from(schema);
        }
        let mut names = Vec::new();
        let mut documents = Vec::new();
        let mut lacks_name = false;
        loop {
            let Some(reference) = remaining.references.pop() else {
                // Building the output resolves its own references before those in documents
                lacks_name |= !names.drain(..).all(|name| {
                    visited.contains(&name)
                        || self.identified.contains(&name)
                        || remaining.written.contains(&name)
                });
                if documents.is_empty() {
                    break;
                }
                for document in documents.drain(..) {
                    remaining.extend_from(&document);
                }
                continue;
            };
            let target = &reference.target;
            let resource = reference.resource()?;
            // What the URI finds without its JSON Pointer
            let is_pointer = reference.fragment().starts_with('/');
            let named = if is_pointer {
                resource.value
            } else {
                target.value
            };
            // Inlining keeps identifiers and anchors. With kept schemas, copies with an anchor may be
            // missing
            let has_copy = self.identified.contains(&ptr::from_ref(named))
                || (self.kept.is_empty() && !ptr::eq(named, resource.value));
            for index in overridden.schemas_around(target.value) {
                let is_in_copy = has_copy
                    && overridden
                        .schemas_around(named)
                        .any(|around| around == index);
                if !is_in_copy {
                    // The next run would find its other references too, but a chain of schemas would
                    // take a run for each
                    let schema = &self.overriding[index].schema;
                    kept.insert(ptr::from_ref(schema.value));
                    remaining.extend_from(schema);
                }
            }
            // Documents have their own URI, and the given registry has all of its resources, so the
            // output can refer to one that is not in it
            let uri = resource.resolver.base_uri();
            let is_document = !visited.contains(&ptr::from_ref(resource.value))
                && (!registry.is_named_by_id(&uri)
                    || given_registry.is_some_and(|given| given.contains_resource(uri.as_str())));
            if !is_document {
                names.push(ptr::from_ref(named));
            }
            if visited.contains(&ptr::from_ref(target.value)) {
                // Its dereferenced form has its own remaining references
                continue;
            }
            if is_document {
                // All references in the document have to resolve
                documents.extend([resource, target.clone()]);
            } else if is_pointer {
                // A name does not put its target in the output
                remaining.extend_from(target);
            }
        }
        Ok((self.kept.is_empty() || !kept.is_empty() || !lacks_name).then_some(kept))
    }

    // Adds `branch` to `allOf`, last, so that references to the other branches still find them
    fn push_branch(
        &mut self,
        keywords: &mut Vec<(&'a str, Output<'a>)>,
        branch: Output<'a>,
    ) -> Result<(), referencing::Error> {
        let position = keywords.iter().position(|(name, _)| *name == "allOf");
        let branches = position.and_then(|position| match keywords[position].1 {
            Output::Written(value) => Some(value.as_array()?.iter().map(Output::Written).collect()),
            Output::Built(index) => match &self.built[index] {
                Built::Array(branches) => Some(branches.clone()),
                _ => None,
            },
        });
        if branches.is_none() {
            self.count(1)?;
        }
        let mut branches = branches.unwrap_or_default();
        branches.push(branch);
        let branches = self.build(Built::Array(branches));
        if let Some(position) = position {
            keywords[position].1 = branches;
        } else {
            keywords.push(("allOf", branches));
        }
        Ok(())
    }

    fn is_object(&self, output: Output<'a>) -> bool {
        match output {
            Output::Written(value) => value.is_object(),
            Output::Built(index) => matches!(self.built[index], Built::Object(_)),
        }
    }

    fn built_keywords(&self, index: usize) -> &[(&'a str, Output<'a>)] {
        match &self.built[index] {
            Built::Object(keywords) => keywords,
            Built::Array(_) | Built::Text(_) => &[],
        }
    }

    /// The keywords of an object.
    fn keywords(&self, output: Output<'a>) -> Option<Vec<(&'a str, Output<'a>)>> {
        match output {
            Output::Written(Value::Object(object)) => Some(written_keywords(object).collect()),
            Output::Written(_) => None,
            Output::Built(index) => Some(self.built_keywords(index).to_vec()),
        }
    }

    fn get(&self, output: Output<'a>, keyword: &str) -> Option<Output<'a>> {
        match output {
            Output::Written(value) => value.get(keyword).map(Output::Written),
            Output::Built(index) => self
                .built_keywords(index)
                .iter()
                .find(|(name, _)| *name == keyword)
                .map(|(_, output)| *output),
        }
    }

    fn is_equal(&self, output: Output<'a>, value: &Value) -> bool {
        let mut pairs = vec![(output, value)];
        while let Some((output, value)) = pairs.pop() {
            let is_equal = match output {
                Output::Written(written) => written == value,
                Output::Built(index) => match (&self.built[index], value) {
                    (Built::Object(keywords), Value::Object(object)) => {
                        keywords.len() == object.len()
                            && keywords.iter().all(|(keyword, output)| {
                                object
                                    .get(*keyword)
                                    .map(|value| pairs.push((*output, value)))
                                    .is_some()
                            })
                    }
                    (Built::Array(items), Value::Array(array)) => {
                        pairs.extend(items.iter().copied().zip(array));
                        items.len() == array.len()
                    }
                    (Built::Text(text), Value::String(string)) => text == string,
                    _ => false,
                },
            };
            if !is_equal {
                return false;
            }
        }
        true
    }

    /// Whether keywords beside `target` would be read by its identifier or draft instead of `draft`.
    fn is_other_resource(&self, target: Output<'a>, draft: Draft) -> bool {
        let value = self.resource_keywords(target);
        draft.detect(&value) != draft || draft.create_resource_ref(&value).id().is_some()
    }

    /// The URI by which references can lead to `target`, dereferenced, at `place`.
    fn shared_uri(&self, target: Output<'a>, place: &Place<'a>) -> Option<String> {
        self.get(target, "$id").or_else(|| self.get(target, "id"))?;
        let value = self.resource_keywords(target);
        let output = &self.resolvers[place.output];
        let schema = output
            .detect_draft(place.draft, &value)
            .create_resource_ref(&value);
        let resolver = output.descend_into(schema).ok()?;
        // Inside a resource with the same identifier, its URI leads to that one
        let is_inside_original = schema.id().is_some() && resolver.base_uri() == output.base_uri();
        if is_inside_original {
            return None;
        }
        identifier_uri(schema, &resolver)
    }

    /// The keywords of `target` that decide its base URI and draft.
    fn resource_keywords(&self, target: Output<'a>) -> Cow<'a, Value> {
        match target {
            Output::Written(value) => Cow::Borrowed(value),
            Output::Built(_) => Cow::Owned(
                ["$schema", "$id", "id", "$ref"]
                    .into_iter()
                    .filter_map(|keyword| {
                        let value = self.get(target, keyword)?;
                        // Only strings name a draft or a resource, and they are never too deep
                        Some((keyword.to_string(), self.write(value).unwrap_or_default()))
                    })
                    .collect(),
            ),
        }
    }

    fn write(&self, mut output: Output<'a>) -> Result<Value, referencing::Error> {
        let mut unfinished: Vec<Unfinished<'_, 'a>> = Vec::new();
        loop {
            let mut finished = match output {
                Output::Written(value) => Some(value.clone()),
                Output::Built(index) => match &self.built[index] {
                    Built::Object(keywords) => {
                        unfinished.push(Unfinished::Object {
                            object: Map::with_capacity(keywords.len()),
                            keyword: "",
                            rest: keywords.iter(),
                        });
                        None
                    }
                    Built::Array(items) => {
                        unfinished.push(Unfinished::Array {
                            array: Vec::with_capacity(items.len()),
                            rest: items.iter(),
                        });
                        None
                    }
                    Built::Text(text) => Some(Value::String(text.clone())),
                },
            };
            if unfinished.len() > MAX_OUTPUT_DEPTH {
                return Err(referencing::Error::DereferencedSchemaTooDeep {
                    limit: MAX_OUTPUT_DEPTH,
                });
            }
            output = loop {
                if let Some(value) = finished.take() {
                    match unfinished.last_mut() {
                        Some(container) => container.insert(value),
                        None => return Ok(value),
                    }
                }
                match unfinished.last_mut().and_then(Unfinished::next) {
                    Some(next) => break next,
                    None => finished = unfinished.pop().map(Unfinished::finish),
                }
            };
        }
    }
}

/// An object or array that is being written, and what is not in it yet.
enum Unfinished<'b, 'a> {
    Object {
        object: Map<String, Value>,
        /// The keyword of the next value.
        keyword: &'a str,
        rest: slice::Iter<'b, (&'a str, Output<'a>)>,
    },
    Array {
        array: Vec<Value>,
        rest: slice::Iter<'b, Output<'a>>,
    },
}

impl<'a> Unfinished<'_, 'a> {
    fn next(&mut self) -> Option<Output<'a>> {
        match self {
            Unfinished::Object { keyword, rest, .. } => {
                let (next, output) = rest.next()?;
                *keyword = next;
                Some(*output)
            }
            Unfinished::Array { rest, .. } => rest.next().copied(),
        }
    }

    fn insert(&mut self, value: Value) {
        match self {
            Unfinished::Object {
                object, keyword, ..
            } => {
                object.insert((*keyword).to_string(), value);
            }
            Unfinished::Array { array, .. } => array.push(value),
        }
    }

    fn finish(self) -> Value {
        match self {
            Unfinished::Object { object, .. } => Value::Object(object),
            Unfinished::Array { array, .. } => Value::Array(array),
        }
    }
}
