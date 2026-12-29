use std::{collections::VecDeque, iter, mem, ptr, sync::Arc};

use crate::{
    canonical::{emit::schema_uri, parse::resource_uri},
    compiler,
    hash::{AHashMap, AHashSet},
    options::ValidationOptions,
};
use jsonschema_value::Json;
#[cfg(feature = "resolve-async")]
use referencing::AsyncRetrieve;
use referencing::{uri, Draft, Registry, Resolved, Resolver, Retrieve, Uri, SPECIFICATIONS};
use serde_json::{json, Map, Value};

fn bundle_from_registry(
    schema: &Value,
    draft: Draft,
    registry: &Registry<'_>,
    base_uri: &Uri<String>,
) -> Result<Value, referencing::Error> {
    let draft = compiler::root_draft(draft, registry, base_uri)?;
    let resolver = registry.resolver(base_uri.clone());
    let resource = draft.create_resource_ref(schema);
    let root_resolver = resolver.in_subresource(resource)?;
    let root_uri = root_resolver.base_uri();
    let reader_base_uri = compiler::resolve_base_uri(None, resource.id())?;
    let reader_resolver = registry.resolver(reader_base_uri);
    let walk_root = |moved: AHashSet<String>| {
        let mut walker = Walker {
            moved,
            // The bundle may hold the other document with the `$id` of the root
            needs_root_identifier: root_resolver.has_shared_id(),
            ..Walker::default()
        };
        walker.mark_resource(&resolver, Some(&reader_resolver));
        walker.mark_root_resources(schema, draft, &resolver, Some(&reader_resolver))?;
        walker.walk(schema, draft, &root_resolver, false, true)?;
        walker.walk_targets()?;
        walker.walk_meta_schemas()?;
        Ok::<_, referencing::Error>(walker)
    };
    let mut walker = walk_root(AHashSet::default())?;
    // An identifier takes effect only after `$ref` moves, which changes where references lead
    let moves_root = walker.needs_root_identifier && is_only_reference(schema, draft);
    if moves_root {
        walker = walk_root(AHashSet::from_iter([root_uri.as_str().to_owned()]))?;
    }

    // Schemas in the bundle take the vocabularies of the root when they declare no meta-schema
    let undeclared_draft = custom_meta_schema(schema).is_none().then_some(draft);
    let mut defs = Map::new();
    for Resource {
        uri,
        contents,
        draft: embedded_draft,
    } in walker.resources
    {
        // A boolean schema cannot hold `$id`, so embed the object schema it equals
        let mut embedded = match contents {
            Value::Bool(true) => Value::Object(Map::new()),
            Value::Bool(false) => json!({"not": {}}),
            other => point_at_embedded_resources(other, &walker.references),
        };
        // Ensure the embedded resource is discoverable both by its own draft and
        // by the root draft that will index subresources in the final bundle.
        if let Some(obj) = embedded.as_object_mut() {
            if walker.moved.contains(&uri) {
                move_reference(obj);
            }
            if contents.is_object() {
                declare_draft(obj, undeclared_draft, embedded_draft);
            }
            ensure_embedded_ids(obj, &uri, draft, embedded_draft);
        }
        defs.insert(uri, embedded);
    }
    let mut root = point_at_embedded_resources(schema, &walker.references);
    if let (true, Some(obj)) = (walker.needs_root_identifier, root.as_object_mut()) {
        if moves_root {
            move_reference(obj);
        }
        ensure_embedded_ids(obj, root_uri.as_str(), draft, draft);
    }
    merge_defs(root, defs, draft, &resolver)
}

pub(crate) fn bundle_with_options<F: Json>(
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
        return bundle_from_registry(schema, draft, &registry, &base_uri);
    }
    let (registry, base_uri) = compiler::build_registry(config, draft, resource)?;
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
        return bundle_from_registry(schema, draft, &registry, &base_uri);
    }
    let (registry, base_uri) = compiler::build_registry_async(config, draft, resource).await?;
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

