use std::{borrow::Cow, ptr, sync::Arc};

use ahash::AHashSet;
use jsonschema_value::Json;
#[cfg(feature = "resolve-async")]
use referencing::AsyncRetrieve;
use referencing::{Draft, Resolved, Resolver, ResourceRef, Retrieve, Uri};
use serde_json::{json, map::Entry, Map, Value};

use crate::{
    bundler::is_ignored_conditional_branch, canonical::emit::schema_uri, compiler,
    options::ValidationOptions,
};

fn dereference_from_registry(
    schema: &Value,
    draft: Draft,
    registry: &referencing::Registry<'_>,
    base_uri: &Uri<String>,
) -> Result<Value, referencing::Error> {
    let draft = compiler::settled_draft(draft, registry, base_uri)?;
    let output = registry.resolver(base_uri.clone());
    let resolver = output.in_subresource(draft.create_resource_ref(schema))?;
    let mut visited = Visited::default();
    walk(schema, draft, false, &resolver, &output, &mut visited)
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
        return dereference_from_registry(schema, draft, &registry, &base_uri);
    }
    let (registry, base_uri) = compiler::build_registry(config, draft, resource)?;
    dereference_from_registry(schema, draft, &registry, &base_uri)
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
        return dereference_from_registry(schema, draft, &registry, &base_uri);
    }
    let (registry, base_uri) = compiler::build_registry_async(config, draft, resource).await?;
    dereference_from_registry(schema, draft, &registry, &base_uri)
}

// Most real schemas stay far below; an output of this size can take over a gigabyte
const MAX_OUTPUT_VALUES: usize = 5_000_000;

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

/// A reference and the schema it leads to.
struct Reference<'r, 'a> {
    keyword: &'static str,
    /// The base URI that `uri` resolves against
    base_uri: Arc<Uri<String>>,
    uri: Cow<'a, str>,
    target: &'r Value,
    resolver: Resolver<'r>,
    draft: Draft,
}

impl<'r, 'a> Reference<'r, 'a> {
    /// The `$dynamicRef` or `$recursiveRef` of `obj`, if it leads elsewhere when it stays as written
    /// where `output` is.
    fn moved(
        obj: &'a Map<String, Value>,
        draft: Draft,
        resolver: &Resolver<'r>,
        output: &Resolver<'r>,
    ) -> Option<Self> {
        let keyword = dynamic_keywords(draft)?.reference;
        let uri = obj.get(keyword)?.as_str()?;
        let lookup = |resolver: &Resolver<'r>| {
            if keyword == "$recursiveRef" {
                resolver.lookup_recursive_ref()
            } else {
                resolver.lookup_dynamic_ref(uri)
            }
        };
        // Building the schema reports one that does not resolve
        let (target, inner_resolver, inner_draft) = lookup(resolver).ok()?.into_inner();
        let is_target = |found: Resolved<'_>| ptr::eq(found.contents(), target);
        if lookup(output).is_ok_and(is_target) {
            return None;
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
        Some(Reference {
            keyword,
            base_uri,
            uri,
            target,
            resolver: inner_resolver,
            draft: inner_draft,
        })
    }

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
    fn needs_identifier(&self, output: &Resolver<'_>) -> bool {
        if self.draft.create_resource_ref(self.target).id().is_some() {
            return self.resolver.has_shared_id();
        }
        // A JSON Pointer leads into a document
        !self.uri.contains("#/")
            && output.base_uri() != self.resolver.base_uri()
            && has_dynamic_keyword(self.target, self.draft, &self.resolver)
            && self
                .resolver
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

// The resolver inside `resource`; most subschemas have no identifier and share the one around them
fn descend<'a, 'r>(
    resolver: &'a Resolver<'r>,
    resource: ResourceRef<'_>,
) -> Result<Cow<'a, Resolver<'r>>, referencing::Error> {
    if resource.id().is_none() {
        return Ok(Cow::Borrowed(resolver));
    }
    resolver.descend_into(resource).map(Cow::Owned)
}

// `resolver` has the base URI inside `value`, `output` the base URI where its dereferenced form is
// placed; they differ inside an inlined target. References stay as written if `is_ignored`: `value`
// never applies, and the registry may not hold their targets.
fn walk<'r>(
    value: &Value,
    draft: Draft,
    is_ignored: bool,
    resolver: &Resolver<'r>,
    output: &Resolver<'r>,
    visited: &mut Visited,
) -> Result<Value, referencing::Error> {
    // An `$id` kept in the dereferenced form sets the base URI there. No relative one resolves
    // against a base URI such as a URN, so it becomes absolute.
    match descend(output, draft.create_resource_ref(value)) {
        Ok(output) => walk_in(value, draft, is_ignored, resolver, &output, visited),
        Err(_) => walk_identified(value, draft, is_ignored, resolver, output, visited),
    }
}

// Dereferences `value` as a resource with the base URI of `resolver` as its identifier
fn walk_identified<'r>(
    value: &Value,
    draft: Draft,
    is_ignored: bool,
    resolver: &Resolver<'r>,
    output: &Resolver<'r>,
    visited: &mut Visited,
) -> Result<Value, referencing::Error> {
    let id = resolver.base_uri();
    let output = output
        .lookup(id.as_str())
        .map_or_else(|_| resolver.clone(), |entered| entered.into_inner().1);
    let mut walked = walk_in(value, draft, is_ignored, resolver, &output, visited)?;
    if let Value::Object(walked) = &mut walked {
        let keyword = if draft == Draft::Draft4 { "id" } else { "$id" };
        let replaced = walked.insert(keyword.to_string(), Value::String(id.to_string()));
        if replaced.is_none() {
            visited.count(1)?;
        }
    }
    Ok(walked)
}

