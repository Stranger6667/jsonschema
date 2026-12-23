use std::{mem, ptr, sync::Arc};

use crate::{compiler, options::ValidationOptions};
use ahash::{AHashMap, AHashSet};
use jsonschema_value::Json;
#[cfg(feature = "resolve-async")]
use referencing::AsyncRetrieve;
use referencing::{Draft, Resolver, Retrieve};
use serde_json::{json, Map, Value};

fn bundle_from_registry(
    schema: &Value,
    draft: Draft,
    registry: &referencing::Registry<'_>,
    base_uri: &referencing::Uri<String>,
) -> Result<Value, referencing::Error> {
    let resolver = registry.resolver(base_uri.clone());
    let mut defs: Map<String, Value> = Map::new();
    let mut visited: AHashSet<String> = AHashSet::new();
    mark_document_resources(schema, draft, &resolver, &mut visited)?;
    // Seed visited with the root URI so back-references to root are not re-embedded
    visited.insert(base_uri.to_string());
    let mut root = schema.clone();
    let mut references = References::new();
    walk(
        &root,
        draft,
        draft,
        &resolver,
        &mut defs,
        &mut visited,
        &mut references,
        true,
    )?;
    point_at_embedded_resources(&mut root, &references);
    merge_defs(root, defs, draft, &resolver)
}

pub(crate) fn bundle_with_options<F: Json>(
    config: &ValidationOptions<'_, Arc<dyn Retrieve>, F>,
    schema: &Value,
) -> Result<Value, referencing::Error> {
    let draft = config.draft_for(schema)?;
    let resource = draft.create_resource_ref(schema);
    if let Some(registry) = config.registry {
        let base_uri = compiler::resolve_base_uri(config.base_uri.as_ref(), resource.id())?;
        let registry = registry
            .add(base_uri.as_str(), resource)?
            .retriever(config.retriever.clone())
            .draft(draft)
            .skip_ignored_conditionals()
            .prepare()?;
        let base_uri = compiler::normalize_base_uri(&registry, &base_uri);
        return bundle_from_registry(schema, draft, &registry, &base_uri);
    }
    let (registry, base_uri) = compiler::build_registry(config, draft, resource, resource.id())?;
    bundle_from_registry(schema, draft, &registry, &base_uri)
}

#[cfg(feature = "resolve-async")]
pub(crate) async fn bundle_with_options_async<F: Json>(
    config: &ValidationOptions<'_, Arc<dyn AsyncRetrieve>, F>,
    schema: &Value,
) -> Result<Value, referencing::Error> {
    let draft = config.draft_for(schema).await?;
    let resource = draft.create_resource_ref(schema);
    if let Some(registry) = config.registry {
        let base_uri = compiler::resolve_base_uri(config.base_uri.as_ref(), resource.id())?;
        let registry = registry
            .add(base_uri.as_str(), resource)?
            .async_retriever(config.retriever.clone())
            .draft(draft)
            .skip_ignored_conditionals()
            .async_prepare()
            .await?;
        let base_uri = compiler::normalize_base_uri(&registry, &base_uri);
        return bundle_from_registry(schema, draft, &registry, &base_uri);
    }
    let (registry, base_uri) =
        compiler::build_registry_async(config, draft, resource, resource.id()).await?;
    bundle_from_registry(schema, draft, &registry, &base_uri)
}

/// `then` and `else` without a sibling `if` never apply.
pub(crate) fn is_ignored_conditional_branch(
    schema: &Map<String, Value>,
    subschema: &Value,
) -> bool {
    !schema.contains_key("if")
        && ["then", "else"].iter().any(|keyword| {
            schema
                .get(*keyword)
                .is_some_and(|branch| ptr::eq(branch, subschema))
        })
}

fn definitions_keyword(draft: Draft) -> &'static str {
    if matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) {
        "definitions"
    } else {
        "$defs"
    }
}

fn merge_entries(
    target: &mut Map<String, Value>,
    defs: Map<String, Value>,
    root_draft: Draft,
    resolver: &Resolver<'_>,
) -> Result<(), referencing::Error> {
    let mut unnamed = Vec::new();
    for (uri, resource) in defs {
        if target.contains_key(&uri) {
            unnamed.push((uri, resource));
        } else {
            target.insert(uri, resource);
        }
    }
    // Every resource with a free URI is in `target` by now, so none of them loses its name here
    for (uri, resource) in unnamed {
        let mut name = uri.clone();
        let mut suffix = 2;
        let is_embedded = loop {
            match target.get(&name) {
                None => break false,
                Some(definition)
                    if is_resource(definition, &uri, &resource, root_draft, resolver)? =>
                {
                    break true
                }
                Some(_) => {
                    name = format!("{uri}_{suffix}");
                    suffix += 1;
                }
            }
        };
        if !is_embedded {
            target.insert(name, resource);
        }
    }
    Ok(())
}