/// `name` and the names to try after it when definitions already have it.
fn candidate_names(name: &str) -> impl Iterator<Item = String> + '_ {
    iter::once(name.to_owned()).chain((2..).map(move |suffix| format!("{name}_{suffix}")))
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
        for name in candidate_names(&uri) {
            match target.get(&name) {
                None => {
                    target.insert(name, resource);
                    break;
                }
                Some(definition) if is_resource(definition, &uri, root_draft, resolver)? => break,
                Some(_) => {}
            }
        }
    }
    Ok(())
}

/// Whether `definition` of the root is the resource at `uri`.
fn is_resource(
    definition: &Value,
    uri: &str,
    root_draft: Draft,
    resolver: &Resolver<'_>,
) -> Result<bool, referencing::Error> {
    let draft = resolver.detect_draft(root_draft, definition);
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
            if container_keyword == "$defs" {
                if let Some(Value::Object(existing)) = obj.get_mut("definitions") {
                    merge_entries(existing, defs, root_draft, &resolver)?;
                    return Ok(root);
                }
            }

            obj.insert(container_keyword.to_string(), Value::Object(defs));
        }
    }
    Ok(root)
}

/// Whether `schema` is a `$ref` that makes the draft ignore the keywords beside it, `$id` included.
fn is_only_reference(schema: &Value, draft: Draft) -> bool {
    matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) && schema.get("$ref").is_some()
}

/// Whether `keyword` moves with the `$ref` beside it. `definitions` has no effect of its own, so it
/// stays where references point.
fn moves_with_reference(keyword: &str) -> bool {
    !matches!(keyword, "$schema" | "definitions")
}

/// Move `$ref` into `allOf`, so that an identifier in `obj` takes effect. The keywords beside `$ref`
/// move too, since they would apply without it.
fn move_reference(obj: &mut Map<String, Value>) {
    let mut branch = Map::new();
    for (keyword, value) in mem::take(obj) {
        if !moves_with_reference(&keyword) {
            obj.insert(keyword, value);
        } else if !matches!(keyword.as_str(), "$id" | "id") {
            branch.insert(keyword, value);
        }
    }
    obj.insert("allOf".to_string(), json!([branch]));
}

/// The `$schema` of `schema` if it names no draft.
fn custom_meta_schema(schema: &Value) -> Option<&Value> {
    schema.get("$schema").filter(|declared| {
        declared
            .as_str()
            .is_some_and(|uri| Draft::from_schema_uri(uri) == Draft::Unknown)
    })
}

/// The URI that `declared`, a `$schema`, names. It does not resolve against the base URI.
fn meta_schema_uri(declared: &Value) -> Option<Uri<String>> {
    uri::from_str(declared.as_str()?).ok()
}

/// Make a reader of the bundle, who reads a schema without `$schema` in `undeclared_draft`, read
/// `obj` in `draft`.
fn declare_draft(obj: &mut Map<String, Value>, undeclared_draft: Option<Draft>, draft: Draft) {
    let declared = obj.get("$schema").and_then(Value::as_str);
    let declared_draft = declared.map_or(undeclared_draft, |uri| Some(Draft::from_schema_uri(uri)));
    // A custom meta-schema stays, since it also names the vocabularies
    if declared_draft != Some(draft) && declared_draft != Some(Draft::Unknown) {
        if let Some(uri) = schema_uri(draft) {
            obj.insert("$schema".to_string(), Value::String(uri.to_owned()));
        }
    }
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
            let anchor = id.find('#').map_or("", |start| &id[start..]);
            // A JSON Pointer leads to its target without an anchor
            if anchor.len() > 1 && !anchor.starts_with("#/") {
                keep_anchor(obj, uri, anchor, embedded_draft);
            }
        }
        _ => {
            obj.insert(embedded_keyword.to_string(), uri_value.clone());
        }
    }
    if root_keyword != embedded_keyword {
        obj.entry(root_keyword.to_string()).or_insert(uri_value);
    }
}