/// The targets that are being inlined around a schema, and the size of the output.
#[derive(Default)]
struct Visited {
    targets: AHashSet<*const Value>,
    /// The base URI where the reference to the innermost one is.
    reference_uri: Option<Arc<Uri<String>>>,
    /// The JSON values written to the output.
    values: usize,
}

impl Visited {
    fn count(&mut self, values: usize) -> Result<(), referencing::Error> {
        self.values += values;
        if self.values > MAX_OUTPUT_VALUES {
            return Err(referencing::Error::DereferencedSchemaTooLarge {
                limit: MAX_OUTPUT_VALUES,
            });
        }
        Ok(())
    }
}

/// What stands where a reference was.
enum Inlined {
    /// The target is being inlined around the reference, so its URI stays.
    Circular(String),
    Target {
        schema: Value,
        is_other_draft: bool,
    },
}

// Dereferences the target of a reference in `value`
fn inline<'r>(
    reference: &Reference<'r, '_>,
    value: &Value,
    draft: Draft,
    resolver: &Resolver<'r>,
    output: &Resolver<'r>,
    visited: &mut Visited,
) -> Result<Inlined, referencing::Error> {
    let (contents, inner_draft) = (reference.target, reference.draft);
    let inner_resolver = &reference.resolver;
    // Every reference to a schema finds it at the same address in the registry
    let target = ptr::from_ref(contents);
    if !visited.targets.insert(target) {
        return Ok(Inlined::Circular(reference.uri_in(output)?));
    }
    let outer_uri = visited.reference_uri.replace(output.base_uri());
    let mut inlined = if reference.needs_identifier(output) {
        walk_identified(
            contents,
            inner_draft,
            false,
            inner_resolver,
            output,
            visited,
        )?
    } else {
        walk(
            contents,
            inner_draft,
            false,
            inner_resolver,
            output,
            visited,
        )?
    };
    visited.reference_uri = outer_uri;
    visited.targets.remove(&target);
    // The target keeps its draft where another one applies
    let mut is_other_draft = false;
    // In the same draft, only a custom meta-schema tells them apart
    if inner_draft != draft || resolver.has_nested_dialects() || value.get("$schema").is_some() {
        let uri = meta_schema_uri(inner_draft, inner_resolver, contents);
        is_other_draft = uri != meta_schema_uri(draft, resolver, value);
        if let (true, Some(uri), Value::Object(inlined)) = (is_other_draft, uri, &mut inlined) {
            if let Entry::Vacant(entry) = inlined.entry("$schema") {
                visited.count(1)?;
                entry.insert(Value::String(uri.to_string()));
            }
        }
    }
    Ok(Inlined::Target {
        schema: inlined,
        is_other_draft,
    })
}