/// Whether `definition` of the root is the resource at `uri`, embedded as `resource`.
fn is_resource(
    definition: &Value,
    uri: &str,
    resource: &Value,
    root_draft: Draft,
    resolver: &Resolver<'_>,
) -> Result<bool, referencing::Error> {
    // Drafts 4-7 ignore an identifier beside `$ref`, so only the contents tell that a bundle
    // already holds such a resource
    if definition == resource {
        return Ok(true);
    }
    let draft = root_draft.detect(definition);
    let resolver = resolver.in_subresource(draft.create_resource_ref(definition))?;
    Ok(resolver.base_uri().as_str() == uri)
}

fn merge_defs(
    mut root: Value,
    defs: Map<String, Value>,
    root_draft: Draft,
    resolver: &Resolver<'_>,
) -> Result<Value, referencing::Error> {
    if !defs.is_empty() {
        let resolver = resolver.in_subresource(root_draft.create_resource_ref(&root))?;
        if let Some(obj) = root.as_object_mut() {
            let container_keyword = definitions_keyword(root_draft);
            if let Some(Value::Object(existing)) = obj.get_mut(container_keyword) {
                merge_entries(existing, defs, root_draft, &resolver)?;
                return Ok(root);
            }

            // Draft 2019-09 and later treat `definitions` and `$defs` as schema containers, so an
            // existing one of either takes the entries; in Drafts 4-7 `$defs` holds no subschemas.
            if matches!(
                root_draft,
                Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
            ) {
                let alternate = if container_keyword == "$defs" {
                    "definitions"
                } else {
                    "$defs"
                };
                if let Some(Value::Object(existing)) = obj.get_mut(alternate) {
                    merge_entries(existing, defs, root_draft, &resolver)?;
                    return Ok(root);
                }
            }

            obj.insert(container_keyword.to_string(), Value::Object(defs));
        }
    }
    Ok(root)
}

fn ensure_embedded_ids(
    obj: &mut Map<String, Value>,
    uri: &str,
    root_draft: Draft,
    embedded_draft: Draft,
) {
    let root_keyword = root_draft.id_keyword();
    let embedded_keyword = embedded_draft.id_keyword();
    let uri_value = Value::String(uri.to_owned());

    match obj.get_mut(embedded_keyword) {
        Some(Value::String(id)) => {
            let id = mem::replace(id, uri.to_owned());
            if id.len() > 1 && id.starts_with('#') {
                keep_anchor(obj, uri, &id, embedded_draft);
            }
        }
        Some(_) => {}
        None => {
            obj.insert(embedded_keyword.to_string(), uri_value.clone());
        }
    }
    if root_keyword != embedded_keyword {
        obj.entry(root_keyword.to_string()).or_insert(uri_value);
    }
}

/// Keep `anchor`, the identifier of `obj` before `uri` took its place, pointing at `obj`. Drafts 4-7
/// write an anchor in the identifier keyword, which holds one value.
fn keep_anchor(obj: &mut Map<String, Value>, uri: &str, anchor: &str, draft: Draft) {
    if !matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) {
        return;
    }
    let definitions = obj
        .entry(definitions_keyword(draft))
        .or_insert_with(|| Value::Object(Map::new()));
    if let Value::Object(definitions) = definitions {
        definitions
            .entry(format!("{uri}{anchor}"))
            .or_insert_with(|| json!({draft.id_keyword(): anchor, "allOf": [{"$ref": "#"}]}));
    }
}

/// The `$ref` values of one document that name a resource by a URI other than the one it is
/// embedded under, each with the reference to that URI.
type References = AHashMap<*const Value, String>;

fn point_at_embedded_resources(value: &mut Value, references: &References) {
    if references.is_empty() {
        return;
    }
    if let Some(reference) = references.get(&ptr::from_ref(value)) {
        *value = Value::String(reference.clone());
        return;
    }
    match value {
        Value::Object(object) => {
            for value in object.values_mut() {
                point_at_embedded_resources(value, references);
            }
        }
        Value::Array(items) => {
            for value in items {
                point_at_embedded_resources(value, references);
            }
        }
        _ => {}
    }
}