/// Keep `anchor`, from the identifier of `obj` before `uri` took its place, pointing at `obj`.
/// Drafts 4-7 write an anchor in the identifier keyword, which holds one value.
fn keep_anchor(obj: &mut Map<String, Value>, uri: &str, anchor: &str, draft: Draft) {
    if !matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) {
        return;
    }
    let definitions = obj
        .entry(definitions_keyword(draft))
        .or_insert_with(|| Value::Object(Map::new()));
    if let Value::Object(definitions) = definitions {
        let name = candidate_names(&format!("{uri}{anchor}"))
            .find(|name| !definitions.contains_key(name))
            .expect("There is always a free name");
        definitions.insert(
            name,
            json!({draft.id_keyword(): anchor, "allOf": [{"$ref": "#"}]}),
        );
    }
}

/// The `$ref` and `$id` values that lead elsewhere in the bundle as written, each with the URI
/// reference that takes its place.
type References = AHashMap<*const Value, String>;

/// Copy `value` with `references` in place of the values they are for.
fn point_at_embedded_resources(value: &Value, references: &References) -> Value {
    if references.is_empty() {
        return value.clone();
    }
    if let Some(reference) = references.get(&ptr::from_ref(value)) {
        return Value::String(reference.clone());
    }
    match value {
        Value::Object(object) => object
            .iter()
            .map(|(key, value)| (key.clone(), point_at_embedded_resources(value, references)))
            .collect(),
        Value::Array(items) => items
            .iter()
            .map(|item| point_at_embedded_resources(item, references))
            .collect(),
        _ => value.clone(),
    }
}

/// A document or a subschema with `$id` to embed.
struct Resource<'r> {
    uri: String,
    contents: &'r Value,
    draft: Draft,
}

/// What a reference leads to, where the keywords of its document may not.
struct Target<'r> {
    contents: &'r Value,
    resolver: Resolver<'r>,
    draft: Draft,
    required: bool,
}

/// The `$schema` of a schema in the bundle that names a custom meta-schema.
struct MetaSchema<'r> {
    declared: &'r Value,
    resolver: Resolver<'r>,
    required: bool,
}

/// A schema object below a target. Another target can lead to it with another base URI or draft.
#[derive(PartialEq, Eq, Hash)]
struct Visit {
    schema: *const Value,
    base_uri: Arc<Uri<String>>,
    draft: Draft,
    required: bool,
}

#[derive(Default)]
struct Walker<'r> {
    /// URIs of the resources that the bundle holds.
    embedded: AHashSet<String>,
    /// URIs of the embedded resources whose `$ref` moves into `allOf`.
    moved: AHashSet<String>,
    /// URIs of the resources of the root, each with its URI for a reader who does not know the base
    /// URI in the options. Holds only those that differ.
    reader_uris: AHashMap<String, Arc<Uri<String>>>,
    /// Whether some reference leads elsewhere for that reader.
    needs_root_identifier: bool,
    resources: Vec<Resource<'r>>,
    references: References,
    targets: VecDeque<Target<'r>>,
    meta_schemas: VecDeque<MetaSchema<'r>>,
    /// URIs of the custom meta-schemas that the schemas in the root declare.
    root_meta_schemas: AHashSet<String>,
    /// Those of them that the root holds.
    held_meta_schemas: Vec<Target<'r>>,
    /// Whether the walk is past everything that schemas refer to, and only meta-schemas are left.
    is_in_meta_schemas: bool,
    visited: AHashSet<Visit>,
}

