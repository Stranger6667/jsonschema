use std::{ptr, sync::Arc};

use ahash::AHashSet;
use jsonschema_value::Json;
#[cfg(feature = "resolve-async")]
use referencing::AsyncRetrieve;
use referencing::{Draft, Resolver, Retrieve};
use serde_json::{Map, Value};

use crate::{
    bundler::is_ignored_conditional_branch, canonical::emit::schema_uri, compiler,
    options::ValidationOptions,
};

fn dereference_from_registry(
    schema: &Value,
    draft: Draft,
    registry: &referencing::Registry<'_>,
    base_uri: &referencing::Uri<String>,
) -> Result<Value, referencing::Error> {
    let draft = compiler::settled_draft(draft, registry, base_uri)?;
    let output = registry.resolver(base_uri.clone());
    let resolver = output.in_subresource(draft.create_resource_ref(schema))?;
    let mut visited = AHashSet::new();
    walk(schema, draft, &resolver, &output, &mut visited)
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

// `resolver` has the base URI inside `value`, `output` the base URI where its dereferenced form is
// placed; they differ inside an inlined target
fn walk(
    value: &Value,
    draft: Draft,
    resolver: &Resolver<'_>,
    output: &Resolver<'_>,
    visited: &mut AHashSet<*const Value>,
) -> Result<Value, referencing::Error> {
    // An `$id` kept in the dereferenced form sets the base URI there. No relative one resolves
    // against a base URI such as a URN, so it becomes absolute.
    let (output, is_absolute) = match output.in_subresource(draft.create_resource_ref(value)) {
        Ok(output) => (output, false),
        Err(_) => (resolver.clone(), true),
    };
    let mut walked = walk_in(value, draft, resolver, &output, visited)?;
    if let (true, Value::Object(walked)) = (is_absolute, &mut walked) {
        let keyword = if draft == Draft::Draft4 { "id" } else { "$id" };
        let id = resolver.base_uri().to_string();
        walked.insert(keyword.to_string(), Value::String(id));
    }
    Ok(walked)
}

// Dereferences `value`, whose own identifier `resolver` and `output` already follow
fn walk_in(
    value: &Value,
    draft: Draft,
    resolver: &Resolver<'_>,
    output: &Resolver<'_>,
    visited: &mut AHashSet<*const Value>,
) -> Result<Value, referencing::Error> {
    match value {
        Value::Object(obj) => {
            // Only subresources are schemas; every other keyword value is data, even if it holds `$ref`
            // Ignored branches stay as written; a reference that selects one inlines it
            let subschemas: AHashSet<*const Value> = draft
                .subresources_of(value)
                .filter(|subschema| !is_ignored_conditional_branch(obj, subschema))
                .map(ptr::from_ref)
                .collect();

            if let Some(Value::String(ref_str)) = obj.get("$ref") {
                let resolved = resolver.lookup(ref_str)?;
                let (contents, inner_resolver, inner_draft) = resolved.into_inner();

                // Every reference to a schema finds it at the same address in the registry
                let target = ptr::from_ref(contents);
                // Since 2019-09 `$ref` applies next to its siblings; earlier drafts ignore them
                let ignores_siblings = draft < Draft::Draft201909;
                if !visited.insert(target) {
                    // Circular back-edge: leave $ref in place, absolute if it lands under another base
                    let mut back_edge = obj.clone();
                    if output.base_uri() != resolver.base_uri() {
                        let uri = resolver.resolve_uri(&resolver.base_uri().borrow(), ref_str)?;
                        back_edge.insert("$ref".to_string(), Value::String(uri.to_string()));
                    }
                    if !ignores_siblings {
                        for (k, v) in obj.iter().filter(|(k, _)| *k != "$ref") {
                            let walked =
                                walk_keyword(v, &subschemas, draft, resolver, output, visited)?;
                            back_edge.insert(k.clone(), walked);
                        }
                    }
                    return Ok(Value::Object(back_edge));
                }

                let mut inlined = walk(contents, inner_draft, &inner_resolver, output, visited)?;
                visited.remove(&target);
                // The target keeps its draft where another one applies
                let mut is_other_draft = false;
                // In the same draft, only a custom meta-schema tells them apart
                if inner_draft != draft
                    || resolver.has_nested_dialects()
                    || obj.contains_key("$schema")
                {
                    let uri = meta_schema_uri(inner_draft, &inner_resolver, contents);
                    is_other_draft = uri != meta_schema_uri(draft, resolver, value);
                    if let (true, Some(uri), Value::Object(inlined)) =
                        (is_other_draft, uri, &mut inlined)
                    {
                        inlined
                            .entry("$schema")
                            .or_insert_with(|| Value::String(uri.to_string()));
                    }
                }

                let is_other_resource = obj.len() > 1
                    && (is_other_draft
                        || draft.detect(&inlined) != draft
                        || draft.create_resource_ref(&inlined).id().is_some());

                let keep_siblings = !ignores_siblings && obj.len() > 1;
                // Earlier drafts keep only siblings that neither validate nor set the base URI
                let is_kept = |keyword: &str| {
                    keyword != "$ref"
                        && (!ignores_siblings
                            || (MERGEABLE_SIBLINGS.contains(&keyword) && keyword != "$id"))
                };
                match inlined {
                    Value::Object(mut merged)
                        if obj.iter().filter(|(k, _)| is_kept(k)).all(|(k, v)| {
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
                                let walked =
                                    walk_keyword(v, &subschemas, draft, resolver, output, visited)?;
                                merged.insert(k.clone(), walked);
                            }
                        }
                        Ok(Value::Object(merged))
                    }
                    target if !keep_siblings && !target.is_object() => Ok(target),
                    // Merging could lose a sibling or change what it accepts, so the target goes under `allOf`
                    target => {
                        let mut siblings = Map::with_capacity(obj.len());
                        for (k, v) in obj {
                            if is_kept(k) {
                                let walked =
                                    walk_keyword(v, &subschemas, draft, resolver, output, visited)?;
                                siblings.insert(k.clone(), walked);
                            }
                        }
                        if let Some(Value::Array(all_of)) = siblings.get_mut("allOf") {
                            // Last, so that references to the other branches still find them
                            all_of.push(target);
                        } else {
                            siblings.insert("allOf".to_string(), Value::Array(vec![target]));
                        }
                        Ok(Value::Object(siblings))
                    }
                }
            } else {
                walk_keyword(value, &subschemas, draft, resolver, output, visited)
            }
        }
        _ => Ok(value.clone()),
    }
}

/// Rebuild a keyword value, dereferencing only the subschemas found in it.
fn walk_keyword(
    value: &Value,
    subschemas: &AHashSet<*const Value>,
    draft: Draft,
    resolver: &Resolver<'_>,
    output: &Resolver<'_>,
    visited: &mut AHashSet<*const Value>,
) -> Result<Value, referencing::Error> {
    if subschemas.contains(&ptr::from_ref(value)) {
        // A `$schema` below the root switches the draft
        let draft = resolver.detect_draft(draft, value);
        let resolver = resolver.in_subresource(draft.create_resource_ref(value))?;
        return walk(value, draft, &resolver, output, visited);
    }
    match value {
        Value::Object(obj) => {
            let mut result = Map::with_capacity(obj.len());
            for (k, v) in obj {
                result.insert(
                    k.clone(),
                    walk_keyword(v, subschemas, draft, resolver, output, visited)?,
                );
            }
            Ok(Value::Object(result))
        }
        Value::Array(arr) => arr
            .iter()
            .map(|v| walk_keyword(v, subschemas, draft, resolver, output, visited))
            .collect(),
        _ => Ok(value.clone()),
    }
}