// Dereferences `value`, whose own identifier `resolver` and `output` already follow
fn walk_in<'r>(
    value: &Value,
    draft: Draft,
    is_ignored: bool,
    resolver: &Resolver<'r>,
    output: &Resolver<'r>,
    visited: &mut Visited,
) -> Result<Value, referencing::Error> {
    let Value::Object(obj) = value else {
        // Not a schema object, so it is copied as it is
        let subschemas = AHashSet::default();
        return walk_keyword(
            value,
            &subschemas,
            draft,
            is_ignored,
            resolver,
            output,
            visited,
        );
    };
    // Only subresources are schemas; every other keyword value is data, even if it holds `$ref`
    let subschemas: AHashSet<*const Value> =
        draft.subresources_of(value).map(ptr::from_ref).collect();
    let walk_sibling = |sibling: &Value, visited: &mut Visited| {
        let is_ignored = is_ignored || is_ignored_conditional_branch(obj, sibling);
        walk_keyword(
            sibling,
            &subschemas,
            draft,
            is_ignored,
            resolver,
            output,
            visited,
        )
    };

    let mut dynamic = if is_ignored {
        None
    } else {
        Reference::moved(obj, draft, resolver, output)
    };
    let moved_keyword = dynamic.as_ref().map(|reference| reference.keyword);
    // The original keeps its anchor. References and dynamic scopes that use it could lead to a copy
    // that has it too. Before 2019-09 the original in the same resource may be below a keyword that
    // `$ref` overrides, so the output may hold only copies of it.
    let drops_anchor = visited.reference_uri.as_ref() == Some(&output.base_uri())
        && (draft >= Draft::Draft201909 || output.base_uri() != resolver.base_uri());
    let stays = |keyword: &str| {
        Some(keyword) != moved_keyword && !(drops_anchor && is_anchor(keyword, obj, draft))
    };

    let static_reference = obj.get("$ref").filter(|_| !is_ignored);
    let reference = if let Some(Value::String(uri)) = static_reference {
        let (target, inner_resolver, inner_draft) = resolver.lookup(uri)?.into_inner();
        Some(Reference {
            keyword: "$ref",
            base_uri: resolver.base_uri(),
            uri: Cow::Borrowed(uri),
            target,
            resolver: inner_resolver,
            draft: inner_draft,
        })
    } else {
        dynamic.take()
    };
    let Some(reference) = reference else {
        visited.count(1)?;
        let mut walked = Map::with_capacity(obj.len());
        for (k, v) in obj.iter().filter(|(k, _)| stays(k)) {
            walked.insert(k.clone(), walk_sibling(v, visited)?);
        }
        return Ok(Value::Object(walked));
    };

    // Since 2019-09 `$ref` applies next to its siblings; earlier drafts ignore them
    let ignores_siblings = draft < Draft::Draft201909;
    let mut dereferenced = match inline(&reference, value, draft, resolver, output, visited)? {
        Inlined::Circular(uri) => {
            visited.count(2)?;
            let mut back_edge = Map::with_capacity(obj.len());
            for (k, v) in obj {
                if k == reference.keyword {
                    back_edge.insert("$ref".to_string(), Value::String(uri.clone()));
                } else if ignores_siblings {
                    let sibling =
                        walk_keyword(v, &subschemas, draft, true, resolver, output, visited)?;
                    back_edge.insert(k.clone(), sibling);
                } else if stays(k) {
                    back_edge.insert(k.clone(), walk_sibling(v, visited)?);
                }
            }
            back_edge
        }
        Inlined::Target {
            schema: inlined,
            is_other_draft,
        } => {
            let is_other_resource = obj.len() > 1
                && (is_other_draft
                    || draft.detect(&inlined) != draft
                    || draft.create_resource_ref(&inlined).id().is_some());

            let keep_siblings = !ignores_siblings && obj.len() > 1;
            // Earlier drafts keep only siblings that neither validate nor set the base URI
            let is_kept = |keyword: &str| {
                keyword != reference.keyword
                    && stays(keyword)
                    && (!ignores_siblings
                        || (MERGEABLE_SIBLINGS.contains(&keyword) && keyword != "$id"))
            };
            match inlined {
                Value::Object(mut merged)
                    if dynamic.is_none()
                        && obj.iter().filter(|(k, _)| is_kept(k)).all(|(k, v)| {
                            let is_free = || merged.get(k.as_str()).is_none_or(|t| t == v);
                            if RESOURCE_SIBLINGS.contains(&k.as_str()) {
                                // Merged into a target with its own identifier or draft, these
                                // would be read as part of it
                                !is_other_resource && is_free()
                            } else {
                                !keep_siblings
                                    || (MERGEABLE_SIBLINGS.contains(&k.as_str()) && is_free())
                            }
                        }) =>
                {
                    for (k, v) in obj {
                        if is_kept(k) && !merged.contains_key(k.as_str()) {
                            // walk sibling values so nested $refs within siblings are also resolved
                            merged.insert(k.clone(), walk_sibling(v, visited)?);
                        }
                    }
                    merged
                }
                target if !keep_siblings && !target.is_object() => return Ok(target),
                // Merging could lose a sibling or change what it accepts, so the target goes under `allOf`
                target => {
                    visited.count(1)?;
                    let mut siblings = Map::new();
                    for (k, v) in obj.iter().filter(|(k, _)| is_kept(k)) {
                        siblings.insert(k.clone(), walk_sibling(v, visited)?);
                    }
                    push_branch(&mut siblings, target, visited)?;
                    siblings
                }
            }
        }
    };
    if let Some(reference) = dynamic {
        let branch = match inline(&reference, value, draft, resolver, output, visited)? {
            Inlined::Circular(uri) => {
                visited.count(2)?;
                json!({"$ref": uri})
            }
            Inlined::Target { schema, .. } => schema,
        };
        push_branch(&mut dereferenced, branch, visited)?;
    }
    Ok(Value::Object(dereferenced))
}