impl<'r> Walker<'r> {
    /// Mark the resources that `schema` of the root holds. They are referenced in place, never
    /// embedded again.
    fn mark_root_resources(
        &mut self,
        schema: &Value,
        draft: Draft,
        resolver: &Resolver<'_>,
        reader_resolver: Option<&Resolver<'_>>,
    ) -> Result<(), referencing::Error> {
        if schema.is_object() {
            if let Some(mut uri) = custom_meta_schema(schema).and_then(meta_schema_uri) {
                uri.set_fragment(None);
                self.root_meta_schemas.insert(uri.as_str().to_owned());
            }
            let resource = draft.create_resource_ref(schema);
            let resolver = resolver.in_subresource(resource)?;
            let reader_resolver = reader_resolver
                .map(|reader| reader.in_subresource(resource))
                .transpose()?
                // Below a shared base URI every other one is shared too
                .filter(|reader| reader.base_uri() != resolver.base_uri());
            if resource.id().is_some() {
                self.mark_resource(&resolver, reader_resolver.as_ref());
            }
            for subresource in draft.subresources_of(schema) {
                let draft = resolver.detect_draft(draft, subresource);
                self.mark_root_resources(subresource, draft, &resolver, reader_resolver.as_ref())?;
            }
        }
        Ok(())
    }

    fn mark_resource(&mut self, resolver: &Resolver<'_>, reader_resolver: Option<&Resolver<'_>>) {
        let uri = resolver.base_uri().as_str().to_owned();
        let reader_uri = reader_resolver.map(Resolver::base_uri);
        if let Some(reader_uri) = reader_uri.filter(|reader_uri| reader_uri.as_str() != uri) {
            self.reader_uris.insert(uri.clone(), reader_uri);
        }
        self.embedded.insert(uri);
    }

    /// Whether `reference`, without its fragment, leads elsewhere than to the resource at `target`
    /// for a reader who does not know the base URI in the options.
    fn is_lost(
        &self,
        reference: &str,
        resolver: &Resolver<'_>,
        target: &Uri<String>,
    ) -> Result<bool, referencing::Error> {
        let base_uri = resolver.base_uri();
        let reader_base_uri = self
            .reader_uris
            .get(base_uri.as_str())
            .filter(|_| uri::is_relative(reference));
        let reader_target = self.reader_uris.get(target.as_str());
        if reader_base_uri.is_none() && reader_target.is_none() {
            return Ok(false);
        }
        let base_uri = reader_base_uri.unwrap_or(&base_uri);
        let target = resource_uri(reader_target.map_or(target.as_str(), |uri| uri.as_str()));
        let named = resolver.resolve_uri(&base_uri.borrow(), reference)?;
        Ok(resource_uri(named.as_str()) != target)
    }

    fn walk_targets(&mut self) -> Result<(), referencing::Error> {
        while let Some(target) = self.targets.pop_front() {
            self.walk(
                target.contents,
                target.draft,
                &target.resolver,
                true,
                target.required,
            )?;
        }
        Ok(())
    }

    /// Embed the custom meta-schemas of the schemas in the bundle and what those refer to. Every
    /// reader has the meta-schemas of the drafts.
    fn walk_meta_schemas(&mut self) -> Result<(), referencing::Error> {
        self.is_in_meta_schemas = true;
        for held in mem::take(&mut self.held_meta_schemas) {
            self.walk(
                held.contents,
                held.draft,
                &held.resolver,
                false,
                held.required,
            )?;
        }
        self.walk_targets()?;
        while let Some(meta_schema) = self.meta_schemas.pop_front() {
            let MetaSchema {
                declared,
                resolver,
                required,
            } = meta_schema;
            let Some(uri) = meta_schema_uri(declared) else {
                continue;
            };
            // It is not retrieved when the options name a draft
            if resolver.lookup(uri.as_str()).is_ok() {
                self.follow(declared, uri.as_str(), &resolver, required)?;
                self.walk_targets()?;
            }
        }
        Ok(())
    }