// Resources the document already holds are referenced in place, never embedded again
fn mark_document_resources(
    schema: &Value,
    draft: Draft,
    resolver: &Resolver<'_>,
    visited: &mut AHashSet<String>,
) -> Result<(), referencing::Error> {
    if schema.is_object() {
        let resource = draft.create_resource_ref(schema);
        let resolver = resolver.in_subresource(resource)?;
        if resource.id().is_some() {
            visited.insert(resolver.base_uri().as_str().to_owned());
        }
        for subresource in draft.subresources_of(schema) {
            mark_document_resources(subresource, draft, &resolver, visited)?;
        }
    }
    Ok(())
}

fn walk(
    schema: &Value,
    root_draft: Draft,
    draft: Draft,
    resolver: &Resolver<'_>,
    defs: &mut Map<String, Value>,
    visited: &mut AHashSet<String>,
    references: &mut References,
    required: bool,
) -> Result<(), referencing::Error> {
    if let Value::Object(obj) = schema {
        let resolver = resolver.in_subresource(draft.create_resource_ref(schema))?;

        let dynamic_reference = obj
            .get("$dynamicRef")
            .filter(|_| draft.is_known_keyword("$dynamicRef"));
        for reference in obj.get("$ref").into_iter().chain(dynamic_reference) {
            let Value::String(ref_str) = reference else {
                continue;
            };
            // Fragment-only refs (e.g. "#/$defs/Foo") are local — skip
            let resolved = if ref_str.starts_with('#') {
                None
            } else {
                match resolver
                    .lookup_target(ref_str)
                    .and_then(|target| resolver.lookup(target.document().as_str()))
                {
                    Ok(resolved) => Some(resolved),
                    // The registry holds the references of an ignored branch only when another
                    // reference selects it
                    Err(_) if !required => None,
                    Err(error) => return Err(error),
                }
            };
            if let Some(resolved) = resolved {
                // Embed the whole resource so the fragment still resolves inside it
                let (contents, inner_resolver, inner_draft) = resolved.into_inner();
                let base_uri = inner_resolver.base_uri();
                // The bundle holds the resource under its base URI only
                let named = resolver.resolve_uri(&resolver.base_uri().borrow(), ref_str)?;
                if named.as_str().split('#').next() != Some(base_uri.as_str()) {
                    let fragment = ref_str.find('#').map_or("", |start| &ref_str[start..]);
                    references.insert(
                        ptr::from_ref(reference),
                        format!("{}{fragment}", base_uri.as_str()),
                    );
                }

                if inner_resolver.is_openapi_document(contents) {
                    return Err(referencing::Error::OpenApiDocumentInBundle {
                        uri: base_uri.as_str().to_owned(),
                    });
                }
                if !visited.contains(base_uri.as_str()) {
                    let uri = base_uri.as_str().to_owned();
                    visited.insert(uri.clone());

                    // A boolean schema cannot hold `$id`, so embed the object schema it equals
                    let mut embedded = match contents {
                        Value::Bool(true) => Value::Object(Map::new()),
                        Value::Bool(false) => json!({"not": {}}),
                        other => other.clone(),
                    };
                    // Ensure the embedded resource is discoverable both by its own draft and
                    // by the root draft that will index subresources in the final bundle.
                    if let Some(obj) = embedded.as_object_mut() {
                        ensure_embedded_ids(obj, &uri, root_draft, inner_draft);
                    }

                    // Walk before inserting: `walk` reads `embedded` while adding its dependencies
                    // to `defs`
                    let mut embedded_references = References::new();
                    walk(
                        &embedded,
                        root_draft,
                        inner_draft,
                        &inner_resolver,
                        defs,
                        visited,
                        &mut embedded_references,
                        required,
                    )?;
                    point_at_embedded_resources(&mut embedded, &embedded_references);

                    defs.insert(uri, embedded);
                }
            }
        }

        // Recurse only into draft-defined subresource locations. This avoids
        // treating annotation payloads as schemas.
        for subresource in draft.subresources_of(schema) {
            let required = required && !is_ignored_conditional_branch(obj, subresource);
            walk(
                subresource,
                root_draft,
                draft,
                &resolver,
                defs,
                visited,
                references,
                required,
            )?;
        }
    }
    Ok(())
}