// Adds `branch` to `allOf`, last, so that references to the other branches still find them
fn push_branch(
    schema: &mut Map<String, Value>,
    branch: Value,
    visited: &mut Visited,
) -> Result<(), referencing::Error> {
    if let Some(Value::Array(branches)) = schema.get_mut("allOf") {
        branches.push(branch);
    } else {
        visited.count(1)?;
        schema.insert("allOf".to_string(), Value::Array(vec![branch]));
    }
    Ok(())
}

/// Rebuild a keyword value, walking only the subschemas found in it.
fn walk_keyword<'r>(
    value: &Value,
    subschemas: &AHashSet<*const Value>,
    draft: Draft,
    is_ignored: bool,
    resolver: &Resolver<'r>,
    output: &Resolver<'r>,
    visited: &mut Visited,
) -> Result<Value, referencing::Error> {
    if subschemas.contains(&ptr::from_ref(value)) {
        // A `$schema` below the root switches the draft
        let draft = resolver.detect_draft(draft, value);
        let resolver = descend(resolver, draft.create_resource_ref(value))?;
        return walk(value, draft, is_ignored, &resolver, output, visited);
    }
    visited.count(1)?;
    match value {
        Value::Object(obj) => {
            let mut result = Map::with_capacity(obj.len());
            for (k, v) in obj {
                result.insert(
                    k.clone(),
                    walk_keyword(v, subschemas, draft, is_ignored, resolver, output, visited)?,
                );
            }
            Ok(Value::Object(result))
        }
        Value::Array(arr) => arr
            .iter()
            .map(|v| walk_keyword(v, subschemas, draft, is_ignored, resolver, output, visited))
            .collect(),
        _ => Ok(value.clone()),
    }
}