    /// Walk `schema`, which `resolver` is based at. Only below a target can references lead back to
    /// it.
    fn walk(
        &mut self,
        schema: &'r Value,
        draft: Draft,
        resolver: &Resolver<'r>,
        below_target: bool,
        required: bool,
    ) -> Result<(), referencing::Error> {
        let Value::Object(obj) = schema else {
            return Ok(());
        };
        if below_target
            && !self.visited.insert(Visit {
                schema: ptr::from_ref(schema),
                base_uri: resolver.base_uri(),
                draft,
                required,
            })
        {
            return Ok(());
        }

        if let Some(declared) = custom_meta_schema(schema) {
            self.meta_schemas.push_back(MetaSchema {
                declared,
                resolver: resolver.clone(),
                required,
            });
        }
        let dynamic_reference = obj
            .get("$dynamicRef")
            .filter(|_| draft.is_known_keyword("$dynamicRef"));
        for reference in obj.get("$ref").into_iter().chain(dynamic_reference) {
            let Value::String(ref_str) = reference else {
                continue;
            };
            if !ref_str.starts_with('#') {
                self.follow(reference, ref_str, resolver, required)?;
            } else if pointer_in(ref_str).is_some() {
                if let Some(moved) = self.moved_fragment(&resolver.base_uri(), ref_str) {
                    self.references.insert(ptr::from_ref(reference), moved);
                }
                if !is_walked(ref_str, draft) {
                    // A local reference that leads nowhere stays in the bundle
                    if let Ok(resolved) = resolver.lookup(ref_str) {
                        self.add_target(resolved, required);
                    }
                }
            }
        }

        // Recurse only into draft-defined subresource locations. This avoids
        // treating annotation payloads as schemas.
        for subresource in draft.subresources_of(schema) {
            if !subresource.is_object() {
                continue;
            }
            let required = required && !is_ignored_conditional_branch(obj, subresource);
            let draft = resolver.detect_draft(draft, subresource);
            let outer_base_uri = resolver.base_uri();
            let resolver = resolver.in_subresource(draft.create_resource_ref(subresource))?;
            self.keep_base_uri(subresource, draft, &outer_base_uri, &resolver.base_uri())?;
            if !self.is_in_meta_schemas
                && self
                    .root_meta_schemas
                    .contains(resolver.base_uri().as_str())
            {
                self.held_meta_schemas.push(Target {
                    contents: subresource,
                    resolver,
                    draft,
                    required,
                });
                continue;
            }
            self.walk(subresource, draft, &resolver, below_target, required)?;
        }
        Ok(())
    }

    fn follow(
        &mut self,
        reference: &'r Value,
        ref_str: &str,
        resolver: &Resolver<'r>,
        required: bool,
    ) -> Result<(), referencing::Error> {
        let lookup = || {
            let target = resolver.lookup_target(ref_str)?;
            let resource = resolver.enter_resource(target.document())?;
            Ok((target, resource))
        };
        let (target, resource) = match lookup() {
            Ok(resolved) => resolved,
            // The registry holds the references of an ignored branch only when another
            // reference selects it
            Err(_) if !required => return Ok(()),
            Err(error) => return Err(error),
        };
        // Embed the whole resource so the fragment still resolves inside it
        let (contents, inner_resolver, inner_draft) = resource.into_inner();
        let base_uri = inner_resolver.base_uri();
        let (document, fragment) = ref_str.split_at(ref_str.find('#').unwrap_or(ref_str.len()));

        if self.is_in_meta_schemas && SPECIFICATIONS.contains_resource(base_uri.as_str()) {
            return Ok(());
        }
        if inner_resolver.is_openapi_document(contents) {
            return Err(referencing::Error::OpenApiDocumentInBundle {
                uri: base_uri.as_str().to_owned(),
            });
        }
        if !self.embedded.contains(base_uri.as_str()) {
            let uri = base_uri.as_str().to_owned();
            self.embedded.insert(uri.clone());
            if is_only_reference(contents, inner_draft) {
                self.moved.insert(uri.clone());
            }
            self.walk(contents, inner_draft, &inner_resolver, false, required)?;
            self.resources.push(Resource {
                uri,
                contents,
                draft: inner_draft,
            });
        }
        // The bundle holds the resource under its base URI only, and a document that shares its
        // `$id` with a different one has a base URI that references in it do not resolve against
        let named = uri::resolve_against(&resolver.base_uri().borrow(), ref_str)?;
        let is_renamed = resource_uri(named.as_str()) != base_uri.as_str();
        let moved = self.moved_fragment(&base_uri, fragment);
        let document = if is_renamed {
            base_uri.as_str()
        } else {
            document
        };
        if is_renamed || moved.is_some() {
            let fragment = moved.as_deref().unwrap_or(fragment);
            self.references
                .insert(ptr::from_ref(reference), format!("{document}{fragment}"));
        }
        self.needs_root_identifier |= self.is_lost(document, resolver, &base_uri)?;
        if pointer_in(fragment).is_some() && !is_walked(fragment, inner_draft) {
            self.add_target(resolver.enter(&target), required);
        }
        Ok(())
    }

    /// Write the `$id` of `schema` as `base_uri` if it sets another base URI in the bundle, below
    /// the one at `outer_base_uri`.
    fn keep_base_uri(
        &mut self,
        schema: &'r Value,
        draft: Draft,
        outer_base_uri: &Uri<String>,
        base_uri: &Uri<String>,
    ) -> Result<(), referencing::Error> {
        let Some(id) = schema.get(draft.id_keyword()) else {
            return Ok(());
        };
        let is_moved = match id.as_str().filter(|id| uri::is_relative(id)) {
            Some(relative) if outer_base_uri != base_uri => {
                let named = uri::resolve_against(&outer_base_uri.borrow(), relative)?;
                resource_uri(named.as_str()) != resource_uri(base_uri.as_str())
            }
            _ => false,
        };
        if is_moved {
            self.references
                .insert(ptr::from_ref(id), base_uri.as_str().to_owned());
        }
        Ok(())
    }

    /// The fragment that leads to the target of `fragment` in the bundle, if the target moves into
    /// `allOf` of the resource at `base_uri`.
    fn moved_fragment(&self, base_uri: &Uri<String>, fragment: &str) -> Option<String> {
        if !self.moved.contains(base_uri.as_str()) {
            return None;
        }
        let pointer = pointer_in(fragment)?;
        let keyword = pointer.split('/').next()?;
        let keyword = percent_encoding::percent_decode_str(keyword)
            .decode_utf8()
            .ok()?;
        moves_with_reference(&keyword).then(|| format!("#/allOf/0/{pointer}"))
    }

    fn add_target(&mut self, resolved: Resolved<'r>, required: bool) {
        let (contents, resolver, draft) = resolved.into_inner();
        self.targets.push_back(Target {
            contents,
            resolver,
            draft,
            required,
        });
    }
}

/// The JSON Pointer that the fragment `reference` writes, still percent-encoded and without its
/// leading `/`.
fn pointer_in(reference: &str) -> Option<&str> {
    let fragment = reference.strip_prefix('#')?;
    if !uri::is_pointer_fragment(fragment) {
        return None;
    }
    Some(fragment.strip_prefix('/').unwrap_or_else(|| &fragment[3..]))
}

/// Whether every segment of `fragment` is a keyword that holds named subschemas or such a name, so
/// the walk of the resource reaches the target anyway.
fn is_walked(fragment: &str, draft: Draft) -> bool {
    let Some(pointer) = fragment.strip_prefix("#/") else {
        return false;
    };
    // A percent-encoded name can hold a `/`
    if pointer.contains('%') {
        return false;
    }
    let mut segments = pointer.split('/');
    while let Some(keyword) = segments.next() {
        let holds_subschemas = matches!(
            keyword,
            "$defs" | "definitions" | "dependentSchemas" | "patternProperties" | "properties"
        ) && draft.is_known_keyword(keyword);
        if !holds_subschemas || segments.next().is_none() {
            return false;
        }
    }
    true
}
