use crate::{evaluation::InstancePosition, LazyInstance};
use std::borrow::Cow;

use crate::{
    compiler::{self, CachedTarget, TargetIdentity, TargetNode},
    keywords::{BoxedValidator, BuiltinKeyword, CompilationResult},
    memo::Incoming,
    node::{PendingSchemaNode, ReferenceTarget, SchemaNode},
    paths::{KeywordLocation, LazyLocation, Location, RefTracker},
    types::JsonType,
    validator::{EvaluationResult, Validate, ValidationContext},
    Json, ValidationError,
};
use jsonschema_graph::Keyword as EdgeKeyword;
use referencing::{unescape_segment, uri, Draft, Resolved, Uri};
use serde_json::{Map, Value};
use std::sync::Arc;

/// A reference to a compiled node, or to a placeholder for a deferred one.
struct RefValidator<T> {
    inner: T,
    /// Location of this `$ref` keyword, e.g. `/$defs/Order/properties/foo/$ref`.
    /// Used for building the `tracker` prefix.
    ref_location: KeywordLocation,
    /// The resource base of the `$ref` target.
    /// E.g., `/$defs/Item` when `$ref` points to `#/$defs/Item`.
    /// Used for computing validator suffixes at runtime.
    ref_target_base: Location,
    /// Absolute URI of the `$ref` target, if its resource has one.
    target_location: Option<Arc<Uri<String>>>,
}

impl<F: Json, T: ReferenceTarget<F>> Validate<F> for RefValidator<T> {
    fn owned_ref_target(&self) -> Option<&crate::node::SchemaNode<F>> {
        self.inner.as_owned_node()
    }

    fn collect_object_part<'a>(&'a self, part: &mut super::all_of::ObjectPart<'a, F>) -> bool {
        self.inner
            .mergeable_node()
            .is_some_and(|node| node.collect_object_part(part))
    }

    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        self.inner.is_valid_by_reference(instance, ctx)
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        let child_tracker = RefTracker::new(&self.ref_location, &self.ref_target_base, tracker);
        self.inner
            .validate_by_reference(instance, location, Some(&child_tracker), ctx)
    }

    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        let child_tracker = RefTracker::new(&self.ref_location, &self.ref_target_base, tracker);
        self.inner.collect_errors_by_reference(
            instance,
            location,
            Some(&child_tracker),
            ctx,
            errors,
        );
    }

    fn evaluate_with_location(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        let child_tracker = RefTracker::new(&self.ref_location, &self.ref_target_base, tracker);
        self.inner.evaluate_with_location(
            instance,
            location,
            instance_location,
            Some(&child_tracker),
            ctx,
        )
    }

    /// Returns `ref_target_base` for `schema_path` output.
    ///
    /// Per 2020-12 Core 12.3.2, a keyword's absolute location holds no `$ref` or `$dynamicRef`
    /// as a non-terminal component.
    fn canonical_location(&self) -> Option<(&Location, Option<&Arc<Uri<String>>>)> {
        Some((&self.ref_target_base, self.target_location.as_ref()))
    }
}

/// Extract `ref_target_base` from a resolved URI fragment.
///
/// JSON Pointer fragments (starting with `/`) become the location path.
/// Anchor fragments (plain names like `#node`) resolve to root.
fn extract_ref_target_base<F: Json>(ctx: &compiler::Context<F>, alias: &Uri<String>) -> Location {
    if let Some(fragment) = alias.fragment() {
        let fragment = fragment.as_str();
        if uri::is_pointer_fragment(fragment) {
            // Fragment is URI percent-encoded (RFC 3986); Location stores JSON Pointers (RFC 6901).
            let decoded = percent_encoding::percent_decode_str(fragment).decode_utf8_lossy();
            return Location::within(&decoded, || Some(document_of(ctx, alias).ok()?.contents()));
        }
    }
    Location::new()
}

/// The document `alias` names, which its fragment counts from.
fn document_of<'a, F: Json>(
    ctx: &compiler::Context<'a, F>,
    alias: &Uri<String>,
) -> Result<Resolved<'a>, referencing::Error> {
    let alias = alias.as_str();
    ctx.lookup(alias.split_once('#').map_or(alias, |(base, _)| base))
}

/// Absolute URI of the target at `location` within the resource `base` names.
///
/// `None` when that resource has no URI of its own, i.e. only the default base URI.
fn target_location(base: &Uri<String>, location: &Location) -> Option<Arc<Uri<String>>> {
    if base.scheme().as_str() == compiler::DEFAULT_SCHEME {
        return None;
    }
    Some(pointer_uri(base, location))
}

/// URI of the schema at `location` within the resource `base` names.
fn pointer_uri(base: &Uri<String>, location: &Location) -> Arc<Uri<String>> {
    let mut fragment = uri::EncodedBuffer::new();
    fragment.encode_str::<uri::Path>(location.as_str());
    Arc::new(base.with_fragment(Some(fragment.as_estr())))
}

/// Whether `alias` names its target by an anchor rather than a JSON Pointer.
fn is_named(alias: &referencing::Uri<String>) -> bool {
    alias.fragment().is_some_and(|fragment| {
        !fragment.as_str().is_empty() && !uri::is_pointer_fragment(fragment.as_str())
    })
}

/// Location of a named target within its resource.
fn named_target_base<F: Json>(
    ctx: &compiler::Context<F>,
    resolved: &Resolved<'_>,
) -> Result<Location, referencing::Error> {
    let resolver = resolved.resolver();
    let resource = resolver.lookup("")?;
    // The URI may name another resource with the same `$id`, which does not hold the target
    Ok(ctx
        .anchor_location(resource.contents(), resolved.contents())
        .unwrap_or_default())
}

/// Length of the `pointer` prefix leading to the innermost `$id` subschema it passes through.
///
/// Zero when the pointer stays in the resource `alias` names.
fn embedded_resource_start<F: Json>(
    ctx: &compiler::Context<F>,
    alias: &Uri<String>,
    pointer: &Location,
    resolved: &Resolved<'_>,
) -> Result<usize, referencing::Error> {
    let target_base = resolved.resolver().base_uri();
    if alias
        .as_str()
        .strip_prefix(target_base.as_str())
        .is_some_and(|fragment| fragment.is_empty() || fragment.starts_with('#'))
    {
        return Ok(0);
    }
    let resource = resolved.resolver().lookup("")?.contents();
    let document = document_of(ctx, alias)?;
    let mut node = document.contents();
    let mut offset = 0;
    let mut start = 0;
    for segment in pointer.as_str().split('/').skip(1) {
        offset += 1 + segment.len();
        let next = match node {
            Value::Object(map) => map.get(unescape_segment(segment).as_ref()),
            Value::Array(items) => segment.parse::<usize>().ok().and_then(|idx| items.get(idx)),
            _ => None,
        };
        let Some(next) = next else {
            break;
        };
        node = next;
        if std::ptr::eq(node, resource) {
            start = offset;
        }
    }
    Ok(start)
}

/// Where the target of a reference sits.
pub(crate) struct LocatedTarget {
    pub(crate) location: Location,
    absolute: Option<Arc<Uri<String>>>,
    /// Where in `location` a `$id` subschema begins.
    pub(crate) resource_start: usize,
}

/// Locate the target `alias` names, `pointer` into its document, that `resolved` holds.
fn locate_target<F: Json>(
    ctx: &compiler::Context<F>,
    alias: &Uri<String>,
    pointer: Location,
    resolved: &Resolved<'_>,
) -> Result<LocatedTarget, referencing::Error> {
    let base = resolved.resolver().base_uri();
    // A pointer counts from the resource the reference names, an anchor from the one it is in.
    if is_named(alias) {
        let location = named_target_base(ctx, resolved)?;
        return Ok(LocatedTarget {
            absolute: target_location(&base, &location),
            location,
            resource_start: 0,
        });
    }
    let resource_start = embedded_resource_start(ctx, alias, &pointer, resolved)?;
    // The resource's own URI, which a document registered under another one keeps.
    let absolute = if resource_start == 0 {
        target_location(&base, &pointer)
    } else {
        let within = Location::from_escaped(&pointer.as_str()[resource_start..]);
        target_location(&base, &within)
    };
    Ok(LocatedTarget {
        location: pointer,
        absolute,
        resource_start,
    })
}

/// Locate the target `reference` names, which `keyword` resolved to `resolved`.
pub(crate) fn locate_reference_target<F: Json>(
    ctx: &compiler::Context<F>,
    keyword: &str,
    reference: &str,
    resolved: &Resolved<'_>,
) -> Result<LocatedTarget, referencing::Error> {
    let (alias, pointer) =
        ctx.ref_target(reference, |alias| extract_ref_target_base(ctx, alias))?;
    // The target depends on the dynamic scope, not on the string, as for the `$recursiveRef` node
    if keyword == "$recursiveRef" {
        return Ok(LocatedTarget {
            absolute: None,
            location: pointer,
            resource_start: 0,
        });
    }
    locate_target(ctx, &alias, pointer, resolved)
}

/// What a `$ref` holds: a node it owns, or one the tree owns elsewhere.
enum RefTarget<F: Json> {
    Node(SchemaNode<F>),
    Pending(PendingSchemaNode<F>),
}

impl<F: Json> From<TargetNode<F>> for RefTarget<F> {
    fn from(target: TargetNode<F>) -> Self {
        match target {
            TargetNode::Owned(node) => RefTarget::Node(node),
            TargetNode::Shared(node) => RefTarget::Pending(PendingSchemaNode::pointing_at(&node)),
        }
    }
}

impl<F: Json> From<CachedTarget<F>> for RefTarget<F> {
    fn from(target: CachedTarget<F>) -> Self {
        match target {
            CachedTarget::Node(target) => target.into(),
            CachedTarget::Placeholder(placeholder) => RefTarget::Pending(placeholder),
        }
    }
}

impl<F: Json> RefTarget<F> {
    fn into_validator(
        self,
        ref_location: KeywordLocation,
        ref_target_base: Location,
        target_location: Option<Arc<Uri<String>>>,
    ) -> BoxedValidator<F> {
        match self {
            RefTarget::Node(inner) => Box::new(RefValidator {
                inner,
                ref_location,
                ref_target_base,
                target_location,
            }),
            RefTarget::Pending(inner) => Box::new(RefValidator {
                inner,
                ref_location,
                ref_target_base,
                target_location,
            }),
        }
    }
}

/// Whether the target `resolved` is `parent`, the schema holding the reference, which then applies
/// nothing: it would check the same instance against the same keywords again.
///
/// This compares node identity rather than URIs because the location pointer is relative to the
/// enclosing document while the base URI may come from an `$id`-bearing subresource; composing the
/// two yields a URI that does not denote this schema and can collide with the target's.
fn leads_to_its_holder(resolved: &Resolved<'_>, parent: &Map<String, Value>) -> bool {
    resolved
        .contents()
        .as_object()
        .is_some_and(|target| std::ptr::eq(target, parent))
}

fn compile_reference_validator<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &Map<String, Value>,
    reference: &str,
    keyword: &str,
) -> Option<CompilationResult<'a, F>> {
    let dynamic = keyword == "$dynamicRef";
    let ((alias, ref_target_base), resolved) =
        match ctx.resolve_ref_target(reference, dynamic, |alias| {
            extract_ref_target_base(ctx, alias)
        }) {
            Ok(target) => target,
            Err(error) => return Some(Err(ValidationError::from(error))),
        };

    let ref_location = ctx.keyword_location(if dynamic {
        BuiltinKeyword::DynamicRef
    } else {
        BuiltinKeyword::Ref
    });
    let LocatedTarget {
        location: ref_target_base,
        absolute: target_location,
        resource_start,
    } = match locate_target(ctx, &alias, ref_target_base, &resolved) {
        Ok(located) => located,
        Err(error) => return Some(Err(ValidationError::from(error))),
    };

    if leads_to_its_holder(&resolved, parent) {
        return None;
    }

    // Every reference naming this schema shares its node; a `$dynamicRef` names the schema it
    // lands on in this dynamic scope.
    let identity = TargetIdentity::new(resolved.contents(), ref_target_base.clone());
    let edge_keyword = if dynamic {
        EdgeKeyword::DynamicRef
    } else {
        EdgeKeyword::Ref
    };
    if let Some((target, recorded)) = ctx.lookup_cached_target(&identity, resolved.resolver()) {
        ctx.record_reference(edge_keyword, recorded);
        return Some(Ok(RefTarget::from(target).into_validator(
            ref_location,
            ref_target_base,
            target_location,
        )));
    }

    ctx.mark_seen(&identity);

    if ctx.defers_ref_target(&resolved, &identity) {
        let placeholder = ctx.defer_ref_target(
            resolved,
            ref_target_base.clone(),
            resource_start,
            identity,
            edge_keyword,
        );
        return Some(Ok(Box::new(RefValidator {
            inner: placeholder,
            ref_location,
            ref_target_base,
            target_location,
        })));
    }

    let (contents, resolver, draft) = resolved.into_inner();
    let vocabularies = resolver.find_vocabularies(draft, contents);
    let resource_ref = draft.create_resource_ref(contents);
    let inner_ctx = match ctx.with_resolver_and_draft(
        resolver,
        resource_ref.draft(),
        vocabularies,
        ref_target_base.clone(),
    ) {
        Ok(inner_ctx) => inner_ctx.with_resource_start(resource_start),
        Err(error) => return Some(Err(error)),
    };
    Some(
        ctx.compile_ref_target(|| {
            compiler::compile_with_identity(
                inner_ctx,
                resource_ref,
                &identity,
                Incoming::Reference(edge_keyword),
            )
        })
        .map(|target| {
            RefTarget::from(target).into_validator(ref_location, ref_target_base, target_location)
        })
        .map_err(ValidationError::to_owned),
    )
}

/// Compile the subschema at the escaped JSON Pointer `pointer` in `document` as a `$ref` to it from
/// the root `ctx` is at compiles it, so the `$ref`s in it that name it share its node. Returns the
/// draft it is written in too.
pub(crate) fn compile_pointer_target<F: Json>(
    ctx: &compiler::Context<F>,
    document: &Value,
    pointer: &str,
) -> Result<(SchemaNode<F>, Draft), ValidationError<'static>> {
    let reference = uri::pointer_reference(pointer);
    let ((alias, target_base), resolved) = ctx.resolve_ref_target(&reference, false, |_| {
        Location::within(pointer, || Some(document))
    })?;
    let resource_start = embedded_resource_start(ctx, &alias, &target_base, &resolved)?;
    let identity = TargetIdentity::new(resolved.contents(), target_base.clone());
    ctx.mark_seen(&identity);
    let (contents, resolver, draft) = resolved.into_inner();
    let resource_ref = draft.create_resource_ref(contents);
    let vocabularies = resolver.find_vocabularies(draft, contents);
    let inner_ctx = ctx
        .with_resolver_and_draft(resolver, resource_ref.draft(), vocabularies, target_base)?
        .with_resource_start(resource_start);
    compiler::compile_with_identity(inner_ctx, resource_ref, &identity, Incoming::Written)
        .map(|target| (target.into_node(), draft))
        .map_err(ValidationError::to_owned)
}

fn compile_recursive_validator<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &Map<String, Value>,
    reference: &str,
) -> Option<CompilationResult<'a, F>> {
    let ref_location = ctx.keyword_location(BuiltinKeyword::RecursiveRef);
    let ref_target_base =
        match ctx.ref_target(reference, |alias| extract_ref_target_base(ctx, alias)) {
            Ok((_, base)) => base,
            Err(error) => return Some(Err(ValidationError::from(error))),
        };
    let resolved = match ctx.lookup_recursive_reference() {
        Ok(resolved) => resolved,
        Err(error) => return Some(Err(ValidationError::from(error))),
    };
    if leads_to_its_holder(&resolved, parent) {
        return None;
    }
    let target_location = target_location(&resolved.resolver().base_uri(), &ref_target_base);
    // Shares the node of every reference naming the resource it lands on in this dynamic scope.
    let identity = TargetIdentity::new(resolved.contents(), ref_target_base.clone());

    if let Some((target, recorded)) = ctx.lookup_cached_target(&identity, resolved.resolver()) {
        ctx.record_reference(EdgeKeyword::RecursiveRef, recorded);
        return Some(Ok(RefTarget::from(target).into_validator(
            ref_location,
            ref_target_base,
            target_location,
        )));
    }

    ctx.mark_seen(&identity);

    let (contents, resolver, draft) = resolved.into_inner();
    let vocabularies = resolver.find_vocabularies(draft, contents);
    let resource_ref = draft.create_resource_ref(contents);
    let target_base = ref_target_base.clone();
    let inner_ctx = match ctx.with_resolver_and_draft(
        resolver,
        resource_ref.draft(),
        vocabularies,
        target_base,
    ) {
        Ok(inner_ctx) => inner_ctx,
        Err(error) => return Some(Err(error)),
    };
    Some(
        compiler::compile_with_identity(
            inner_ctx,
            resource_ref,
            &identity,
            Incoming::Reference(EdgeKeyword::RecursiveRef),
        )
        .map(|target| {
            RefTarget::from(target).into_validator(ref_location, ref_target_base, target_location)
        })
        .map_err(ValidationError::to_owned),
    )
}

fn invalid_reference<'a, F: Json>(
    ctx: &compiler::Context<F>,
    keyword: &str,
    schema: &'a Value,
) -> ValidationError<'a> {
    let location = ctx.location().join(keyword);
    ValidationError::single_type_error(
        location.clone(),
        location.clone(),
        location,
        LazyInstance::Ready(Cow::Borrowed(schema)),
        JsonType::String,
    )
}

#[inline]
pub(crate) fn compile_impl<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
    keyword: &str,
) -> Option<CompilationResult<'a, F>> {
    if let Some(reference) = schema.as_str() {
        compile_reference_validator(ctx, parent, reference, keyword)
    } else {
        Some(Err(invalid_reference(ctx, keyword, schema)))
    }
}

#[inline]
pub(crate) fn compile_dynamic_ref<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    compile_impl(ctx, parent, schema, "$dynamicRef")
}

#[inline]
pub(crate) fn compile_ref<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    compile_impl(ctx, parent, schema, "$ref")
}

#[inline]
pub(crate) fn compile_recursive_ref<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    if let Some(reference) = schema.as_str() {
        compile_recursive_validator(ctx, parent, reference)
    } else {
        Some(Err(invalid_reference(ctx, "$recursiveRef", schema)))
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        error::ValidationErrorKind,
        tests_util::{self, Documents},
        ValidationError,
    };
    use referencing::{Registry, Uri};
    use serde_json::{json, Value};
    use test_case::test_case;

    fn no_validation_meta() -> Value {
        json!({
            "$id": "json-schema:///meta/no-validation",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/applicator": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": false
            }
        })
    }

    fn build_no_validation(schema: &Value, extra: &[(&str, Value)]) -> crate::Validator {
        let meta = no_validation_meta();
        let mut registry = crate::Registry::new()
            .add("json-schema:///meta/no-validation", &meta)
            .unwrap();
        for (uri, resource) in extra {
            registry = registry.add(*uri, resource).unwrap();
        }
        let registry = registry.prepare().unwrap();
        crate::options()
            .with_registry(&registry)
            .build(schema)
            .unwrap()
    }

    // A `$ref` re-entered while it is being validated counts as satisfied, so the sibling `$ref`
    // cannot be served a result taken outside that state.
    #[test]
    fn self_reference_under_not_agrees_across_modes() {
        let schema = json!({"allOf": [{"not": {"$ref": "#"}}, {"$ref": "#"}]});
        tests_util::is_not_valid(&schema, &json!([]));
    }

    // A cycle that applies `D3` or `D4` to its own instance again, while each is also reached on
    // other paths: a result kept while the cycle is cut short holds only where it was computed.
    #[test_case(
        &json!({"$defs": {
            "D0": {"allOf": [{"$ref": "#/$defs/D4"}]},
            "D2": {"allOf": [{"$ref": "#/$defs/D4"}], "anyOf": [{"$ref": "#/$defs/D0"}, true]},
            "D3": {"not": {"$ref": "#/$defs/D3"}, "oneOf": [{"$ref": "#/$defs/D2"}, true]},
            "D4": {"allOf": [{"$ref": "#/$defs/D3"}, {"$ref": "#/$defs/D4"}]}
        }, "$ref": "#/$defs/D0"}),
        &json!(1),
        false;
        "under oneOf"
    )]
    #[test_case(
        &json!({"$defs": {
            "D0": {"not": {"$ref": "#/$defs/D3"}},
            "D1": {"oneOf": [{"$ref": "#/$defs/D2"}, {"$ref": "#/$defs/D1"}]},
            "D2": {"allOf": [{"$ref": "#/$defs/D4"}]},
            "D3": {"anyOf": [{"$ref": "#/$defs/D1"}]},
            "D4": {"allOf": [{"$ref": "#/$defs/D3"}], "anyOf": [{"$ref": "#/$defs/D4"}]}
        }, "$ref": "#/$defs/D0"}),
        &json!(2),
        true;
        "under not"
    )]
    fn shared_target_on_a_cycle_on_one_instance_agrees_across_modes(
        schema: &Value,
        instance: &Value,
        valid: bool,
    ) {
        if valid {
            tests_util::is_valid(schema, instance);
        } else {
            tests_util::is_not_valid(schema, instance);
        }
    }

    // `D0` accepts where a target that led to it is being validated and rejects elsewhere.
    #[test_case(
        &json!({"$defs": {
            "D0": {"$ref": "#/$defs/D5"},
            "D1": {"anyOf": [{"$ref": "#"}, {}]},
            "D2": {"allOf": [{"$ref": "#/$defs/D0"}], "anyOf": [{"$ref": "#/$defs/D2"}], "properties": {"b": {"$ref": "#/$defs/D4"}}},
            "D4": {"allOf": [{"$ref": "#/$defs/D4"}, {"$ref": "#/$defs/D2"}, {"$ref": "#/$defs/D1"}]},
            "D5": {"allOf": [{"$ref": "#/$defs/D2"}, {"$ref": "#/$defs/D6"}], "properties": {"b": {"$ref": "#/$defs/D1"}}},
            "D6": {"required": ["a"]}
        }, "$ref": "#/$defs/D0"}),
        &json!({"a": 0, "b": {"b": {"a": 0}}}),
        &[
            "/b /$ref/$ref/allOf/0/$ref/properties/b/$ref/allOf/0/$ref/allOf/1/$ref/allOf/0/$ref/$ref/allOf/1/$ref/required",
            "/b /$ref/$ref/allOf/0/$ref/properties/b/$ref/allOf/1/$ref/allOf/0/$ref/$ref/allOf/1/$ref/required",
            "/b /$ref/$ref/allOf/0/$ref/allOf/0/$ref/$ref/allOf/0/$ref/properties/b/$ref/allOf/0/$ref/allOf/1/$ref/allOf/0/$ref/$ref/allOf/1/$ref/required",
            "/b /$ref/$ref/allOf/0/$ref/allOf/0/$ref/$ref/allOf/0/$ref/properties/b/$ref/allOf/1/$ref/allOf/0/$ref/$ref/allOf/1/$ref/required",
            " /$ref/$ref/allOf/0/$ref/allOf/0/$ref/$ref/allOf/0/$ref/anyOf",
            " /$ref/$ref/allOf/0/$ref/anyOf",
        ];
        "through allOf and anyOf"
    )]
    #[test_case(
        &json!({"$defs": {
            "D0": {"$ref": "#/$defs/D5"},
            "D1": {"anyOf": [{"$ref": "#"}, {}]},
            "D2": {"allOf": [{"$ref": "#/$defs/D0"}], "anyOf": [{"$ref": "#/$defs/D2"}], "properties": {"b": {"$ref": "#/$defs/D4"}}},
            "D4": {"allOf": [{"$ref": "#/$defs/D4"}, {"$ref": "#/$defs/D2"}, {"$ref": "#/$defs/D1"}]},
            "D5": {"allOf": [{"$ref": "#/$defs/D2"}, {"$ref": "#/$defs/D6"}], "properties": {"b": {"$ref": "#/$defs/D1"}}},
            "D6": {"required": ["a"]}
        }, "$ref": "#/$defs/D0", "unevaluatedProperties": true}),
        &json!({"a": 0, "b": {"b": {"a": 0}}}),
        &[
            "/b /$ref/$ref/allOf/0/$ref/properties/b/$ref/allOf/0/$ref/allOf/1/$ref/allOf/0/$ref/$ref/allOf/1/$ref/required",
            "/b /$ref/$ref/allOf/0/$ref/properties/b/$ref/allOf/1/$ref/allOf/0/$ref/$ref/allOf/1/$ref/required",
            "/b /$ref/$ref/allOf/0/$ref/allOf/0/$ref/$ref/allOf/0/$ref/properties/b/$ref/allOf/0/$ref/allOf/1/$ref/allOf/0/$ref/$ref/allOf/1/$ref/required",
            "/b /$ref/$ref/allOf/0/$ref/allOf/0/$ref/$ref/allOf/0/$ref/properties/b/$ref/allOf/1/$ref/allOf/0/$ref/$ref/allOf/1/$ref/required",
            " /$ref/$ref/allOf/0/$ref/allOf/0/$ref/$ref/allOf/0/$ref/anyOf",
            " /$ref/$ref/allOf/0/$ref/anyOf",
        ];
        "through allOf and anyOf beside unevaluatedProperties"
    )]
    #[test_case(
        &json!({"$defs": {
            "D0": {"allOf": [{"$ref": "#/$defs/D1"}, {"$ref": "#/$defs/D1"}, {"$ref": "#/$defs/D1"}], "dependentSchemas": {"a": {"$ref": "#/$defs/D0"}}, "required": ["b"]},
            "D1": {"oneOf": [{"$ref": "#/$defs/D1"}, {"$ref": "#/$defs/D0"}], "properties": {"c": {"$ref": "#/$defs/D1"}}}
        }, "$ref": "#/$defs/D0"}),
        &json!({"a": 1, "b": 1, "c": {"a": 1, "b": 1}}),
        &[
            " /$ref/allOf/0/$ref/oneOf",
            " /$ref/allOf/1/$ref/oneOf",
            " /$ref/allOf/2/$ref/oneOf",
        ];
        "through oneOf"
    )]
    #[test_case(
        &json!({"$defs": {
            "D0": {"$ref": "#/$defs/D2", "anyOf": [{"$ref": "#/$defs/D1"}]},
            "D1": {"$ref": "#", "allOf": [{"$ref": "#"}, {"$ref": "#"}]},
            "D2": {"allOf": [{"$ref": "#/$defs/D1"}], "required": ["a"]}
        }, "$ref": "#/$defs/D0"}),
        &json!({}),
        &[" /$ref/anyOf", " /$ref/$ref/required", " /$ref/$ref/allOf/0/$ref/allOf/0/$ref/$ref/$ref/required", " /$ref/$ref/allOf/0/$ref/allOf/1/$ref/$ref/$ref/required", " /$ref/$ref/allOf/0/$ref/$ref/$ref/$ref/required"];
        "accepting only inside a target that rejects"
    )]
    fn target_on_a_cycle_kept_where_it_was_computed(
        schema: &Value,
        instance: &Value,
        expected: &[&str],
    ) {
        tests_util::is_not_valid(schema, instance);
        let validator = crate::validator_for(schema).expect("Invalid schema");
        let errors: Vec<String> = validator
            .iter_errors(instance)
            .map(|error| format!("{} {}", error.instance_path(), error.evaluation_path()))
            .collect();
        assert_eq!(errors, expected);
    }

    // `D6` leads into a cycle that applies `D3` and `D4` to their own instance again: a result kept
    // for `D6` while that cycle is cut short would hide the `anyOf` error.
    #[test]
    fn shared_target_reaching_a_cycle_on_one_instance_keeps_every_error() {
        let schema = json!({"$defs": {
            "D0": {"allOf": [{"$ref": "#/$defs/D2"}], "properties": {"a": {"$ref": "#/$defs/D6"}, "b": {"$ref": "#/$defs/D3"}}},
            "D1": {"allOf": [{"$ref": "#/$defs/D5"}, {"$ref": "#/$defs/D3"}], "properties": {"a": {"$ref": "#/$defs/D1"}, "b": {"$ref": "#/$defs/D6"}}},
            "D2": {"allOf": [{"$ref": "#/$defs/D6"}, {"$ref": "#/$defs/D1"}], "properties": {"a": {"$ref": "#/$defs/D2"}, "b": {"required": ["a"]}}},
            "D3": {"allOf": [{"$ref": "#/$defs/D5"}, {"$ref": "#/$defs/D4"}]},
            "D4": {"anyOf": [{"const": 1}, {"$ref": "#/$defs/D3"}, {"$ref": "#/$defs/D6"}], "items": {"$ref": "#/$defs/D2"}},
            "D5": {"properties": {"a": {"$ref": "#/$defs/D0"}}},
            "D6": {"oneOf": [{"$ref": "#/$defs/D2"}, {"$ref": "#/$defs/D1"}, {"$ref": "#/$defs/D5"}]}
        }, "$ref": "#/$defs/D0"});
        let validator = crate::validator_for(&schema).expect("Invalid schema");
        let mut errors: Vec<(String, String)> = validator
            .iter_errors(&json!({"a": 1}))
            .map(|error| {
                (
                    error.instance_path().as_str().to_owned(),
                    error.schema_path().as_str().to_owned(),
                )
            })
            .collect();
        errors.sort();
        errors.dedup();
        assert_eq!(
            errors,
            [
                ("", "/$defs/D4/anyOf"),
                ("", "/$defs/D6/oneOf"),
                ("/a", "/$defs/D6/oneOf")
            ]
            .map(|(instance, schema)| (instance.to_owned(), schema.to_owned()))
        );
    }

    #[test]
    fn ref_same_document_inherits_disabled_validation_vocabulary() {
        let schema = json!({
            "$schema": "json-schema:///meta/no-validation",
            "$defs": {"t": {"type": "integer"}},
            "$ref": "#/$defs/t"
        });
        assert!(build_no_validation(&schema, &[]).is_valid(&json!("x")));
    }

    #[test]
    fn ref_cross_resource_uses_target_validation_enabled() {
        let target = json!({
            "$id": "https://example.com/on",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"t": {"type": "integer"}}
        });
        let schema = json!({
            "$schema": "json-schema:///meta/no-validation",
            "$ref": "https://example.com/on#/$defs/t"
        });
        let validator = build_no_validation(&schema, &[("https://example.com/on", target)]);
        assert!(!validator.is_valid(&json!("x")));
    }

    #[test]
    fn ref_cross_resource_uses_target_validation_disabled() {
        let target = json!({
            "$id": "https://example.com/off",
            "$schema": "json-schema:///meta/no-validation",
            "$defs": {"t": {"type": "integer"}}
        });
        let schema = json!({
            "$schema": "json-schema:///meta/no-validation",
            "$ref": "https://example.com/off#/$defs/t"
        });
        let validator = build_no_validation(&schema, &[("https://example.com/off", target)]);
        assert!(validator.is_valid(&json!("x")));
    }

    // Each error as `(evaluation path, schema path)`: the first one goes through the reference, the
    // second one leads to the keyword itself.
    #[test_case(
        &json!({"properties": {"foo": {"$ref": "#/definitions/foo"}}, "definitions": {"foo": {"type": "string"}}}),
        &json!({"foo": 42}),
        &[("/properties/foo/$ref/type", "/definitions/foo/type")];
        "one reference"
    )]
    #[test_case(
        &repeated_reference(),
        &json!({"a": "x", "b": 42}),
        &[("/properties/b/$ref/type", "/definitions/foo/type")];
        "repeated reference"
    )]
    #[test_case(&repeated_reference(), &json!({"a": "x", "b": "y"}), &[]; "repeated reference accepted")]
    #[test_case(
        &json!({
            "$ref": "#/definitions/node",
            "definitions": {"node": {"type": "object", "properties": {"child": {"$ref": "#/definitions/node"}}}}
        }),
        &json!({"child": {"child": 1}}),
        &[("/$ref/properties/child/$ref/properties/child/$ref/type", "/definitions/node/type")];
        "recursive reference"
    )]
    #[test_case(
        &json!({
            "properties": {"things": {"items": {
                "properties": {"code": {"type": "string", "$ref": "#/$defs/codes"}}
            }}},
            "$defs": {"codes": {"enum": ["AA", "BB"]}}
        }),
        &json!({"things": [{"code": "CC"}, {"code": "CC"}]}),
        &[("/properties/things/items/properties/code/$ref/enum", "/$defs/codes/enum"); 2];
        "two items"
    )]
    #[test_case(
        &json!({
            "$ref": "#/$defs/wrapper",
            "$defs": {
                "wrapper": {"properties": {"value": {"$ref": "#/$defs/item"}}},
                "item": {"type": "integer"}
            }
        }),
        &json!({"value": "not an integer"}),
        &[("/$ref/properties/value/$ref/type", "/$defs/item/type")];
        "nested references"
    )]
    #[test_case(
        &json!({
            "$ref": "#/$defs/level1",
            "$defs": {
                "level1": {"$ref": "#/$defs/level2"},
                "level2": {"$ref": "#/$defs/level3"},
                "level3": {"type": "boolean"}
            }
        }),
        &json!("not a boolean"),
        &[("/$ref/$ref/$ref/type", "/$defs/level3/type")];
        "reference to a reference"
    )]
    #[test_case(
        &json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true,
            "properties": {"value": {"type": "integer"}, "child": {"$recursiveRef": "#"}}
        }),
        &json!({"value": 1, "child": {"value": 2, "child": {"value": "not an int"}}}),
        &[(
            "/properties/child/$recursiveRef/properties/child/$recursiveRef/properties/value/type",
            "/properties/value/type"
        )];
        "$recursiveRef"
    )]
    #[test_case(
        &json!({
            "$dynamicAnchor": "node",
            "properties": {"data": {"type": "string"}, "child": {"$dynamicRef": "#node"}}
        }),
        &json!({"data": "parent", "child": {"data": 123}}),
        &[("/properties/child/$dynamicRef/properties/data/type", "/properties/data/type")];
        "$dynamicRef"
    )]
    #[test_case(
        &json!({"allOf": [{"$ref": "#/$defs/string"}, {"minLength": 5}], "$defs": {"string": {"type": "string"}}}),
        &json!(42),
        &[("/allOf/0/$ref/type", "/$defs/string/type")];
        "under allOf"
    )]
    #[test_case(
        &json!({
            "anyOf": [{"$ref": "#/$defs/integer"}, {"$ref": "#/$defs/boolean"}],
            "$defs": {"integer": {"type": "integer"}, "boolean": {"type": "boolean"}}
        }),
        &json!("string"),
        &[("/anyOf", "/anyOf")];
        "under anyOf"
    )]
    #[test_case(
        &json!({
            "properties": {"age": {"$ref": "#/$defs/integer"}, "name": {"$ref": "#/$defs/string"}},
            "$defs": {"integer": {"type": "integer"}, "string": {"type": "string"}}
        }),
        &json!({"age": "not an int", "name": 123}),
        &[
            ("/properties/age/$ref/type", "/$defs/integer/type"),
            ("/properties/name/$ref/type", "/$defs/string/type")
        ];
        "different references"
    )]
    #[test_case(
        &json!({
            "properties": {"data": {"$ref": "#name"}},
            "$defs": {"number": {"$anchor": "name", "type": "number"}}
        }),
        &json!({"data": "not a number"}),
        &[("/properties/data/$ref/type", "/$defs/number/type")];
        "anchor"
    )]
    #[test_case(
        &json!({"items": {"$ref": "#/$defs/string"}, "$defs": {"string": {"type": "string"}}}),
        &json!([1, 2, 3]),
        &[("/items/$ref/type", "/$defs/string/type"); 3];
        "under items"
    )]
    #[test_case(
        &json!({"additionalProperties": {"$ref": "#/$defs/integer"}, "$defs": {"integer": {"type": "integer"}}}),
        &json!({"a": "not int", "b": "also not int"}),
        &[("/additionalProperties/$ref/type", "/$defs/integer/type"); 2];
        "under additionalProperties"
    )]
    #[test_case(
        &json!({
            "properties": {"data": {"$ref": "#/$defs/type~1name"}},
            "$defs": {"type/name": {"type": "string"}}
        }),
        &json!({"data": 42}),
        &[("/properties/data/$ref/type", "/$defs/type~1name/type")];
        "escaped key"
    )]
    // `$ref` is a URI reference and `schema_path` is a JSON Pointer, which holds the space itself
    #[test_case(
        &json!({
            "properties": {"data": {"$ref": "#/$defs/Request%20class"}},
            "$defs": {"Request class": {"type": "string"}}
        }),
        &json!({"data": 42}),
        &[("/properties/data/$ref/type", "/$defs/Request class/type")];
        "percent-encoded key"
    )]
    #[test_case(
        &json!({
            "properties": {"data": {"$ref": "#%2F$defs%2Fname"}},
            "$defs": {"name": {"type": "string"}}
        }),
        &json!({"data": 42}),
        &[("/properties/data/$ref/type", "/$defs/name/type")];
        "percent-encoded leading slash"
    )]
    fn error_paths_through_references(schema: &Value, instance: &Value, expected: &[(&str, &str)]) {
        let validator = crate::validator_for(schema).expect("Invalid schema");
        let paths = |error: ValidationError<'_>| {
            (
                error.evaluation_path().to_string(),
                error.schema_path().to_string(),
            )
        };
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(evaluation, schema)| ((*evaluation).to_string(), (*schema).to_string()))
            .collect();
        let errors: Vec<_> = validator.iter_errors(instance).map(paths).collect();
        assert_eq!(errors, expected);
        let first = validator.validate(instance).err().map(paths);
        assert_eq!(first.as_ref(), expected.first());
        if expected.is_empty() {
            tests_util::is_valid_with(&validator, instance);
        } else {
            tests_util::is_not_valid_with(&validator, instance);
        }
    }

    // The second `$ref` to a definition reuses the node compiled for the first.
    fn repeated_reference() -> Value {
        json!({
            "properties": {"a": {"$ref": "#/definitions/foo"}, "b": {"$ref": "#/definitions/foo"}},
            "definitions": {"foo": {"type": "string"}}
        })
    }

    #[test_case(
        &json!({
            "$id": "https://example.com/schema.json",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "foo": {
                    "type": "array",
                    "items": { "$ref": "#/$defs/item" }
                }
            },
            "$defs": {
                "item": {
                    "type": "object",
                    "required": ["name", "value"],
                    "properties": {
                        "name": { "type": "string" },
                        "value": { "type": "boolean" }
                    }
                }
            }
        }),
        &json!({
            "foo": [{"name": "item1", "value": true}]
        }),
        vec![
            ("", "/properties"),
            ("/foo", "/properties/foo/items"),
            // schemaLocation is the canonical location WITHOUT $ref (per JSON Schema spec)
            // The $ref resolves to $defs/item, so properties keyword is at /$defs/item/properties
            ("/foo/0", "/$defs/item/properties"),
        ]
    ; "standard $ref")]
    #[test_case(
        &json!({
            "$id": "https://example.com/schema.json",
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true,
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "child": { "$recursiveRef": "#" }
            }
        }),
        &json!({
            "name": "parent",
            "child": {
                "name": "child",
                "child": { "name": "grandchild" }
            }
        }),
        vec![
            ("", "/properties"),
            // schemaLocation is the canonical location WITHOUT $recursiveRef (per JSON Schema spec)
            // $recursiveRef resolves to root (where $recursiveAnchor is), so properties is at /properties
            ("/child", "/properties"),
            // Same for nested - still resolves to root's /properties
            ("/child/child", "/properties"),
        ]
    ; "$recursiveRef")]
    fn keyword_locations(schema: &Value, instance: &Value, expected: Vec<(&str, &str)>) {
        let validator = crate::validator_for(schema).expect("Invalid schema");
        for (pointer, keyword_location) in expected {
            tests_util::assert_keyword_location(&validator, instance, pointer, keyword_location);
        }
    }

    // A reference node reports the location of its target, in the target's own resource.
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "https://example.com/leaf"}},
            "$defs": {"leaf": {"$id": "https://example.com/leaf", "type": "string"}}
        }),
        &json!({"a": 1}),
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/leaf#"),
            ("/properties/a/$ref/type", "https://example.com/leaf#/type"),
        ]
    ; "$ref to another resource")]
    #[test_case(
        &json!({
            "properties": {"a": {"$ref": "https://example.com/leaf"}},
            "$defs": {"leaf": {"$id": "https://example.com/leaf", "type": "string"}}
        }),
        &json!({"a": 1}),
        &[
            ("", ""),
            ("/properties", "/properties"),
            ("/properties/a", "/properties/a"),
            ("/properties/a/$ref", "https://example.com/leaf#"),
            ("/properties/a/$ref/type", "https://example.com/leaf#/type"),
        ]
    ; "$ref to another resource from a root without $id")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "https://example.com/leaf#/$defs/inner"}},
            "$defs": {
                "leaf": {
                    "$id": "https://example.com/leaf",
                    "$defs": {"inner": {"type": "string"}}
                }
            }
        }),
        &json!({"a": 1}),
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/leaf#/$defs/inner"),
            ("/properties/a/$ref/type", "https://example.com/leaf#/$defs/inner/type"),
        ]
    ; "$ref to a pointer in another resource")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "https://example.com/leaf#string"}},
            "$defs": {
                "leaf": {
                    "$id": "https://example.com/leaf",
                    "$defs": {"inner": {"$anchor": "string", "type": "string"}}
                }
            }
        }),
        &json!({"a": 1}),
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/leaf#/$defs/inner"),
            ("/properties/a/$ref/type", "https://example.com/leaf#/$defs/inner/type"),
        ]
    ; "$ref to an anchor in another resource")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "#/$defs/leaf"}},
            "$defs": {"leaf": {"type": "string"}}
        }),
        &json!({"a": 1}),
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/root#/$defs/leaf"),
            ("/properties/a/$ref/type", "https://example.com/root#/$defs/leaf/type"),
        ]
    ; "$ref within the same resource")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "#/$defs/f"}},
            "$defs": {"f": false}
        }),
        &json!({"a": 1}),
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/root#/$defs/f"),
        ]
    ; "$ref to a boolean schema")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "https://example.com/leaf#/$defs/f"}},
            "$defs": {"leaf": {"$id": "https://example.com/leaf", "$defs": {"f": false}}}
        }),
        &json!({"a": 1}),
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/leaf#/$defs/f"),
        ]
    ; "$ref to a boolean schema in another resource")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$dynamicRef": "https://example.com/leaf#node"}},
            "$defs": {
                "leaf": {
                    "$id": "https://example.com/leaf",
                    "$dynamicAnchor": "node",
                    "type": "string"
                }
            }
        }),
        &json!({"a": 1}),
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$dynamicRef", "https://example.com/leaf#"),
            ("/properties/a/$dynamicRef/type", "https://example.com/leaf#/type"),
        ]
    ; "$dynamicRef to another resource")]
    #[test_case(
        &json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$id": "https://example.com/root",
            "$recursiveAnchor": true,
            "type": "object",
            "properties": {"a": {"$ref": "https://example.com/tree"}},
            "$defs": {
                "tree": {
                    "$id": "https://example.com/tree",
                    "$recursiveAnchor": true,
                    "properties": {"child": {"$recursiveRef": "#"}}
                }
            }
        }),
        &json!({"a": {"child": 1}}),
        &[
            ("", "https://example.com/root#"),
            ("/type", "https://example.com/root#/type"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/tree#"),
            ("/properties/a/$ref/properties", "https://example.com/tree#/properties"),
            ("/properties/a/$ref/properties/child", "https://example.com/tree#/properties/child"),
            ("/properties/a/$ref/properties/child/$recursiveRef", "https://example.com/root#"),
            ("/properties/a/$ref/properties/child/$recursiveRef/type", "https://example.com/root#/type"),
            ("/properties/a/$ref/properties/child/$recursiveRef/properties", "https://example.com/root#/properties"),
        ]
    ; "$recursiveRef to another resource")]
    // `unevaluatedProperties` compiles the embedded resource first; the plain `$ref` reuses it.
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "$ref": "https://example.com/root#/$defs/d0",
            "dependentSchemas": {"a": {"$ref": "https://example.com/root#anchor"}},
            "$defs": {
                "d0": {"$id": "https://example.com/r0", "allOf": [true]},
                "d5": {
                    "$anchor": "anchor",
                    "anyOf": [
                        {"$ref": "https://example.com/root#/$defs/d6"},
                        {"properties": {"x": {"$ref": "https://example.com/root#/$defs/d0"}}}
                    ]
                },
                "d6": {"properties": {"c": {"$ref": "https://example.com/root#", "unevaluatedProperties": false}}}
            }
        }),
        &json!({"x": 1, "a": "s"}),
        &[
            ("", "https://example.com/root#"),
            ("/dependentSchemas", "https://example.com/root#/dependentSchemas"),
            ("/dependentSchemas/a", "https://example.com/root#/dependentSchemas/a"),
            ("/dependentSchemas/a/$ref", "https://example.com/root#/$defs/d5"),
            ("/dependentSchemas/a/$ref/anyOf", "https://example.com/root#/$defs/d5/anyOf"),
            ("/dependentSchemas/a/$ref/anyOf/0", "https://example.com/root#/$defs/d5/anyOf/0"),
            ("/dependentSchemas/a/$ref/anyOf/0/$ref", "https://example.com/root#/$defs/d6"),
            ("/dependentSchemas/a/$ref/anyOf/0/$ref/properties", "https://example.com/root#/$defs/d6/properties"),
            ("/dependentSchemas/a/$ref/anyOf/1", "https://example.com/root#/$defs/d5/anyOf/1"),
            ("/dependentSchemas/a/$ref/anyOf/1/properties", "https://example.com/root#/$defs/d5/anyOf/1/properties"),
            ("/dependentSchemas/a/$ref/anyOf/1/properties/x", "https://example.com/root#/$defs/d5/anyOf/1/properties/x"),
            ("/dependentSchemas/a/$ref/anyOf/1/properties/x/$ref", "https://example.com/r0#"),
            ("/dependentSchemas/a/$ref/anyOf/1/properties/x/$ref/allOf", "https://example.com/r0#/allOf"),
            ("/dependentSchemas/a/$ref/anyOf/1/properties/x/$ref/allOf/0", "https://example.com/r0#/allOf/0"),
            ("/$ref", "https://example.com/r0#"),
            ("/$ref/allOf", "https://example.com/r0#/allOf"),
            ("/$ref/allOf/0", "https://example.com/r0#/allOf/0"),
        ]
    ; "embedded resource compiled under unevaluatedProperties first")]
    fn reference_node_schema_location(schema: &Value, instance: &Value, expected: &[(&str, &str)]) {
        let validator = crate::validator_for(schema).expect("Invalid schema");
        let output = serde_json::to_value(validator.evaluate(instance).list())
            .expect("Output should serialize");
        let locations: Vec<(&str, &str)> = output["details"]
            .as_array()
            .expect("List output has details")
            .iter()
            .map(|node| {
                (
                    node["evaluationPath"].as_str().expect("Evaluation path"),
                    node["schemaLocation"].as_str().expect("Schema location"),
                )
            })
            .collect();
        assert_eq!(locations, expected);
    }

    // A JSON Pointer that enters a subschema with its own `$id` counts from that subschema.
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "#/$defs/leaf/properties/x"}},
            "$defs": {
                "leaf": {
                    "$id": "https://example.com/leaf",
                    "properties": {"x": {"type": "string"}}
                }
            }
        }),
        &[],
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/leaf#/properties/x"),
            ("/properties/a/$ref/type", "https://example.com/leaf#/properties/x/type"),
        ],
        &["https://example.com/leaf#/properties/x/type"]
    ; "pointer below an embedded resource")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "#/$defs/leaf"}},
            "$defs": {"leaf": {"$id": "https://example.com/leaf", "type": "string"}}
        }),
        &[],
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/leaf#"),
            ("/properties/a/$ref/type", "https://example.com/leaf#/type"),
        ],
        &["https://example.com/leaf#/type"]
    ; "pointer to an embedded resource")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "https://example.com/alias"}}
        }),
        &[("https://example.com/alias", json!({"$id": "https://example.com/real", "type": "string"}))],
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/real#"),
            ("/properties/a/$ref/type", "https://example.com/real#/type"),
        ],
        &["https://example.com/real#/type"]
    ; "resource registered under another URI than its id")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "https://example.com/alias#/$defs/s"}}
        }),
        &[(
            "https://example.com/alias",
            json!({"$id": "https://example.com/real", "$defs": {"s": {"type": "string"}}})
        )],
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/real#/$defs/s"),
            ("/properties/a/$ref/type", "https://example.com/real#/$defs/s/type"),
        ],
        &["https://example.com/real#/$defs/s/type"]
    ; "pointer into a resource registered under another URI than its id")]
    #[test_case(
        &json!({
            "properties": {"a": {"$ref": "#/$defs/leaf/properties/x"}},
            "$defs": {
                "leaf": {
                    "$id": "https://example.com/leaf",
                    "properties": {"x": {"type": "string"}}
                }
            }
        }),
        &[],
        &[
            ("", ""),
            ("/properties", "/properties"),
            ("/properties/a", "/properties/a"),
            ("/properties/a/$ref", "https://example.com/leaf#/properties/x"),
            ("/properties/a/$ref/type", "https://example.com/leaf#/properties/x/type"),
        ],
        &["https://example.com/leaf#/properties/x/type"]
    ; "pointer below an embedded resource from a root without $id")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "#/$defs/leaf/$defs/inner/properties/x"}},
            "$defs": {
                "leaf": {
                    "$id": "https://example.com/leaf",
                    "$defs": {
                        "inner": {
                            "$id": "https://example.com/inner",
                            "properties": {"x": {"type": "string"}}
                        }
                    }
                }
            }
        }),
        &[],
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/inner#/properties/x"),
            ("/properties/a/$ref/type", "https://example.com/inner#/properties/x/type"),
        ],
        &["https://example.com/inner#/properties/x/type"]
    ; "pointer below two embedded resources")]
    #[test_case(
        &json!({"$ref": "https://example.com/ext#/$defs/n"}),
        &[(
            "https://example.com/ext",
            json!({
                "$id": "https://example.com/ext",
                "$defs": {"n": {"$id": "https://example.com/inner", "type": "string"}}
            }),
        )],
        &[
            ("", ""),
            ("/$ref", "https://example.com/inner#"),
            ("/$ref/type", "https://example.com/inner#/type"),
        ],
        &["https://example.com/inner#/type"]
    ; "pointer into a registry resource to an embedded resource")]
    #[test_case(
        &json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "#/definitions/leaf/properties/x"}},
            "definitions": {
                "leaf": {
                    "$id": "https://example.com/leaf",
                    "properties": {"x": {"type": "string"}}
                }
            }
        }),
        &[],
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/leaf#/properties/x"),
            ("/properties/a/$ref/type", "https://example.com/leaf#/properties/x/type"),
        ],
        &["https://example.com/leaf#/properties/x/type"]
    ; "Draft 7 pointer below an embedded resource")]
    #[test_case(
        &json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "#/$defs/leaf/properties/x"}},
            "$defs": {
                "leaf": {
                    "$id": "https://example.com/leaf",
                    "properties": {"x": {"type": "string"}}
                }
            }
        }),
        &[],
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/leaf#/properties/x"),
            ("/properties/a/$ref/type", "https://example.com/leaf#/properties/x/type"),
        ],
        &["https://example.com/leaf#/properties/x/type"]
    ; "Draft 2019-09 pointer below an embedded resource")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "#%2F$defs%2Fleaf%2Fproperties%2Fx"}},
            "$defs": {
                "leaf": {
                    "$id": "https://example.com/leaf",
                    "properties": {"x": {"type": "string"}}
                }
            }
        }),
        &[],
        &[
            ("", "https://example.com/root#"),
            ("/properties", "https://example.com/root#/properties"),
            ("/properties/a", "https://example.com/root#/properties/a"),
            ("/properties/a/$ref", "https://example.com/leaf#/properties/x"),
            ("/properties/a/$ref/type", "https://example.com/leaf#/properties/x/type"),
        ],
        &["https://example.com/leaf#/properties/x/type"]
    ; "percent-encoded pointer below an embedded resource")]
    fn pointer_through_embedded_resource(
        schema: &Value,
        resources: &[(&str, Value)],
        expected_evaluation: &[(&str, &str)],
        expected_errors: &[&str],
    ) {
        let mut registry = crate::Registry::new();
        for (uri, resource) in resources {
            registry = registry.add(*uri, resource).expect("Valid resource");
        }
        let registry = registry.prepare().expect("Registry should prepare");
        let validator = crate::options()
            .with_registry(&registry)
            .build(schema)
            .expect("Invalid schema");
        let instance = json!({"a": 1});
        let output = serde_json::to_value(validator.evaluate(&instance).list())
            .expect("Output should serialize");
        let evaluation: Vec<(&str, &str)> = output["details"]
            .as_array()
            .expect("List output has details")
            .iter()
            .map(|node| {
                (
                    node["evaluationPath"].as_str().expect("Evaluation path"),
                    node["schemaLocation"].as_str().expect("Schema location"),
                )
            })
            .collect();
        let errors: Vec<String> = validator
            .iter_errors(&instance)
            .map(|error| {
                error
                    .absolute_keyword_location()
                    .expect("Absolute keyword location")
                    .to_string()
            })
            .collect();
        assert_eq!(
            (evaluation, errors),
            (
                expected_evaluation.to_vec(),
                expected_errors.iter().map(ToString::to_string).collect()
            )
        );
    }

    // Annotations collected at a reference node carry the target's location.
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "https://example.com/leaf"}},
            "$defs": {"leaf": {"$id": "https://example.com/leaf", "x-note": 1}}
        }),
        ("https://example.com/leaf#", Some("https://example.com/leaf#"))
    ; "another resource")]
    #[test_case(
        &json!({
            "properties": {"a": {"$ref": "https://example.com/leaf"}},
            "$defs": {"leaf": {"$id": "https://example.com/leaf", "x-note": 1}}
        }),
        ("https://example.com/leaf#", Some("https://example.com/leaf#"))
    ; "another resource from a root without $id")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "properties": {"a": {"$ref": "#/$defs/leaf"}},
            "$defs": {"leaf": {"x-note": 1}}
        }),
        ("https://example.com/root#/$defs/leaf", Some("https://example.com/root#/$defs/leaf"))
    ; "same resource")]
    #[test_case(
        &json!({
            "properties": {"a": {"$ref": "#/$defs/leaf"}},
            "$defs": {"leaf": {"x-note": 1}}
        }),
        ("/$defs/leaf", None)
    ; "same resource without $id")]
    fn reference_node_annotation_location(schema: &Value, expected: (&str, Option<&str>)) {
        let validator = crate::validator_for(schema).expect("Invalid schema");
        let evaluation = validator.evaluate(&json!({"a": "x"}));
        let locations: Vec<(&str, Option<&str>)> = evaluation
            .iter_annotations()
            .filter(|entry| entry.annotations.value() == &json!({"x-note": 1}))
            .map(|entry| {
                (
                    entry.schema_location,
                    entry.absolute_keyword_location.map(Uri::as_str),
                )
            })
            .collect();
        assert_eq!(locations, vec![expected]);
    }

    // A keyword in a resource under the default base has no absolute location, as in a schema
    // without `$id`, even when a resource with one reaches it.
    #[test_case(
        &json!({"$id": "http://example.com/root", "properties": {"x": {"$ref": "json-schema:///other"}}}),
        &json!({"x": "a"}),
        None
    ; "reference")]
    #[test_case(
        &json!({"$id": "http://example.com/root", "$ref": "json-schema:///other"}),
        &json!("a"),
        None
    ; "reference at the root")]
    #[test_case(
        &json!({"$id": "http://example.com/root", "items": {"$ref": "json-schema:///other#/$defs/s"}}),
        &json!([0]),
        None
    ; "pointer below the resource root")]
    #[test_case(
        &json!({"$id": "http://example.com/root", "properties": {"x": {"$ref": "json-schema:///never"}}}),
        &json!({"x": 1}),
        None
    ; "false resource")]
    #[test_case(
        &json!({"$id": "http://example.com/root", "properties": {"x": {"$id": "json-schema:///inner", "maxLength": 0}}}),
        &json!({"x": "a"}),
        None
    ; "embedded resource")]
    #[test_case(
        &json!({"$id": "http://example.com/root", "properties": {"x": {"$ref": "http://example.com/other"}}}),
        &json!({"x": "a"}),
        Some("http://example.com/other#/maxLength")
    ; "resource with an absolute URI")]
    fn resource_under_default_base(schema: &Value, instance: &Value, expected: Option<&str>) {
        let other = json!({"maxLength": 0, "$defs": {"s": {"minimum": 1}}});
        let registry = crate::Registry::new()
            .add("json-schema:///other", &other)
            .expect("Valid resource")
            .add("http://example.com/other", &other)
            .expect("Valid resource")
            .add("json-schema:///never", json!(false))
            .expect("Valid resource")
            .prepare()
            .expect("Registry should prepare");
        let validator = crate::options()
            .with_registry(&registry)
            .build(schema)
            .expect("Invalid schema");
        let error = validator.validate(instance).expect_err("Invalid instance");
        let errors: Vec<Option<String>> = validator
            .iter_errors(instance)
            .map(|error| error.absolute_keyword_location().map(ToString::to_string))
            .collect();
        let evaluation: Vec<Option<String>> = validator
            .evaluate(instance)
            .iter_errors()
            .map(|entry| entry.absolute_keyword_location.map(ToString::to_string))
            .collect();
        let expected = expected.map(str::to_string);
        assert_eq!(
            (
                error.absolute_keyword_location().map(ToString::to_string),
                errors,
                evaluation
            ),
            (expected.clone(), vec![expected.clone()], vec![expected])
        );
    }

    // A rejected name's own error is located at the keyword that rejected it.
    #[test]
    fn property_name_in_resource_under_default_base() {
        let other = json!({"maxLength": 0});
        let registry = crate::Registry::new()
            .add("json-schema:///other", &other)
            .expect("Valid resource")
            .prepare()
            .expect("Registry should prepare");
        let validator = crate::options()
            .with_registry(&registry)
            .build(&json!({"$id": "http://example.com/root", "propertyNames": {"$ref": "json-schema:///other"}}))
            .expect("Invalid schema");
        let instance = json!({"x": 1});
        let name_location = |error: &ValidationError<'_>| match error.kind() {
            ValidationErrorKind::PropertyNames { error } => {
                error.absolute_keyword_location().map(ToString::to_string)
            }
            kind => panic!("Unexpected error kind: {kind:?}"),
        };
        let error = validator.validate(&instance).expect_err("Invalid instance");
        let errors: Vec<Option<String>> = validator
            .iter_errors(&instance)
            .map(|error| name_location(&error))
            .collect();
        assert_eq!((name_location(&error), errors), (None, vec![None]));
    }

    fn external_document() -> Value {
        json!({
            "file:///ext.yaml": {
                "responses": {
                    "200": {"$defs": {"x": {"$anchor": "num", "type": "integer"}}, "$ref": "#num"}
                },
                "components": {"schemas": {"c3": {"type": "integer"}}},
                "paths": {
                    "/users/{id}": {"schema": {"$ref": "other.yaml"}},
                    "/\u{e9}": {"schema": {"$ref": "other.yaml"}}
                }
            },
            "file:///other.yaml": {"type": "integer"}
        })
    }

    fn document_with_another_id() -> Value {
        json!({
            "http://a/document.json": {
                "$id": "http://b/nested/document.json",
                "$defs": {"integer": {"$ref": "integer.json"}},
                "components": {
                    "integer": {"$ref": "integer.json"},
                    "positive": {"$ref": "positive.json"}
                }
            },
            "http://b/nested/integer.json": {"type": "integer"},
            "http://b/nested/positive.json": {"minimum": 1}
        })
    }

    // Every schema accepts `42` and rejects `"string"`
    #[test_case(
        &json!({"$ref": "/indirection#/baz"}),
        json!({
            "json-schema:///indirection": {"$id": "/indirection", "baz": {"$ref": "/types#/foo"}},
            "json-schema:///types": {
                "$id": "/types",
                "foo": {"$id": "#/foo", "$ref": "#/bar"},
                "bar": {"type": "integer"}
            }
        });
        "reference in a referenced document"
    )]
    #[test_case(
        &json!({"$ref": "/doc#/definitions/foo"}),
        json!({"json-schema:///doc": {"$id": "/doc", "definitions": {"foo": {"type": "integer"}}}});
        "basic fragment"
    )]
    #[test_case(
        &json!({"$ref": "/doc#/definitions/foo"}),
        json!({"json-schema:///doc": {
            "$id": "/doc",
            "definitions": {"foo": {"$ref": "#/definitions/bar"}, "bar": {"type": "integer"}}
        }});
        "intermediate reference"
    )]
    #[test_case(
        &json!({"$ref": "/doc#/refs/first"}),
        json!({
            "json-schema:///doc": {"$id": "/doc", "refs": {"first": {"$ref": "/other#/refs/second"}}},
            "json-schema:///other": {"$id": "/other", "refs": {"second": {"type": "integer"}}}
        });
        "several documents"
    )]
    #[test_case(
        &json!({"$ref": "/doc#/defs/foo"}),
        json!({"json-schema:///doc": {
            "$id": "/doc",
            "defs": {"foo": {"$id": "#/defs/foo", "$ref": "#/defs/bar"}, "bar": {"type": "integer"}}
        }});
        "identifier and fragment"
    )]
    #[test_case(
        &json!({"$ref": "/doc#/outer"}),
        json!({"json-schema:///doc": {
            "$id": "/doc",
            "outer": {"$ref": "#/middle"},
            "middle": {"$id": "#/middle", "$ref": "#/inner"},
            "inner": {"type": "integer"}
        }});
        "nested references"
    )]
    #[test_case(
        &json!({
            "$id": "foo://schema_1.json",
            "$ref": "#/$defs/a/b",
            "$defs": {"a": {"b": {"$ref": "foo://schema_2.json"}}}
        }),
        json!({"foo://schema_2.json": {"$id": "foo://schema_2.json", "type": "integer"}});
        "custom scheme below an unknown keyword"
    )]
    #[test_case(
        &json!({"$id": "file:///tmp/schemas/root.json", "$ref": "one.json#/$defs/obj"}),
        json!({
            "file:///tmp/schemas/one.json": {"$defs": {"obj": {"$ref": "other.json#/$defs/obj"}}},
            "file:///tmp/schemas/other.json": {"$defs": {"obj": {"type": "number"}}}
        });
        "relative reference with a fragment"
    )]
    #[test_case(
        &json!({
            "$id": "file:///tmp",
            "$ref": "#/components/schemas/c1",
            "components": {"schemas": {
                "c1": {"$ref": "#/components/schemas/c2"},
                "c2": {"$ref": "ext.yaml#/components/schemas/c3"}
            }}
        }),
        external_document();
        "local references to an external one"
    )]
    // A `$ref` pointer through a numeric object key (an OpenAPI response code) reaches the
    // references nested under its target
    #[test_case(&reference_to_a_response("200", "/x"), external_document(); "numeric key")]
    #[test_case(&reference_to_a_response("0", "/x"), external_document(); "zero key")]
    #[test_case(&reference_to_a_response("ok", "/x"), external_document(); "string key")]
    #[test_case(&reference_to_a_response("200", "/x/{id}"), external_document(); "percent-encoded key")]
    #[test_case(&json!({"$id": "file:///tmp", "$ref": "ext.yaml#/responses/200"}), external_document(); "external numeric key")]
    #[test_case(&json!({"$id": "file:///tmp", "$ref": "ext.yaml#/paths/~1users~1%7Bid%7D/schema"}), external_document(); "external percent-encoded braces")]
    #[test_case(&json!({"$id": "file:///tmp", "$ref": "ext.yaml#/paths/~1%C3%A9/schema"}), external_document(); "external percent-encoded non-ASCII")]
    // References under the target resolve against the `$id` of the retrieved document
    #[test_case(&json!({"$ref": "http://a/document.json#/components/integer"}), document_with_another_id(); "another id")]
    #[test_case(&json!({"$ref": "http://a/document.json#/$defs/integer"}), document_with_another_id(); "another id, target among definitions")]
    #[test_case(
        &json!({"allOf": [
            {"$ref": "http://a/document.json#/components/integer"},
            {"$ref": "http://a/document.json#/components/positive"}
        ]}),
        document_with_another_id();
        "another id, two references"
    )]
    fn reference_into_retrieved_documents(schema: &Value, documents: Value) {
        let validator = crate::options()
            .with_retriever(Documents(documents))
            .build(schema)
            .expect("Should build validator");

        tests_util::is_valid_with(&validator, &json!(42));
        tests_util::is_not_valid_with(&validator, &json!("string"));
    }

    fn reference_to_a_response(status: &str, path: &str) -> Value {
        let escaped = path
            .replace('/', "~1")
            .replace('{', "%7B")
            .replace('}', "%7D");
        json!({
            "$id": "file:///tmp",
            "$ref": format!("#/paths/{escaped}/responses/{status}"),
            "paths": {path: {"responses": {status: {"$ref": "ext.yaml#/components/schemas/c3"}}}}
        })
    }

    #[test_case(
        &json!({
            "$id": "file:///tmp",
            "$ref": "#/components/schemas/c1",
            "components": {"schemas": {
                "c1": {"properties": {"p": {"$ref": "ext.yaml#/components/schemas/c3"}}}
            }}
        }),
        external_document(),
        &json!({"p": 42}),
        &json!({"p": "string"});
        "external reference below the target of a local one"
    )]
    // Local references in a retrieved document resolve against its root
    #[test_case(
        &json!({"$ref": "file:///tmp/json#/components/schemas/c1"}),
        json!({
            "file:///tmp/json": {"components": {"schemas": {
                "c1": {"type": "array", "items": {"$ref": "#/components/schemas/c2"}},
                "c2": {"$ref": "ext.json#/components/schemas/c3"}
            }}},
            "file:///tmp/ext.json": {"components": {"schemas": {"c3": {"type": "integer"}}}}
        }),
        &json!([1, 2, 3]),
        &json!(["a", "b"]);
        "local reference in a retrieved document"
    )]
    fn reference_below_a_target_into_retrieved_documents(
        schema: &Value,
        documents: Value,
        valid: &Value,
        invalid: &Value,
    ) {
        let validator = crate::options()
            .with_retriever(Documents(documents))
            .build(schema)
            .expect("Should build validator");

        tests_util::is_valid_with(&validator, valid);
        tests_util::is_not_valid_with(&validator, invalid);
    }

    #[test_case(&json!({"$ref": "#"}); "root")]
    #[test_case(&json!({"$ref": ""}); "empty reference")]
    #[test_case(
        &json!({"$ref": "#/$defs/a", "$defs": {"a": {"$ref": "#/$defs/b"}, "b": {"$ref": "#/$defs/a"}}});
        "two definitions"
    )]
    #[test_case(
        &json!({
            "$ref": "#/$defs/a",
            "$defs": {"a": {"$ref": "#/$defs/b"}, "b": {"$ref": "#/$defs/c"}, "c": {"$ref": "#/$defs/a"}}
        });
        "three definitions"
    )]
    // Without `$id` on `target` its `$ref` leads to itself, not to the inner `target`
    #[test_case(
        &json!({
            "$id": "https://example.com/outer",
            "$ref": "#/$defs/target",
            "$defs": {"target": {
                "$ref": "#/$defs/target",
                "$defs": {"target": {"type": "integer"}}
            }}
        });
        "definition with a definition of the same name"
    )]
    fn reference_cycle_accepts_everything(schema: &Value) {
        for instance in [
            json!(42),
            json!("text"),
            json!(null),
            json!({"nested": [1, 2, 3]}),
        ] {
            tests_util::is_valid(schema, &instance);
        }
    }

    #[test]
    fn test_missing_file() {
        let schema = json!({"$ref": "./virtualNetwork.json"});
        let error = crate::validator_for(&schema).expect_err("Should fail");
        assert_eq!(
            error.to_string(),
            "Resource './virtualNetwork.json' is not present in a registry and retrieving it failed: No base URI is available"
        );
    }

    #[test_case("http://json-schema.org/draft-04/schema#", "$ref"; "draft 4")]
    #[test_case("http://json-schema.org/draft-06/schema#", "$ref"; "draft 6")]
    #[test_case("http://json-schema.org/draft-07/schema#", "$ref"; "draft 7")]
    #[test_case("https://json-schema.org/draft/2019-09/schema", "$ref"; "draft 2019 09")]
    #[test_case("https://json-schema.org/draft/2019-09/schema", "$recursiveRef"; "recursive ref")]
    #[test_case("https://json-schema.org/draft/2020-12/schema", "$ref"; "draft 2020 12")]
    #[test_case("https://json-schema.org/draft/2020-12/schema", "$dynamicRef"; "dynamic ref")]
    fn empty_reference_names_the_document(meta_schema: &str, keyword: &str) {
        let schema = json!({
            "$schema": meta_schema,
            "type": "object",
            "properties": {"child": {keyword: ""}}
        });
        let validator = crate::validator_for(&schema).expect("schema builds");
        assert!(validator.is_valid(&json!({"child": {"child": {}}})));
        let instance = json!({"child": {"child": 1}});
        assert!(!validator.is_valid(&instance));
        let error = validator.validate(&instance).expect_err("rejected");
        assert_eq!(error.to_string(), r#"1 is not of type "object""#);
        assert_eq!(error.instance_path().as_str(), "/child/child");
        assert_eq!(error.schema_path().as_str(), "/type");
        assert_eq!(
            error.evaluation_path().as_str(),
            format!("/properties/child/{keyword}/properties/child/{keyword}/type")
        );
    }

    #[test_case(
        &json!({
            "required": ["child"],
            "properties": {
                "child": {
                    "$id": "http://example.com/child",
                    "properties": {"child": {"$ref": ""}, "name": {"type": "string"}}
                }
            }
        }),
        &json!({"child": {"child": {"name": "a"}}}),
        &json!({"child": {"child": {"name": 1}}});
        "empty reference in an embedded resource"
    )]
    #[test_case(
        &json!({
            "$id": "urn:example:root",
            "properties": {"child": {"$ref": ""}, "name": {"type": "string"}}
        }),
        &json!({"child": {"name": "a"}}),
        &json!({"child": {"name": 1}});
        "empty reference in a URN"
    )]
    #[test_case(
        &json!({"properties": {"child": {"$ref": "", "required": ["name"]}}}),
        &json!({"child": {"name": 1}}),
        &json!({"child": {"name": 1, "child": {}}});
        "empty reference beside other keywords"
    )]
    #[test_case(
        &json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "properties": {
                "child": {"$ref": "", "required": ["name"]},
                "name": {"type": "string"}
            }
        }),
        &json!({"child": {}}),
        &json!({"child": {"name": 1}});
        "empty reference beside ignored keywords"
    )]
    #[test_case(
        &json!({
            "$ref": "#/$defs/node",
            "$defs": {"node": {
                "type": "object",
                "properties": {"value": {"type": "integer"}, "next": {"$ref": "#/$defs/node"}}
            }}
        }),
        &json!({"value": 1, "next": {"value": 2, "next": {"value": 3}}}),
        &json!({"value": 1, "next": {"value": "bad"}});
        "cycle over nested values"
    )]
    #[test_case(
        &json!({
            "$id": "/root",
            "$ref": "#/foo",
            "foo": {"$id": "#/foo", "$ref": "#/bar"},
            "bar": {"$id": "#/bar", "type": "integer"}
        }),
        &json!(2),
        &json!("a");
        "relative base URI"
    )]
    // A `$ref` in a subschema with `$id` stays in that subschema, where the outer document has a
    // target of the same name
    #[test_case(
        &json!({
            "$id": "https://example.com/outer",
            "$ref": "#/$defs/target",
            "$defs": {"target": {
                "$id": "https://example.com/inner",
                "$ref": "https://example.com/inner#/$defs/target",
                "$defs": {"target": {"type": "integer"}}
            }}
        }),
        &json!(1),
        &json!("text");
        "absolute pointer below another id"
    )]
    #[test_case(
        &json!({
            "$id": "https://example.com/first",
            "$ref": "#/$defs/target",
            "$defs": {"target": {
                "$id": "https://example.com/second",
                "$ref": "#/$defs/target",
                "$defs": {"target": {
                    "$id": "https://example.com/third",
                    "$ref": "#/$defs/target",
                    "$defs": {"target": {"type": "integer"}}
                }}
            }}
        }),
        &json!(1),
        &json!("text");
        "pointer below two other ids"
    )]
    #[test_case(
        &json!({
            "$id": "https://example.com/outer",
            "$ref": "#/$defs/wrapper",
            "$defs": {
                "wrapper": {
                    "$id": "https://example.com/inner",
                    "$ref": "#target",
                    "$defs": {"target": {"$anchor": "target", "type": "integer"}}
                },
                "decoy": {"$anchor": "target", "type": "string"}
            }
        }),
        &json!(1),
        &json!("text");
        "anchor below another id"
    )]
    fn reference_validates(schema: &Value, valid: &Value, invalid: &Value) {
        tests_util::is_valid(schema, valid);
        tests_util::is_not_valid(schema, invalid);
    }

    fn document_with_schemas_outside_keywords() -> Value {
        json!({
            "x-direct": {"schema": {"$ref": "ext.yaml#/components/schemas/c3"}},
            "x-chained": {"schema": {"$ref": "#/x-direct/schema"}}
        })
    }

    // A `$ref` into a resource the registry holds, to a location no keyword leads to, reaches
    // the references nested under its target
    #[test_case("file:///doc.yaml#/x-direct/schema"; "external reference")]
    #[test_case("file:///doc.yaml#/x-chained/schema"; "local reference to an external one")]
    fn test_ref_into_registry_resource_outside_keywords(reference: &str) {
        let registry = Registry::new()
            .add("file:///doc.yaml", document_with_schemas_outside_keywords())
            .expect("Should accept the resource")
            .prepare()
            .expect("Should create registry");

        let validator = crate::options()
            .with_registry(&registry)
            .with_retriever(Documents(external_document()))
            .build(&json!({"$ref": reference}))
            .expect("Failed to build validator - external resource was not discovered");

        assert!(validator.is_valid(&json!(42)));
        assert!(!validator.is_valid(&json!("string")));
    }

    // The same reference between two resources added to one registry
    #[test_case("doc.yaml#/x-direct/schema"; "external reference")]
    #[test_case("doc.yaml#/x-chained/schema"; "local reference to an external one")]
    fn test_ref_between_registry_resources_outside_keywords(reference: &str) {
        let registry = Registry::new()
            .retriever(Documents(external_document()))
            .add("file:///doc.yaml", document_with_schemas_outside_keywords())
            .expect("Should accept the resource")
            .add("file:///root.yaml", json!({"$ref": reference}))
            .expect("Should accept the resource")
            .prepare()
            .expect("Failed to prepare registry - external resource was not discovered");

        let validator = crate::options()
            .with_registry(&registry)
            .build(&json!({"$ref": "file:///root.yaml"}))
            .expect("Should build validator");

        assert!(validator.is_valid(&json!(42)));
        assert!(!validator.is_valid(&json!("string")));
    }

    #[test_case(
        &json!({"child": {"v": 1}}),
        None;
        "target relative ref accepts integer"
    )]
    #[test_case(
        &json!({"child": {"v": "x"}}),
        Some((
            "\"x\" is not of type \"integer\"",
            "/$defs/leaf/properties/v/type",
            "https://example.com/root.json#/$defs/leaf/properties/v/type",
        ));
        "target relative ref rejects string"
    )]
    #[test_case(
        &json!({"child": "str"}),
        None;
        "target permits non-object"
    )]
    fn cross_document_dynamic_ref_uses_target_base(
        instance: &Value,
        expected_error: Option<(&str, &str, &str)>,
    ) {
        let tree = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/tree.json",
            "$dynamicAnchor": "node",
            "type": "object",
            "properties": {"child": {"$dynamicRef": "#node"}},
            "$defs": {"leaf": {"type": "string"}}
        });
        let root = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root.json",
            "$ref": "tree.json",
            "$defs": {
                "node": {"$dynamicAnchor": "node", "$ref": "#/$defs/leaf"},
                "leaf": {"properties": {"v": {"type": "integer"}}}
            }
        });
        let registry = crate::Registry::new()
            .add("https://example.com/tree.json", &tree)
            .expect("Invalid resource")
            .prepare()
            .expect("Invalid registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build(&root)
            .expect("Invalid schema");

        assert_eq!(validator.is_valid(instance), expected_error.is_none());
        let result = validator.validate(instance);
        match expected_error {
            Some((message, schema_path, absolute_keyword_location)) => {
                let error = result.expect_err("Should fail");
                assert_eq!(error.to_string(), message);
                assert_eq!(error.schema_path().as_str(), schema_path);
                assert_eq!(
                    error
                        .absolute_keyword_location()
                        .expect("Absolute keyword location")
                        .as_str(),
                    absolute_keyword_location
                );
            }
            None => assert!(result.is_ok()),
        }
    }

    // A registered resource's `$id` is the base for its references, however the resource is reached
    #[test_case("child.json", json!({"$id": "nested/child.json", "$ref": "../leaf.json"}); "relative id")]
    #[test_case("child.json", json!({"$id": "file:///schemas/nested/child.json", "$ref": "../leaf.json"}); "absolute id")]
    #[test_case("child.json#/$defs/name", json!({"$id": "nested/child.json", "$defs": {"name": {"$ref": "../leaf.json"}}}); "pointer")]
    #[test_case("child.json#name", json!({"$id": "nested/child.json", "$defs": {"name": {"$anchor": "name", "$ref": "../leaf.json"}}}); "anchor")]
    #[test_case("nested/child.json", json!({"$id": "nested/child.json", "$ref": "../leaf.json"}); "reached by id")]
    fn registered_resource_id_is_reference_base(reference: &str, child: Value) {
        let registry = crate::Registry::new()
            .add("file:///schemas/child.json", child)
            .expect("Invalid resource")
            .add("file:///schemas/leaf.json", json!({"type": "string"}))
            .expect("Invalid resource")
            .prepare()
            .expect("Invalid registry");
        let validator = crate::options()
            .with_base_uri("file:///schemas/root.json")
            .with_registry(&registry)
            .build(&json!({"properties": {"name": {"$ref": reference}}}))
            .expect("Invalid schema");

        assert!(validator.is_valid(&json!({"name": "hello"})));
        assert!(!validator.is_valid(&json!({"name": 1})));
    }

    #[test_case(
        "age", "positiveInt",
        json!({"type": "integer", "minimum": 0}),
        json!(-5),
        "minimum"
        ; "minimum"
    )]
    #[test_case(
        "email", "emailPattern",
        json!({"type": "string", "pattern": "^.+@.+$"}),
        json!("not-an-email"),
        "pattern"
        ; "pattern"
    )]
    #[test_case(
        "user", "userType",
        json!({"type": "object", "required": ["name"]}),
        json!({}),
        "required"
        ; "required"
    )]
    #[test_case(
        "status", "statusEnum",
        json!({"enum": ["active", "inactive"]}),
        json!("unknown"),
        "enum"
        ; "enum_keyword"
    )]
    #[test_case(
        "version", "versionConst",
        json!({"const": "1.0"}),
        json!("2.0"),
        "const"
        ; "const_keyword"
    )]
    #[test_case(
        "code", "shortString",
        json!({"type": "string", "maxLength": 3}),
        json!("toolong"),
        "maxLength"
        ; "maxLength"
    )]
    #[test_case(
        "tags", "uniqueArray",
        json!({"type": "array", "uniqueItems": true}),
        json!(["a", "b", "a"]),
        "uniqueItems"
        ; "uniqueItems"
    )]
    #[allow(clippy::needless_pass_by_value)]
    fn evaluation_path_ref_keyword(
        prop: &str,
        def_name: &str,
        definition: Value,
        instance_value: Value,
        expected_keyword: &str,
    ) {
        let schema = json!({
            "properties": {
                (prop): {"$ref": format!("#/$defs/{def_name}")}
            },
            "$defs": {
                (def_name): definition
            }
        });
        let instance = json!({ (prop): instance_value });
        let validator = crate::validator_for(&schema).expect("Invalid schema");
        let error = validator.validate(&instance).expect_err("Should fail");

        assert_eq!(
            error.evaluation_path().as_str(),
            format!("/properties/{prop}/$ref/{expected_keyword}")
        );
    }

    // A named target reports the same `schema_path` as a JSON Pointer to it
    #[test_case(
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"model": {"$anchor": "model", "properties": {"name": {"type": "string"}}}},
            "properties": {"named": {"$ref": "#model"}, "pointer": {"$ref": "#/$defs/model"}}
        }),
        "/$defs/model/properties/name/type";
        "draft2020 anchor"
    )]
    #[test_case(
        &json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$defs": {"model": {"$anchor": "model", "properties": {"name": {"type": "string"}}}},
            "properties": {"named": {"$ref": "#model"}, "pointer": {"$ref": "#/$defs/model"}}
        }),
        "/$defs/model/properties/name/type";
        "draft2019 anchor"
    )]
    #[test_case(
        &json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "definitions": {"model": {"$id": "#model", "properties": {"name": {"type": "string"}}}},
            "properties": {"named": {"$ref": "#model"}, "pointer": {"$ref": "#/definitions/model"}}
        }),
        "/definitions/model/properties/name/type";
        "draft7 fragment id"
    )]
    #[test_case(
        &json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "definitions": {"model": {"id": "#model", "properties": {"name": {"type": "string"}}}},
            "properties": {"named": {"$ref": "#model"}, "pointer": {"$ref": "#/definitions/model"}}
        }),
        "/definitions/model/properties/name/type";
        "draft4 fragment id"
    )]
    #[test_case(
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"model": {"$dynamicAnchor": "model", "properties": {"name": {"type": "string"}}}},
            "properties": {"named": {"$dynamicRef": "#model"}, "pointer": {"$ref": "#/$defs/model"}}
        }),
        "/$defs/model/properties/name/type";
        "draft2020 dynamic anchor"
    )]
    #[test_case(
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root.json",
            "$defs": {
                "inner": {
                    "$id": "inner.json",
                    "$defs": {"model": {"$anchor": "model", "properties": {"name": {"type": "string"}}}}
                }
            },
            "properties": {"named": {"$ref": "inner.json#model"}, "pointer": {"$ref": "inner.json#/$defs/model"}}
        }),
        "/$defs/model/properties/name/type";
        "anchor in embedded resource"
    )]
    fn schema_path_of_named_target(schema: &Value, expected: &str) {
        let validator = crate::validator_for(schema).expect("Invalid schema");
        for property in ["named", "pointer"] {
            let instance = json!({property: {"name": 42}});
            let error = validator.validate(&instance).expect_err("Should fail");
            assert_eq!(error.schema_path().as_str(), expected, "{property}");
            let errors: Vec<_> = validator
                .iter_errors(&instance)
                .map(|error| error.schema_path().to_string())
                .collect();
            assert_eq!(errors, vec![expected.to_string()], "{property}");
        }
    }

    /// A fragment-only JSON Pointer `$ref` written inside an `$id`-bearing subresource must
    /// resolve within that subresource, even when its pointer coincides with the pointer that
    /// reached the subresource from the enclosing document.
    #[test_case("https://json-schema.org/draft/2020-12/schema", "$defs" ; "draft 2020-12")]
    #[test_case("https://json-schema.org/draft/2019-09/schema", "$defs" ; "draft 2019-09")]
    #[test_case("http://json-schema.org/draft-07/schema#", "definitions" ; "draft 7")]
    #[test_case("http://json-schema.org/draft-06/schema#", "definitions" ; "draft 6")]
    #[test_case("http://json-schema.org/draft-04/schema#", "definitions" ; "draft 4")]
    fn pointer_ref_inside_nested_id_resolves_in_that_resource(meta: &str, defs: &str) {
        // The inner `$ref` shadows the outer definition name. Reached through `properties` so
        // the shape is also expressible on drafts where `$ref` suppresses its siblings.
        let schema = json!({
            "$schema": meta,
            "id": "https://example.com/outer",
            "$id": "https://example.com/outer",
            "properties": {"value": {"$ref": format!("#/{defs}/wrapper")}},
            defs: {
                "target": {"type": "string"},
                "wrapper": {
                    "id": "https://example.com/inner",
                    "$id": "https://example.com/inner",
                    "allOf": [{"$ref": format!("#/{defs}/target")}],
                    defs: {"target": {"type": "integer"}}
                }
            }
        });
        let validator = crate::validator_for(&schema).expect("Invalid schema");
        assert!(validator.is_valid(&json!({"value": 1})));
        assert!(!validator.is_valid(&json!({"value": "text"})));
    }

    /// The same shape with the `$ref` directly on the subresource: it is not a self-reference.
    #[test_case("https://json-schema.org/draft/2020-12/schema" ; "draft 2020-12")]
    #[test_case("https://json-schema.org/draft/2019-09/schema" ; "draft 2019-09")]
    fn shadowed_pointer_ref_on_nested_id_root_is_not_a_self_reference(meta: &str) {
        let schema = json!({
            "$schema": meta,
            "$id": "https://example.com/outer",
            "$ref": "#/$defs/target",
            "$defs": {
                "target": {
                    "$id": "https://example.com/inner",
                    "$ref": "#/$defs/target",
                    "$defs": {"target": {"type": "integer"}}
                }
            }
        });
        let validator = crate::validator_for(&schema).expect("Invalid schema");
        assert!(validator.is_valid(&json!(1)));
        assert!(!validator.is_valid(&json!("text")));
        assert!(!validator.is_valid(&json!({})));
    }

    /// The same shape reached through a `Registry` rather than inline, which enters resolution
    /// by a different path.
    #[test]
    fn shadowed_pointer_ref_inside_nested_id_via_registry() {
        let registry = referencing::Registry::new()
            .add(
                "https://example.com/outer",
                referencing::Resource::from_contents(json!({
                    "$id": "https://example.com/outer",
                    "$ref": "#/$defs/target",
                    "$defs": {
                        "target": {
                            "$id": "https://example.com/inner",
                            "$ref": "#/$defs/target",
                            "$defs": {"target": {"type": "integer"}}
                        }
                    }
                })),
            )
            .expect("Invalid resource")
            .prepare()
            .expect("Invalid registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build(&json!({"$ref": "https://example.com/outer"}))
            .expect("Invalid schema");
        assert!(validator.is_valid(&json!(1)));
        assert!(!validator.is_valid(&json!("text")));
    }

    // Before Draft 2019-09 `$ref` overrides the identifier beside it, so `integer` has the anchor
    #[test_case("http://json-schema.org/draft-04/schema#", "id"; "draft 4")]
    #[test_case("http://json-schema.org/draft-06/schema#", "$id"; "draft 6")]
    #[test_case("http://json-schema.org/draft-07/schema#", "$id"; "draft 7")]
    fn anchor_beside_ref_gives_way_to_the_same_name_elsewhere(meta_schema: &str, id: &str) {
        let schema = json!({
            "$schema": meta_schema,
            "allOf": [{"$ref": "#name"}],
            "definitions": {
                "integer": {id: "#name", "type": "integer"},
                "another": {id: "#name", "$ref": "#/definitions/string"},
                "reference": {id: "#name", "$ref": "#/definitions/string"},
                "string": {"type": "string"}
            }
        });
        tests_util::is_valid(&schema, &json!(1));
        tests_util::is_not_valid(&schema, &json!("a"));

        // The same document in a registry that owns it, with the overridden anchor at its root too
        let mut remote = schema.clone();
        let object = remote.as_object_mut().expect("Schema is an object");
        object.remove("allOf");
        object.insert(id.to_owned(), json!("#name"));
        object.insert("$ref".to_owned(), json!("#/definitions/string"));
        let registry = Registry::new()
            .add("https://example.com/remote", remote)
            .expect("Invalid URI")
            .prepare()
            .expect("Registry should prepare");
        let root = json!({"$schema": meta_schema, "$ref": "https://example.com/remote#name"});
        let validator = crate::options()
            .with_registry(&registry)
            .build(&root)
            .expect("Validator should build");
        assert!(validator.is_valid(&json!(1)));
        assert!(!validator.is_valid(&json!("a")));
    }

    #[test_case(crate::Draft::Draft4, "id"; "draft4")]
    #[test_case(crate::Draft::Draft6, "$id"; "draft6")]
    #[test_case(crate::Draft::Draft7, "$id"; "draft7")]
    fn distinct_fragment_ids_keep_distinct_cached_targets(draft: crate::Draft, id: &str) {
        let schema = json!({
            id: "https://example.com/model.json",
            "type": "object",
            "definitions": {
                "directive": {id: "#directive", "$ref": "#/definitions/text"},
                "model": {
                    id: "#model",
                    "type": "object",
                    "properties": {"name": {"$ref": "#/definitions/text"}},
                    "required": ["name"]
                },
                "text": {"type": "string"}
            },
            "properties": {
                "$schema": {"$ref": "#directive"},
                "alias": {"$ref": "#/definitions/model"},
                "model": {"$ref": "#model"}
            },
            "required": ["model"]
        });
        let validator = crate::options()
            .with_draft(draft)
            .build(&schema)
            .expect("Valid fragment-ID schema");
        for instance in [
            json!({"model": {"name": "actual model"}}),
            json!({"$schema": "a reference", "model": {"name": "actual model"}}),
            json!({"alias": {"name": "same target"}, "model": {"name": "actual model"}}),
        ] {
            tests_util::is_valid_with(&validator, &instance);
        }
        for instance in [
            json!({"model": "not a model object"}),
            json!({"model": {"name": 42}}),
            json!({"model": {}}),
            json!({"$schema": {}, "model": {"name": "actual model"}}),
            json!({"alias": {"name": 42}, "model": {"name": "actual model"}}),
        ] {
            tests_util::is_not_valid_with(&validator, &instance);
        }
    }

    #[test_case(crate::Draft::Draft4, "id", "id", "#", "definitions"; "draft4")]
    #[test_case(crate::Draft::Draft6, "$id", "$id", "#", "definitions"; "draft6")]
    #[test_case(crate::Draft::Draft7, "$id", "$id", "#", "definitions"; "draft7")]
    #[test_case(crate::Draft::Draft201909, "$id", "$anchor", "", "$defs"; "draft2019")]
    #[test_case(crate::Draft::Draft202012, "$id", "$anchor", "", "$defs"; "draft2020")]
    fn distinct_recursive_anchors_keep_their_own_children(
        draft: crate::Draft,
        id: &str,
        anchor: &str,
        prefix: &str,
        definitions: &str,
    ) {
        let schema = json!({
            id: "https://example.com/recursive.json",
            "type": "object",
            definitions: {
                "left": {
                    anchor: format!("{prefix}left"),
                    "type": "object",
                    "properties": {
                        "tag": {"enum": ["left"]},
                        "next": {"$ref": "#right"}
                    },
                    "required": ["tag"],
                    "additionalProperties": false
                },
                "right": {
                    anchor: format!("{prefix}right"),
                    "type": "object",
                    "properties": {
                        "tag": {"enum": ["right"]},
                        "next": {"$ref": "#left"}
                    },
                    "required": ["tag"],
                    "additionalProperties": false
                }
            },
            "properties": {
                "left": {"$ref": "#left"},
                "right": {"$ref": "#right"},
                "viaPointer": {"$ref": format!("#/{definitions}/left")}
            }
        });
        let validator = crate::options()
            .with_draft(draft)
            .build(&schema)
            .expect("Valid recursive anchor schema");
        for instance in [
            json!({"left": {"tag": "left"}, "right": {"tag": "right"}}),
            json!({"left": {"tag": "left", "next": {"tag": "right", "next": {"tag": "left"}}}}),
            json!({"viaPointer": {"tag": "left", "next": {"tag": "right"}}}),
        ] {
            tests_util::is_valid_with(&validator, &instance);
        }
        for instance in [
            json!({"left": {"tag": "right"}}),
            json!({"right": {"tag": "left"}}),
            json!({"left": {"tag": "left", "next": {"tag": "left"}}}),
            json!({"right": {"tag": "right", "next": {"tag": "right"}}}),
            json!({"viaPointer": {"tag": "right"}}),
            json!({"viaPointer": {"tag": "left", "next": {"tag": "left"}}}),
        ] {
            tests_util::is_not_valid_with(&validator, &instance);
        }
    }

    fn dynamic_anchor_via_pointer(entry: &str) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            "$defs": {
                "sub": {
                    "$id": "sub",
                    "$defs": {
                        "bind": {"$dynamicAnchor": "T", "type": "number"},
                        "middle": {"$ref": "https://example.com/shared"}
                    }
                },
                "shared": {
                    "$id": "shared",
                    "$defs": {"fallback": {"$dynamicAnchor": "T", "type": "string"}},
                    "items": {"$dynamicRef": "#T"}
                }
            },
            "properties": {
                entry: {"$ref": "sub#/$defs/middle"},
                "b": {"$ref": "shared"}
            }
        })
    }

    fn dynamic_anchor_beside_stray_id(entry: &str) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            "$defs": {
                "holder": {
                    "$id": "holder",
                    "$defs": {
                        "bind": {"id": "stray", "$dynamicAnchor": "T", "type": "number"},
                        "use": {"$ref": "https://example.com/shared"}
                    }
                },
                "shared": {
                    "$id": "shared",
                    "$defs": {"fallback": {"$dynamicAnchor": "T", "type": "string"}},
                    "items": {"$dynamicRef": "#T"}
                }
            },
            "properties": {
                entry: {"$ref": "holder#/$defs/use"},
                "b": {"$ref": "shared"}
            }
        })
    }

    fn recursive_anchor_via_pointer(entry: &str) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$id": "https://example.com/root",
            "$defs": {
                "sub": {
                    "$id": "sub",
                    "$recursiveAnchor": true,
                    "type": "number",
                    "$defs": {"middle": {"$ref": "https://example.com/shared"}}
                },
                "shared": {
                    "$id": "shared",
                    "$recursiveAnchor": true,
                    "anyOf": [
                        {"type": "string"},
                        {"type": "array", "items": {"$recursiveRef": "#"}}
                    ]
                }
            },
            "properties": {
                entry: {"$ref": "sub#/$defs/middle"},
                "b": {"$ref": "shared"}
            }
        })
    }

    #[test_case(dynamic_anchor_via_pointer, "a" ; "dynamic anchor, entry compiled first")]
    #[test_case(dynamic_anchor_via_pointer, "z" ; "dynamic anchor, entry compiled last")]
    #[test_case(dynamic_anchor_beside_stray_id, "a" ; "stray id, entry compiled first")]
    #[test_case(dynamic_anchor_beside_stray_id, "z" ; "stray id, entry compiled last")]
    #[test_case(recursive_anchor_via_pointer, "a" ; "recursive anchor, entry compiled first")]
    #[test_case(recursive_anchor_via_pointer, "z" ; "recursive anchor, entry compiled last")]
    fn anchor_binding_does_not_depend_on_property_order(schema: fn(&str) -> Value, entry: &str) {
        let validator = crate::validator_for(&schema(entry)).expect("Invalid schema");
        let results: Vec<bool> = [
            json!({entry: [1]}),
            json!({entry: ["s"]}),
            json!({"b": [1]}),
            json!({"b": ["s"]}),
        ]
        .iter()
        .map(|instance| validator.is_valid(instance))
        .collect();
        assert_eq!(results, vec![true, false, false, true]);
    }

    // Dynamic scope `a` -> `b` -> `c`: `a` accepts booleans, `b` strings, `c` integers, so the value
    // under `x` shows where the `$recursiveRef` in `c` lands.
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/a", "$recursiveAnchor": true, "anyOf": [{"type": "boolean"}, {"$ref": "b"}], "$defs": {"b": {"$id": "https://example.com/b", "anyOf": [{"type": "string"}, {"$ref": "c"}]}, "c": {"$id": "https://example.com/c", "$recursiveAnchor": true, "anyOf": [{"type": "integer"}, {"type": "object", "additionalProperties": {"$recursiveRef": "#"}}]}}}),
        &[true, true, true, true, false];
        "middle without the anchor, references"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/a", "$recursiveAnchor": true, "anyOf": [{"type": "boolean"}, {"$id": "https://example.com/b", "$recursiveAnchor": false, "anyOf": [{"type": "string"}, {"$id": "https://example.com/c", "$recursiveAnchor": true, "anyOf": [{"type": "integer"}, {"type": "object", "additionalProperties": {"$recursiveRef": "#"}}]}]}]}),
        &[true, true, true, true, false];
        "middle with the anchor false, inline"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/a", "$recursiveAnchor": true, "anyOf": [{"type": "boolean"}, {"$ref": "b"}], "$defs": {"b": {"$id": "https://example.com/b", "$recursiveAnchor": false, "anyOf": [{"type": "string"}, {"$id": "https://example.com/c", "$recursiveAnchor": true, "anyOf": [{"type": "integer"}, {"type": "object", "additionalProperties": {"$recursiveRef": "#"}}]}]}}}),
        &[true, true, true, true, false];
        "middle with the anchor false, reference then inline"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/a", "$recursiveAnchor": true, "anyOf": [{"type": "boolean"}, {"$id": "https://example.com/b", "anyOf": [{"type": "string"}, {"$ref": "c"}], "$defs": {"c": {"$id": "https://example.com/c", "$recursiveAnchor": true, "anyOf": [{"type": "integer"}, {"type": "object", "additionalProperties": {"$recursiveRef": "#"}}]}}}]}),
        &[true, true, true, true, false];
        "middle without the anchor, inline then reference"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/a", "$recursiveAnchor": true, "anyOf": [{"type": "boolean"}, {"$ref": "b"}], "$defs": {"b": {"$id": "https://example.com/b", "anyOf": [{"type": "string"}, {"$ref": "c"}]}, "c": {"$id": "https://example.com/c", "anyOf": [{"type": "integer"}, {"type": "object", "additionalProperties": {"$recursiveRef": "#"}}]}}}),
        &[false, false, true, false, false];
        "target without the anchor"
    )]
    fn recursive_reference_lands_on_outermost_anchored_resource(schema: &Value, expected: &[bool]) {
        let validator = crate::validator_for(schema).expect("Invalid schema");
        let results: Vec<bool> = [
            json!({"x": true}),
            json!({"x": "s"}),
            json!({"x": 1}),
            json!({"x": {"y": true}}),
            json!({"x": []}),
        ]
        .iter()
        .map(|instance| validator.is_valid(instance))
        .collect();
        assert_eq!(results, expected);
    }

    // Scope `a` -> `b` -> `c`: only `a` evaluates `y` and the first item, so `unevaluated*` beside
    // the `$recursiveRef` in `c` accepts them only when it lands on `a`.
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/a", "$recursiveAnchor": true, "properties": {"y": true}, "$ref": "b", "$defs": {"b": {"$id": "https://example.com/b", "$ref": "c"}, "c": {"$id": "https://example.com/c", "$recursiveAnchor": true, "properties": {"x": {"$recursiveRef": "#", "unevaluatedProperties": false}}}}}),
        &json!({"x": {"y": 1}}),
        &json!({"x": {"z": 1}});
        "unevaluatedProperties"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/a", "$recursiveAnchor": true, "items": [true], "$ref": "b", "$defs": {"b": {"$id": "https://example.com/b", "$ref": "c"}, "c": {"$id": "https://example.com/c", "$recursiveAnchor": true, "properties": {"x": {"$recursiveRef": "#", "unevaluatedItems": false}}}}}),
        &json!({"x": [1]}),
        &json!({"x": [1, 2]});
        "unevaluatedItems"
    )]
    fn recursive_reference_past_unanchored_resource_evaluates_outermost(
        schema: &Value,
        valid: &Value,
        invalid: &Value,
    ) {
        let validator = crate::validator_for(schema).expect("Invalid schema");
        assert_eq!(
            [validator.is_valid(valid), validator.is_valid(invalid)],
            [true, false]
        );
    }

    // One `c` reached from `a` directly and through `b`, which has no `$recursiveAnchor`; `a`
    // accepts booleans and objects only.
    fn recursive_target_shared_by_two_scopes(through_middle: &str) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$id": "https://example.com/a",
            "$recursiveAnchor": true,
            "anyOf": [
                {"type": "boolean"},
                {
                    "type": "object",
                    "properties": {through_middle: {"$ref": "b"}, "m": {"$ref": "c"}},
                    "additionalProperties": false
                }
            ],
            "$defs": {
                "b": {"$id": "https://example.com/b", "anyOf": [{"type": "string"}, {"$ref": "c"}]},
                "c": {
                    "$id": "https://example.com/c",
                    "$recursiveAnchor": true,
                    "anyOf": [
                        {"type": "integer"},
                        {"type": "object", "additionalProperties": {"$recursiveRef": "#"}}
                    ]
                }
            }
        })
    }

    #[test_case("a" ; "through the middle compiled first")]
    #[test_case("z" ; "through the middle compiled last")]
    fn recursive_target_shared_by_two_scopes_lands_on_outermost_anchored_resource(
        through_middle: &str,
    ) {
        let validator =
            crate::validator_for(&recursive_target_shared_by_two_scopes(through_middle))
                .expect("Invalid schema");
        let results: Vec<bool> = [
            json!({"m": {"x": true}}),
            json!({"m": {"x": 1}}),
            json!({through_middle: {"x": true}}),
            json!({through_middle: {"x": 1}}),
        ]
        .iter()
        .map(|instance| validator.is_valid(instance))
        .collect();
        assert_eq!(results, vec![true, false, true, false]);
    }

    // `inner` is the resource every reference names; `outer` is the outermost `item` in scope
    fn same_name_dynamic_anchors(root: &Value) -> Value {
        let mut schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            "$defs": {
                "outer": {"$dynamicAnchor": "item", "type": "null"},
                "inner": {"$id": "inner", "$dynamicAnchor": "item", "type": "string"}
            }
        });
        let keywords = schema.as_object_mut().expect("An object");
        keywords.extend(root.as_object().expect("An object").clone());
        schema
    }

    #[test_case(&json!({"$ref": "inner#item"}), &json!("a"), &json!(null); "ref is static")]
    #[test_case(&json!({"$dynamicRef": "inner#item"}), &json!(null), &json!("a"); "dynamic ref follows the scope")]
    #[test_case(
        &json!({"allOf": [
            {"properties": {"static": {"$ref": "inner#item"}}},
            {"properties": {"dynamic": {"$dynamicRef": "inner#item"}}}
        ]}),
        &json!({"static": "a", "dynamic": null}),
        &json!({"static": null});
        "ref before dynamic ref, static side"
    )]
    #[test_case(
        &json!({"allOf": [
            {"properties": {"static": {"$ref": "inner#item"}}},
            {"properties": {"dynamic": {"$dynamicRef": "inner#item"}}}
        ]}),
        &json!({"static": "a", "dynamic": null}),
        &json!({"dynamic": "a"});
        "ref before dynamic ref, dynamic side"
    )]
    #[test_case(
        &json!({"allOf": [
            {"properties": {"dynamic": {"$dynamicRef": "inner#item"}}},
            {"properties": {"static": {"$ref": "inner#item"}}}
        ]}),
        &json!({"static": "a", "dynamic": null}),
        &json!({"static": null});
        "dynamic ref before ref, static side"
    )]
    #[test_case(
        &json!({"allOf": [
            {"properties": {"dynamic": {"$dynamicRef": "inner#item"}}},
            {"properties": {"static": {"$ref": "inner#item"}}}
        ]}),
        &json!({"static": "a", "dynamic": null}),
        &json!({"dynamic": "a"});
        "dynamic ref before ref, dynamic side"
    )]
    fn ref_to_dynamic_anchor_ignores_dynamic_scope(root: &Value, valid: &Value, invalid: &Value) {
        let schema = same_name_dynamic_anchors(root);
        tests_util::is_valid(&schema, valid);
        tests_util::is_not_valid(&schema, invalid);
    }

    fn tree_with_directory_id(definitions: &Value) -> Value {
        json!({
            "$id": "tree/",
            "$anchor": "named",
            "$dynamicAnchor": "node",
            "properties": {
                "next": {"$dynamicRef": "#node"},
                "value": {"$ref": "#/$defs/value"}
            },
            "$defs": definitions
        })
    }

    // `tree/` resolved against itself gives another URI.
    #[test_case(
        &json!({"$ref": "#/$defs/tree", "$defs": {"tree": tree_with_directory_id(&json!({"value": {"type": "integer"}}))}});
        "dynamic anchor found in the scope"
    )]
    #[test_case(
        &json!({"$dynamicRef": "tree/#node", "$defs": {"tree": tree_with_directory_id(&json!({"value": {"type": "integer"}}))}});
        "dynamic anchor found outside the scope"
    )]
    #[test_case(
        &json!({"$ref": "tree/#named", "$defs": {"tree": tree_with_directory_id(&json!({"value": {"type": "integer"}}))}});
        "anchor"
    )]
    #[test_case(
        &json!({"$ref": "tree/", "$defs": {"tree": tree_with_directory_id(&json!({
            "value": {"type": "integer"},
            "again": {"$id": "tree/", "$defs": {"value": {"type": "string"}}}
        }))}});
        "resource below with the same id"
    )]
    #[test_case(
        &json!({"$ref": "tree/", "$defs": {
            "tree": tree_with_directory_id(&json!({"value": {"type": "integer"}, "again": {"$id": "tree/", "$dynamicAnchor": "node"}}))
        }});
        "resource below with the same id and dynamic anchor"
    )]
    #[test_case(
        &json!({"$ref": "tree/", "$defs": {"tree": {
            "$id": "tree/",
            "$ref": "#node",
            "$defs": {
                "node": {
                    "$dynamicAnchor": "node",
                    "properties": {
                        "next": {"$dynamicRef": "#node"},
                        "value": {"$ref": "#/$defs/value"}
                    }
                },
                "value": {"type": "integer"}
            }
        }}});
        "target without an id"
    )]
    #[test_case(
        &json!({"$ref": "outer/", "$defs": {"outer": {
            "$id": "outer/",
            "$dynamicRef": "tree/#node",
            "$defs": {"tree": tree_with_directory_id(&json!({"value": {"type": "integer"}}))}
        }}});
        "dynamic anchor in a nested resource"
    )]
    #[test_case(
        &json!({"$ref": "outer/", "$defs": {
            "outer": {
                "$id": "outer/",
                "$dynamicAnchor": "node",
                "$ref": "/tree/",
                "properties": {"value": {"$ref": "#/$defs/value"}},
                "$defs": {"value": {"type": "integer"}}
            },
            "tree": tree_with_directory_id(&json!({"value": true}))
        }});
        "outermost dynamic anchor in another resource"
    )]
    #[test_case(
        &json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$ref": "#/$defs/tree",
            "$defs": {"tree": {
                "$id": "tree/",
                "$recursiveAnchor": true,
                "properties": {
                    "next": {"$recursiveRef": "#"},
                    "value": {"$ref": "#/$defs/value"}
                },
                "$defs": {"value": {"type": "integer"}, "again": {"$id": "tree/"}}
            }}
        });
        "recursive ref"
    )]
    fn reference_to_a_schema_with_a_directory_id(schema: &Value) {
        tests_util::is_valid(schema, &json!({"value": 1, "next": {"value": 1}}));
        tests_util::is_not_valid(schema, &json!({"next": {"next": {"value": "x"}}}));
    }

    #[test_case(None; "without a base")]
    #[test_case(Some("https://example.com/root.json"); "with a base")]
    fn dynamic_ref_to_a_root_with_a_directory_id(base_uri: Option<&str>) {
        let schema = json!({
            "$id": "own/",
            "$dynamicAnchor": "node",
            "type": ["array", "string"],
            "items": {"$dynamicRef": "#node"}
        });
        let mut options = crate::options();
        if let Some(base_uri) = base_uri {
            options = options.with_base_uri(base_uri);
        }
        let validator = options.build(&schema).expect("Valid schema");
        let map = options.build_map(&schema).expect("Valid schema");
        for validator in [&validator, &map["#"]] {
            tests_util::is_valid_with(validator, &json!([["a"]]));
            tests_util::is_not_valid_with(validator, &json!([[1]]));
        }
    }

    #[test]
    fn dynamic_ref_in_a_retrieved_document_with_a_directory_id() {
        let schema = json!({"$ref": "https://example.com/remote.json"});
        let registry = Registry::new()
            .add(
                "https://example.com/remote.json",
                tree_with_directory_id(&json!({"value": {"type": "integer"}})),
            )
            .expect("Valid resource")
            .prepare()
            .expect("Valid registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build(&schema)
            .expect("Valid schema");
        tests_util::is_valid_with(&validator, &json!({"next": {"value": 1}}));
        tests_util::is_not_valid_with(&validator, &json!({"next": {"value": "x"}}));
    }

    // The first `tree/` declares the anchor, and the second one is found under the URI.
    #[test_case("$ref"; "ref")]
    #[test_case("$dynamicRef"; "dynamic ref")]
    fn anchor_in_one_of_two_resources_with_one_id(keyword: &str) {
        let schema = json!({
            keyword: "tree/#node",
            "$defs": {
                "first": {"$id": "tree/", "$defs": {"node": {"$dynamicAnchor": "node", "type": "integer"}}},
                "second": {"$id": "tree/"}
            }
        });
        tests_util::is_valid(&schema, &json!(1));
        tests_util::is_not_valid(&schema, &json!("x"));
    }

    #[test_case("$ref", &json!({"inner": 1}), &json!({"outer": 1}); "ref, properties")]
    #[test_case("$ref", &json!([1, 2]), &json!([1, 2, 3]); "ref, items")]
    #[test_case("$dynamicRef", &json!({"outer": 1}), &json!({"inner": 1}); "dynamic ref, properties")]
    #[test_case("$dynamicRef", &json!([1]), &json!([1, 2]); "dynamic ref, items")]
    fn unevaluated_sees_what_the_reference_target_evaluates(
        keyword: &str,
        valid: &Value,
        invalid: &Value,
    ) {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            keyword: "inner#item",
            "unevaluatedProperties": false,
            "unevaluatedItems": false,
            "$defs": {
                "outer": {
                    "$dynamicAnchor": "item",
                    "properties": {"outer": true},
                    "prefixItems": [true]
                },
                "inner": {
                    "$id": "inner",
                    "$dynamicAnchor": "item",
                    "properties": {"inner": true},
                    "prefixItems": [true, true]
                }
            }
        });
        tests_util::is_valid(&schema, valid);
        tests_util::is_not_valid(&schema, invalid);
    }

    // `n` holds any value in `inner` and only an object in the resource around it
    #[test_case("https://json-schema.org/draft/2020-12/schema", true; "draft 2020-12 ignores it")]
    #[test_case("https://json-schema.org/draft/2019-09/schema", false; "draft 2019-09")]
    #[test_case("http://json-schema.org/draft-07/schema#", true; "draft 7 ignores it")]
    fn recursive_anchor_of_a_resource_in_another_draft(dialect: &str, valid: bool) {
        let schema = json!({
            "$schema": dialect,
            "$id": "https://example.com/outer",
            "$recursiveAnchor": true,
            "type": "object",
            "properties": {
                "c": {
                    "$id": "inner",
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "$recursiveAnchor": true,
                    "properties": {"n": {"$recursiveRef": "#"}}
                }
            }
        });
        // The 2020-12 meta-schema rejects `true` here, which a referenced document can still have
        let validator = crate::options()
            .without_schema_validation()
            .build(&schema)
            .expect("Invalid schema");
        let instance = json!({"c": {"n": 1}});
        if valid {
            tests_util::is_valid_with(&validator, &instance);
        } else {
            tests_util::is_not_valid_with(&validator, &instance);
        }
    }

    // `cycle` is a `$ref` target first reached with no `$recursiveAnchor` around it; `wrap` enters
    // the dynamic scope on the way back to it, and `$recursiveRef` lands there from then on. `hop1`
    // leads back through enough nested `$ref`s for `cycle` to compile in a later round.
    #[test_case("cycle", &json!({"list": [[]]}), true; "list before wrap")]
    #[test_case("cycle", &json!({"list": [{}]}), false; "list rejects before wrap")]
    #[test_case("cycle", &json!({"next": {"list": [{}]}}), true; "wrap")]
    #[test_case("cycle", &json!({"next": {"list": [[]]}}), false; "wrap rejects")]
    #[test_case("cycle", &json!({"next": {"next": {"list": [[]]}}}), false; "wrap rejects twice in")]
    #[test_case("#/$defs/hop1", &json!({"list": [[]]}), true; "later round, list before wrap")]
    #[test_case("#/$defs/hop1", &json!({"next": {"list": [{}]}}), true; "later round, wrap")]
    #[test_case("#/$defs/hop1", &json!({"next": {"list": [[]]}}), false; "later round, wrap rejects")]
    fn recursive_anchor_entered_inside_ref_cycle(
        back_to_cycle: &str,
        instance: &Value,
        valid: bool,
    ) {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$id": "https://example.com/root",
            "$ref": "cycle",
            "$defs": {
                "cycle": {
                    "$id": "cycle",
                    "properties": {"next": {"$ref": "wrap"}, "list": {"$ref": "list"}}
                },
                "list": {
                    "$id": "list",
                    "$recursiveAnchor": true,
                    "type": "array",
                    "items": {"$recursiveRef": "#"}
                },
                "wrap": {
                    "$id": "wrap",
                    "$recursiveAnchor": true,
                    "type": "object",
                    "$ref": back_to_cycle,
                    "$defs": {
                        "hop1": {"$ref": "#/$defs/hop2"},
                        "hop2": {"$ref": "#/$defs/hop3"},
                        "hop3": {"$ref": "#/$defs/hop4"},
                        "hop4": {"$ref": "#/$defs/hop5"},
                        "hop5": {"$ref": "#/$defs/hop6"},
                        "hop6": {"$ref": "#/$defs/hop7"},
                        "hop7": {"$ref": "#/$defs/hop8"},
                        "hop8": {"$ref": "cycle"}
                    }
                }
            }
        });
        if valid {
            tests_util::is_valid(&schema, instance);
        } else {
            tests_util::is_not_valid(&schema, instance);
        }
    }

    // `cycle` is a `$ref` target first reached with only `leaf` binding `node`; `wrap` enters the
    // dynamic scope on the way back to it and binds `node` from then on. `hop1` leads back through
    // enough nested `$ref`s for `cycle` to compile in a later round.
    fn dynamic_anchor_entering_scope_inside_ref_cycle(back_to_cycle: &str) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            "$ref": "start",
            "$defs": {
                "start": {
                    "$id": "start",
                    "$ref": "#/$defs/cycle",
                    "$defs": {
                        "cycle": {
                            "properties": {"next": {"$ref": "wrap"}},
                            "additionalProperties": {"$dynamicRef": "leaf#node"}
                        },
                        "copy": {
                            "properties": {"next": {"$ref": "wrap"}},
                            "additionalProperties": {"$dynamicRef": "leaf#node"}
                        }
                    }
                },
                "leaf": {"$id": "leaf", "$dynamicAnchor": "node", "type": "integer"},
                "wrap": {
                    "$id": "wrap",
                    "$dynamicAnchor": "node",
                    "type": "object",
                    "$ref": back_to_cycle,
                    "$defs": {
                        "hop1": {"$ref": "#/$defs/hop2"},
                        "hop2": {"$ref": "#/$defs/hop3"},
                        "hop3": {"$ref": "#/$defs/hop4"},
                        "hop4": {"$ref": "#/$defs/hop5"},
                        "hop5": {"$ref": "#/$defs/hop6"},
                        "hop6": {"$ref": "#/$defs/hop7"},
                        "hop7": {"$ref": "#/$defs/hop8"},
                        "hop8": {"$ref": "start#/$defs/cycle"}
                    }
                }
            }
        })
    }

    #[test_case("start#/$defs/cycle", &json!({"a": 1}), true; "cycle, leaf binds before wrap")]
    #[test_case("start#/$defs/cycle", &json!({"a": {}}), false; "cycle, leaf rejects before wrap")]
    #[test_case("start#/$defs/cycle", &json!({"next": {"a": {}}}), true; "cycle, wrap binds")]
    #[test_case("start#/$defs/cycle", &json!({"next": {"a": 1}}), false; "cycle, wrap rejects")]
    #[test_case("start#/$defs/cycle", &json!({"next": {"next": {"a": 1}}}), false; "cycle, wrap rejects twice in")]
    #[test_case("#/$defs/hop1", &json!({"a": 1}), true; "later round, leaf binds before wrap")]
    #[test_case("#/$defs/hop1", &json!({"next": {"a": {}}}), true; "later round, wrap binds")]
    #[test_case("#/$defs/hop1", &json!({"next": {"a": 1}}), false; "later round, wrap rejects")]
    #[test_case("#/$defs/hop1", &json!({"next": {"next": {"a": 1}}}), false; "later round, wrap rejects twice in")]
    #[test_case("start#/$defs/copy", &json!({"a": 1}), true; "unrolled, leaf binds before wrap")]
    #[test_case("start#/$defs/copy", &json!({"a": {}}), false; "unrolled, leaf rejects before wrap")]
    #[test_case("start#/$defs/copy", &json!({"next": {"a": {}}}), true; "unrolled, wrap binds")]
    #[test_case("start#/$defs/copy", &json!({"next": {"a": 1}}), false; "unrolled, wrap rejects")]
    #[test_case("start#/$defs/copy", &json!({"next": {"next": {"a": 1}}}), false; "unrolled, wrap rejects twice in")]
    fn dynamic_anchor_bound_inside_ref_cycle(back_to_cycle: &str, instance: &Value, valid: bool) {
        let schema = dynamic_anchor_entering_scope_inside_ref_cycle(back_to_cycle);
        if valid {
            tests_util::is_valid(&schema, instance);
        } else {
            tests_util::is_not_valid(&schema, instance);
        }
    }

    // `caller` declares `b`, which no resource around it does. Its `$dynamicRef` lands in another
    // resource, below which `caller` stays in the dynamic scope, so `leaf`'s `$dynamicRef "#b"`
    // binds `caller`'s `b` rather than its own.
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/root", "$ref": "caller", "$defs": {"a": {"$dynamicAnchor": "a", "$ref": "leaf"}, "caller": {"$id": "caller", "$dynamicRef": "#a", "$defs": {"a": {"$dynamicAnchor": "a", "type": "null"}, "b": {"$dynamicAnchor": "b", "type": "string"}}}, "leaf": {"$id": "leaf", "$dynamicRef": "#b", "$defs": {"b": {"$dynamicAnchor": "b", "type": "integer"}}}}}),
        &json!("x"),
        &json!(1);
        "landed target holds a reference"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/root", "$ref": "caller", "$defs": {"a": {"$dynamicAnchor": "a", "$dynamicRef": "leaf#b"}, "caller": {"$id": "caller", "$dynamicRef": "#a", "$defs": {"a": {"$dynamicAnchor": "a", "type": "null"}, "b": {"$dynamicAnchor": "b", "type": "string"}}}, "leaf": {"$id": "leaf", "$defs": {"b": {"$dynamicAnchor": "b", "type": "integer"}}}}}),
        &json!("x"),
        &json!(1);
        "landed target holds a dynamic reference"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/root", "$ref": "middle", "$defs": {"middle": {"$id": "middle", "$ref": "caller", "$defs": {"a": {"$dynamicAnchor": "a", "$ref": "leaf"}}}, "caller": {"$id": "caller", "$dynamicRef": "#a", "$defs": {"a": {"$dynamicAnchor": "a", "type": "null"}, "b": {"$dynamicAnchor": "b", "type": "string"}}}, "leaf": {"$id": "leaf", "$dynamicRef": "#b", "$defs": {"b": {"$dynamicAnchor": "b", "type": "integer"}}}}}),
        &json!("x"),
        &json!(1);
        "lands in an intermediate resource"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/root", "$ref": "caller", "$defs": {"a": {"$dynamicAnchor": "a", "$ref": "leaf"}, "caller": {"$id": "caller", "$dynamicRef": "anchors#a", "$defs": {"b": {"$dynamicAnchor": "b", "type": "string"}}}, "anchors": {"$id": "anchors", "$defs": {"a": {"$dynamicAnchor": "a", "type": "null"}}}, "leaf": {"$id": "leaf", "$dynamicRef": "#b", "$defs": {"b": {"$dynamicAnchor": "b", "type": "integer"}}}}}),
        &json!("x"),
        &json!(1);
        "initial target in another resource"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/x", "$dynamicAnchor": "node", "properties": {"c": {"$id": "inner", "$dynamicAnchor": "node", "$defs": {"leaf": {"$dynamicAnchor": "leaf", "type": "number"}}, "properties": {"c": {"$dynamicRef": "#node"}}}, "d": {"$dynamicRef": "leaf#leaf"}}, "$defs": {"leaf": {"$id": "leaf", "$dynamicAnchor": "leaf", "type": "string"}}}),
        &json!({"c": {"c": {"d": 1}}}),
        &json!({"c": {"c": {"d": "s"}}});
        "caller entered inline"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/root", "$ref": "caller", "unevaluatedProperties": false, "$defs": {"a": {"$dynamicAnchor": "a", "$ref": "leaf"}, "caller": {"$id": "caller", "$dynamicRef": "#a", "$defs": {"a": {"$dynamicAnchor": "a", "type": "null"}, "b": {"$dynamicAnchor": "b", "properties": {"s": true}}}}, "leaf": {"$id": "leaf", "$dynamicRef": "#b", "$defs": {"b": {"$dynamicAnchor": "b", "properties": {"i": true}}}}}}),
        &json!({"s": 1}),
        &json!({"i": 1});
        "unevaluatedProperties"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/root", "unevaluatedProperties": false, "allOf": [{"$id": "caller", "$dynamicRef": "#a", "$defs": {"a": {"$dynamicAnchor": "a", "type": "null"}, "b": {"$dynamicAnchor": "b", "properties": {"s": true}}}}], "$defs": {"a": {"$dynamicAnchor": "a", "$ref": "leaf"}, "leaf": {"$id": "leaf", "$dynamicRef": "#b", "$defs": {"b": {"$dynamicAnchor": "b", "properties": {"i": true}}}}}}),
        &json!({"s": 1}),
        &json!({"i": 1});
        "unevaluatedProperties, caller entered inline"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/root", "$ref": "caller", "unevaluatedItems": false, "$defs": {"a": {"$dynamicAnchor": "a", "$ref": "leaf"}, "caller": {"$id": "caller", "$dynamicRef": "#a", "$defs": {"a": {"$dynamicAnchor": "a", "type": "null"}, "b": {"$dynamicAnchor": "b", "prefixItems": [true]}}}, "leaf": {"$id": "leaf", "$dynamicRef": "#b", "$defs": {"b": {"$dynamicAnchor": "b", "prefixItems": [true, true]}}}}}),
        &json!([1]),
        &json!([1, 2]);
        "unevaluatedItems"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/root", "unevaluatedItems": false, "allOf": [{"$id": "caller", "$dynamicRef": "#a", "$defs": {"a": {"$dynamicAnchor": "a", "type": "null"}, "b": {"$dynamicAnchor": "b", "prefixItems": [true]}}}], "$defs": {"a": {"$dynamicAnchor": "a", "$ref": "leaf"}, "leaf": {"$id": "leaf", "$dynamicRef": "#b", "$defs": {"b": {"$dynamicAnchor": "b", "prefixItems": [true, true]}}}}}),
        &json!([1]),
        &json!([1, 2]);
        "unevaluatedItems, caller entered inline"
    )]
    fn dynamic_ref_keeps_its_resource_in_dynamic_scope(
        schema: &Value,
        valid: &Value,
        invalid: &Value,
    ) {
        tests_util::is_valid(schema, valid);
        tests_util::is_not_valid(schema, invalid);
    }

    fn reported_error(error: &ValidationError<'_>) -> Value {
        json!({
            "message": error.to_string(),
            "instancePath": error.instance_path().as_str(),
            "schemaPath": error.schema_path().as_str(),
            "evaluationPath": error.evaluation_path().as_str(),
            "absoluteKeywordLocation": error.absolute_keyword_location().map(Uri::as_str),
        })
    }

    // What every validation mode reports for `instance`.
    fn reported(validator: &crate::Validator, instance: &Value) -> Value {
        json!({
            "isValid": validator.is_valid(instance),
            "validate": validator.validate(instance).err().as_ref().map(reported_error),
            "iterErrors": validator
                .iter_errors(instance)
                .map(|error| reported_error(&error))
                .collect::<Vec<_>>(),
            "evaluate": validator.evaluate(instance).list(),
        })
    }

    fn instances_for_ref_cycles() -> [Value; 7] {
        [
            json!({}),
            json!({"a": {}}),
            json!({"a": {"b": {}}}),
            json!({"a": {"x": 1}}),
            json!({"b": {}}),
            json!({"b": {"x": 1}}),
            json!(1),
        ]
    }

    // Every way of naming one schema is one node, so a `$ref` cycle through it reports what it
    // reports when every reference names it in one way.
    #[test_case(
        crate::Draft::Draft201909,
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$ref": "#"}], "additionalProperties": {"$ref": "#"}}}}),
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$ref": "cycle"}], "additionalProperties": {"$ref": "cycle"}}}})
        ; "resource and root fragment, draft 2019-09"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$id": "https://example.com/root", "$ref": "cycle#", "$defs": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$ref": "#"}], "additionalProperties": {"$ref": "cycle"}}}}),
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$ref": "cycle"}], "additionalProperties": {"$ref": "cycle"}}}})
        ; "resource with empty fragment"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$id": "https://example.com/root", "$ref": "https://example.com/cycle", "$defs": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$ref": "cycle"}], "additionalProperties": {"$ref": "#"}}}}),
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$ref": "cycle"}], "additionalProperties": {"$ref": "cycle"}}}})
        ; "absolute and relative uri"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "$anchor": "node", "minProperties": 1, "allOf": [{"$ref": "#node"}], "additionalProperties": {"$ref": "#"}}}}),
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "$anchor": "node", "minProperties": 1, "allOf": [{"$ref": "cycle"}], "additionalProperties": {"$ref": "cycle"}}}})
        ; "anchor and root fragment"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$id": "https://example.com/root", "$ref": "cycle#node", "$defs": {"cycle": {"$id": "cycle", "$anchor": "node", "minProperties": 1, "allOf": [{"$ref": "#"}], "additionalProperties": {"$ref": "#node"}}}}),
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "$anchor": "node", "minProperties": 1, "allOf": [{"$ref": "cycle"}], "additionalProperties": {"$ref": "cycle"}}}})
        ; "anchor from another resource"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$ref": "#/$defs/cycle", "$defs": {"cycle": {"$anchor": "node", "minProperties": 1, "allOf": [{"$ref": "#node"}], "additionalProperties": {"$ref": "#/$defs/cycle"}}}}),
        &json!({"$ref": "#/$defs/cycle", "$defs": {"cycle": {"$anchor": "node", "minProperties": 1, "allOf": [{"$ref": "#/$defs/cycle"}], "additionalProperties": {"$ref": "#/$defs/cycle"}}}})
        ; "anchor and pointer"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$ref": "#/$defs/cycle", "$defs": {"cycle": {"minProperties": 1, "allOf": [{"$ref": "#/%24defs/cycle"}], "additionalProperties": {"$ref": "#/$defs/%63ycle"}}}}),
        &json!({"$ref": "#/$defs/cycle", "$defs": {"cycle": {"minProperties": 1, "allOf": [{"$ref": "#/$defs/cycle"}], "additionalProperties": {"$ref": "#/$defs/cycle"}}}})
        ; "percent-encoded pointer"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$ref": "#/$defs/a%23%25b", "$defs": {"a#%b": {"minProperties": 1, "allOf": [{"$ref": "#/$defs/a%23%25%62"}], "additionalProperties": {"$ref": "#/$defs/a%23%25b"}}}}),
        &json!({"$ref": "#/$defs/a%23%25b", "$defs": {"a#%b": {"minProperties": 1, "allOf": [{"$ref": "#/$defs/a%23%25b"}], "additionalProperties": {"$ref": "#/$defs/a%23%25b"}}}})
        ; "percent-encoded number sign and percent"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$id": "https://example.com/root", "minProperties": 1, "allOf": [{"$ref": "#"}], "additionalProperties": {"$ref": "https://example.com/root"}}),
        &json!({"$id": "https://example.com/root", "minProperties": 1, "allOf": [{"$ref": "#"}], "additionalProperties": {"$ref": "#"}})
        ; "root and its uri"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "not": {"$ref": "#"}}}}),
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "not": {"$ref": "cycle"}}}})
        ; "negation of the cycle"
    )]
    #[test_case(
        crate::Draft::Draft7,
        &json!({"$id": "https://example.com/root", "allOf": [{"$ref": "cycle"}], "definitions": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$ref": "#"}], "additionalProperties": {"$ref": "#"}}}}),
        &json!({"$id": "https://example.com/root", "allOf": [{"$ref": "cycle"}], "definitions": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$ref": "cycle"}], "additionalProperties": {"$ref": "cycle"}}}})
        ; "resource and root fragment, draft 7"
    )]
    #[test_case(
        crate::Draft::Draft7,
        &json!({"$id": "https://example.com/root", "allOf": [{"$ref": "#node"}], "definitions": {"cycle": {"$id": "#node", "minProperties": 1, "allOf": [{"$ref": "#/definitions/cycle"}], "additionalProperties": {"$ref": "#node"}}}}),
        &json!({"$id": "https://example.com/root", "allOf": [{"$ref": "#/definitions/cycle"}], "definitions": {"cycle": {"$id": "#node", "minProperties": 1, "allOf": [{"$ref": "#/definitions/cycle"}], "additionalProperties": {"$ref": "#/definitions/cycle"}}}})
        ; "plain-name id and pointer, draft 7"
    )]
    #[test_case(
        crate::Draft::Draft6,
        &json!({"$id": "https://example.com/root", "allOf": [{"$ref": "cycle"}], "definitions": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$ref": "#"}], "additionalProperties": {"$ref": "https://example.com/cycle#"}}}}),
        &json!({"$id": "https://example.com/root", "allOf": [{"$ref": "cycle"}], "definitions": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$ref": "cycle"}], "additionalProperties": {"$ref": "cycle"}}}})
        ; "resource and root fragment, draft 6"
    )]
    #[test_case(
        crate::Draft::Draft4,
        &json!({"id": "https://example.com/root", "allOf": [{"$ref": "cycle"}], "definitions": {"cycle": {"id": "cycle", "minProperties": 1, "allOf": [{"$ref": "#"}], "additionalProperties": {"$ref": "#"}}}}),
        &json!({"id": "https://example.com/root", "allOf": [{"$ref": "cycle"}], "definitions": {"cycle": {"id": "cycle", "minProperties": 1, "allOf": [{"$ref": "cycle"}], "additionalProperties": {"$ref": "cycle"}}}})
        ; "resource and root fragment, draft 4"
    )]
    #[test_case(
        crate::Draft::Draft4,
        &json!({"id": "https://example.com/root", "allOf": [{"$ref": "#node"}], "definitions": {"cycle": {"id": "#node", "minProperties": 1, "allOf": [{"$ref": "https://example.com/root#/definitions/cycle"}], "additionalProperties": {"$ref": "#node"}}}}),
        &json!({"id": "https://example.com/root", "allOf": [{"$ref": "#/definitions/cycle"}], "definitions": {"cycle": {"id": "#node", "minProperties": 1, "allOf": [{"$ref": "#/definitions/cycle"}], "additionalProperties": {"$ref": "#/definitions/cycle"}}}})
        ; "plain-name id and pointer, draft 4"
    )]
    #[test_case(
        crate::Draft::Draft201909,
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$recursiveRef": "#"}], "additionalProperties": {"$ref": "#"}}}}),
        &json!({"$id": "https://example.com/root", "$ref": "cycle#", "$defs": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$recursiveRef": "#"}], "additionalProperties": {"$ref": "#"}}}})
        ; "recursive reference without recursive anchor"
    )]
    #[test_case(
        crate::Draft::Draft201909,
        &json!({"$id": "https://example.com/root", "$ref": "tree", "$defs": {"tree": {"$id": "tree", "$recursiveAnchor": true, "minProperties": 1, "allOf": [{"$recursiveRef": "#"}], "additionalProperties": {"$recursiveRef": "#"}}}}),
        &json!({"$id": "https://example.com/root", "$ref": "tree#", "$defs": {"tree": {"$id": "tree", "$recursiveAnchor": true, "minProperties": 1, "allOf": [{"$recursiveRef": "#"}], "additionalProperties": {"$recursiveRef": "#"}}}})
        ; "recursive reference to its own recursive anchor"
    )]
    #[test_case(
        crate::Draft::Draft201909,
        &json!({"$id": "https://example.com/root", "$ref": "tree", "$defs": {"tree": {"$id": "tree", "$recursiveAnchor": true, "not": {"$recursiveRef": "#"}}}}),
        &json!({"$id": "https://example.com/root", "$ref": "tree#", "$defs": {"tree": {"$id": "tree", "$recursiveAnchor": true, "not": {"$recursiveRef": "#"}}}})
        ; "negation of a recursive reference to its own recursive anchor"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$dynamicRef": "#"}], "additionalProperties": {"$ref": "#"}}}}),
        &json!({"$id": "https://example.com/root", "$ref": "cycle#", "$defs": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$dynamicRef": "#"}], "additionalProperties": {"$ref": "#"}}}})
        ; "dynamic reference without fragment"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$id": "https://example.com/root", "$ref": "cycle", "$defs": {"cycle": {"$id": "cycle", "$anchor": "node", "minProperties": 1, "allOf": [{"$dynamicRef": "#node"}], "additionalProperties": {"$ref": "#"}}}}),
        &json!({"$id": "https://example.com/root", "$ref": "cycle#node", "$defs": {"cycle": {"$id": "cycle", "$anchor": "node", "minProperties": 1, "allOf": [{"$dynamicRef": "#node"}], "additionalProperties": {"$ref": "#node"}}}})
        ; "dynamic reference to an anchor"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$id": "https://example.com/root", "$dynamicRef": "tree", "$defs": {"tree": {"$id": "tree", "$dynamicAnchor": "node", "minProperties": 1, "allOf": [{"$dynamicRef": "#node"}], "additionalProperties": {"$dynamicRef": "#"}}}}),
        &json!({"$id": "https://example.com/root", "$dynamicRef": "tree#node", "$defs": {"tree": {"$id": "tree", "$dynamicAnchor": "node", "minProperties": 1, "allOf": [{"$dynamicRef": "#node"}], "additionalProperties": {"$dynamicRef": "#node"}}}})
        ; "dynamic reference to its own dynamic anchor"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$id": "https://example.com/root", "$dynamicRef": "tree", "$defs": {"tree": {"$id": "tree", "$dynamicAnchor": "node", "not": {"$dynamicRef": "#node"}}}}),
        &json!({"$id": "https://example.com/root", "$dynamicRef": "tree#node", "$defs": {"tree": {"$id": "tree", "$dynamicAnchor": "node", "not": {"$dynamicRef": "#node"}}}})
        ; "negation of a dynamic reference to its own dynamic anchor"
    )]
    fn ref_target_named_in_different_ways(
        draft: crate::Draft,
        schema: &Value,
        named_one_way: &Value,
    ) {
        let options = crate::options().with_draft(draft);
        let validator = options.build(schema).expect("Valid schema");
        let expected = options.build(named_one_way).expect("Valid schema");
        for instance in instances_for_ref_cycles() {
            assert_eq!(
                reported(&validator, &instance),
                reported(&expected, &instance),
                "{instance}"
            );
        }
    }

    // A pointer from the outer document into an embedded resource and `#` inside that resource name
    // one schema at two locations, and `#/` names the member with an empty name: each is a node of
    // its own.
    #[test_case(
        &json!({"$id": "https://example.com/root", "$ref": "#/$defs/cycle", "$defs": {"cycle": {"$id": "cycle", "minProperties": 1, "allOf": [{"$ref": "#"}], "additionalProperties": {"$ref": "root#/$defs/cycle"}}}}),
        &json!({}),
        &json!([
            {"message": "{} has less than 1 property", "instancePath": "", "schemaPath": "/$defs/cycle/minProperties", "evaluationPath": "/$ref/minProperties", "absoluteKeywordLocation": "https://example.com/cycle#/minProperties"},
            {"message": "{} has less than 1 property", "instancePath": "", "schemaPath": "/minProperties", "evaluationPath": "/$ref/allOf/0/$ref/minProperties", "absoluteKeywordLocation": "https://example.com/cycle#/minProperties"},
            {"message": "{} has less than 1 property", "instancePath": "", "schemaPath": "/minProperties", "evaluationPath": "/$ref/allOf/0/$ref/allOf/0/$ref/minProperties", "absoluteKeywordLocation": "https://example.com/cycle#/minProperties"}
        ])
        ; "pointer into an embedded resource and its root fragment"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/root", "": {"maxProperties": 0}, "minProperties": 1, "allOf": [{"$ref": "#"}], "additionalProperties": {"$ref": "#/"}}),
        &json!({"a": {"b": 1}}),
        &json!([
            {"message": "{\"b\":1} has more than 0 properties", "instancePath": "/a", "schemaPath": "//maxProperties", "evaluationPath": "/additionalProperties/$ref/maxProperties", "absoluteKeywordLocation": "https://example.com/root#//maxProperties"},
            {"message": "{\"b\":1} has more than 0 properties", "instancePath": "/a", "schemaPath": "//maxProperties", "evaluationPath": "/allOf/0/$ref/additionalProperties/$ref/maxProperties", "absoluteKeywordLocation": "https://example.com/root#//maxProperties"}
        ])
        ; "root fragment and member with an empty name"
    )]
    fn ref_targets_at_different_locations_stay_apart(
        schema: &Value,
        instance: &Value,
        expected: &Value,
    ) {
        let validator = crate::validator_for(schema).expect("Valid schema");
        let errors: Vec<Value> = validator
            .iter_errors(instance)
            .map(|error| reported_error(&error))
            .collect();
        assert_eq!(json!(errors), *expected);
    }

    // A subschema applied inline and as a `$ref` target is one node, whose errors report the
    // evaluation path of the route that reached it.
    #[test_case(
        &json!({"$id": "http://example.com/a.json", "properties": {"foo": {"$id": "http://example.com/b.json", "definitions": {"inner": {"properties": {"bar": {"type": "string"}}}}, "allOf": [{"$ref": "#/definitions/inner"}]}}, "$ref": "#/properties/foo/allOf/0"}),
        &json!([
            {"message": "1 is not of type \"string\"", "instancePath": "/foo/bar", "schemaPath": "/definitions/inner/properties/bar/type", "evaluationPath": "/properties/foo/allOf/0/$ref/properties/bar/type", "absoluteKeywordLocation": "http://example.com/b.json#/definitions/inner/properties/bar/type"},
            {"message": "1 is not of type \"string\"", "instancePath": "/bar", "schemaPath": "/definitions/inner/properties/bar/type", "evaluationPath": "/$ref/$ref/properties/bar/type", "absoluteKeywordLocation": "http://example.com/b.json#/definitions/inner/properties/bar/type"}
        ])
        ; "pointer into an embedded resource"
    )]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-07/schema#", "$id": "http://example.com/a.json", "properties": {"foo": {"$id": "http://example.com/b.json", "definitions": {"inner": {"properties": {"bar": {"type": "string"}}}}, "allOf": [{"$ref": "#/definitions/inner"}]}}, "allOf": [{"$ref": "#/properties/foo/allOf/0"}]}),
        &json!([
            {"message": "1 is not of type \"string\"", "instancePath": "/foo/bar", "schemaPath": "/definitions/inner/properties/bar/type", "evaluationPath": "/properties/foo/allOf/0/$ref/properties/bar/type", "absoluteKeywordLocation": "http://example.com/b.json#/definitions/inner/properties/bar/type"},
            {"message": "1 is not of type \"string\"", "instancePath": "/bar", "schemaPath": "/definitions/inner/properties/bar/type", "evaluationPath": "/allOf/0/$ref/$ref/properties/bar/type", "absoluteKeywordLocation": "http://example.com/b.json#/definitions/inner/properties/bar/type"}
        ])
        ; "pointer into an embedded resource in Draft 7"
    )]
    #[test_case(
        &json!({"$ref": "#/$defs/a", "$defs": {"a": {"$ref": "#/$defs/a/properties/foo", "properties": {"foo": {"properties": {"bar": {"$ref": "#/$defs/s"}}}}}, "s": {"type": "string"}}}),
        &json!([
            {"message": "1 is not of type \"string\"", "instancePath": "/foo/bar", "schemaPath": "/$defs/s/type", "evaluationPath": "/$ref/properties/foo/properties/bar/$ref/type", "absoluteKeywordLocation": null},
            {"message": "1 is not of type \"string\"", "instancePath": "/bar", "schemaPath": "/$defs/s/type", "evaluationPath": "/$ref/$ref/properties/bar/$ref/type", "absoluteKeywordLocation": null}
        ])
        ; "pointer below a reference target"
    )]
    #[test_case(
        &json!({"$ref": "#/$defs/a", "$defs": {"a": {"allOf": [{"properties": {"bar": {"$ref": "#/$defs/s"}}}], "properties": {"foo": {"$ref": "#/$defs/a/allOf/0"}}}, "s": {"type": "string"}}}),
        &json!([
            {"message": "1 is not of type \"string\"", "instancePath": "/foo/bar", "schemaPath": "/$defs/s/type", "evaluationPath": "/$ref/properties/foo/$ref/properties/bar/$ref/type", "absoluteKeywordLocation": null},
            {"message": "1 is not of type \"string\"", "instancePath": "/bar", "schemaPath": "/$defs/s/type", "evaluationPath": "/$ref/allOf/0/properties/bar/$ref/type", "absoluteKeywordLocation": null}
        ])
        ; "pointer to a subschema applied inline first"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "type": "object", "$ref": "#/$defs/a", "$defs": {"a": {"$ref": "#/$defs/a/properties/foo", "properties": {"foo": {"properties": {"bar": {"$recursiveRef": "#"}}}}}}}),
        &json!([
            {"message": "1 is not of type \"object\"", "instancePath": "/foo/bar", "schemaPath": "/type", "evaluationPath": "/$ref/properties/foo/properties/bar/$recursiveRef/type", "absoluteKeywordLocation": null},
            {"message": "1 is not of type \"object\"", "instancePath": "/bar", "schemaPath": "/type", "evaluationPath": "/$ref/$ref/properties/bar/$recursiveRef/type", "absoluteKeywordLocation": null}
        ])
        ; "recursive reference below a reference target"
    )]
    fn subschema_applied_inline_and_by_reference_reports_each_route(
        schema: &Value,
        expected: &Value,
    ) {
        let validator = crate::validator_for(schema).expect("Valid schema");
        let instance = json!({"bar": 1, "foo": {"bar": 1}});
        let errors: Vec<Value> = validator
            .iter_errors(&instance)
            .map(|error| reported_error(&error))
            .collect();
        assert_eq!(json!(errors), *expected);
        assert_eq!(
            validator
                .validate(&instance)
                .err()
                .as_ref()
                .map(reported_error),
            expected.get(0).cloned()
        );
        let evaluation =
            serde_json::to_value(validator.evaluate(&instance).list()).expect("Serializable");
        let evaluated: Vec<Value> = evaluation["details"]
            .as_array()
            .expect("List output has details")
            .iter()
            .filter(|unit| unit.get("errors").is_some())
            .map(|unit| json!([unit["instanceLocation"], unit["evaluationPath"]]))
            .collect();
        let routes: Vec<Value> = expected
            .as_array()
            .expect("Errors are a list")
            .iter()
            .map(|error| json!([error["instancePath"], error["evaluationPath"]]))
            .collect();
        assert_eq!(evaluated, routes);
    }

    const SELF_REFERENCING_ID: &str = "https://example.com/x";

    fn definitions_keyword(draft: crate::Draft) -> &'static str {
        if draft < crate::Draft::Draft201909 {
            "definitions"
        } else {
            "$defs"
        }
    }

    fn with_id(schema: &Value, draft: crate::Draft) -> Value {
        let keyword = if draft == crate::Draft::Draft4 {
            "id"
        } else {
            "$id"
        };
        let mut schema = schema.clone();
        schema
            .as_object_mut()
            .expect("An object schema")
            .insert(keyword.to_string(), json!(SELF_REFERENCING_ID));
        schema
    }

    // `schema` with every `$ref` naming its root by `#` naming it by `pointer`.
    fn naming_root_by(schema: &Value, pointer: &str) -> Value {
        match schema {
            Value::Object(object) => Value::Object(
                object
                    .iter()
                    .map(|(keyword, value)| {
                        let value = if keyword == "$ref" && value == "#" {
                            json!(pointer)
                        } else {
                            naming_root_by(value, pointer)
                        };
                        (keyword.clone(), value)
                    })
                    .collect(),
            ),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| naming_root_by(item, pointer))
                    .collect(),
            ),
            _ => schema.clone(),
        }
    }

    // `value` without the `definition` that schema paths start from and the `$ref` that evaluation
    // paths start from.
    fn strip_wrapper(value: &mut Value, definition: &str) {
        match value {
            Value::Object(object) => {
                for (keyword, value) in object.iter_mut() {
                    let prefix = match keyword.as_str() {
                        "schemaPath" | "schemaLocation" => definition,
                        "evaluationPath" => "/$ref",
                        _ => {
                            strip_wrapper(value, definition);
                            continue;
                        }
                    };
                    if let Some(rest) = value.as_str().and_then(|path| path.strip_prefix(prefix)) {
                        *value = json!(rest);
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    strip_wrapper(item, definition);
                }
            }
            _ => {}
        }
    }

    // `reported` of a root whose `$ref` reaches the schema at `/{definitions}/x`, located as if that
    // schema were the root: the root's own unit goes, and the `$ref` and the definition leave every
    // path.
    fn located_as_root(mut reported: Value, definitions: &str) -> Value {
        reported["evaluate"]["details"]
            .as_array_mut()
            .expect("List output details")
            .retain(|unit| unit["evaluationPath"] != "");
        strip_wrapper(&mut reported, &format!("/{definitions}/x"));
        reported
    }

    fn assert_reported_alike(draft: crate::Draft, root: &Value, wrapped: &Value) {
        let options = crate::options().with_draft(draft);
        let as_root = options.build(root).expect("Valid schema");
        let as_ref_target = options.build(wrapped).expect("Valid schema");
        for instance in [
            json!({}),
            json!({"a": 1, "b": 2}),
            json!({"c": {"c": 1}}),
            json!({"c": {"c": {}}}),
            json!(0),
            json!(1),
        ] {
            assert_eq!(
                reported(&as_root, &instance),
                located_as_root(
                    reported(&as_ref_target, &instance),
                    definitions_keyword(draft)
                ),
                "{draft:?} {root} {instance}"
            );
        }
    }

    // The root is the node a `$ref` to it names, so a schema reports the same as the root and below
    // a root that only references it, by pointer or by its `$id`.
    #[test_case(&json!({"not": {"$ref": "#"}}); "under not")]
    #[test_case(&json!({"minProperties": 2, "allOf": [{"$ref": "#"}]}); "from allOf")]
    #[test_case(
        &json!({"type": "object", "properties": {"c": {"$ref": "#"}}, "patternProperties": {"^c": {"$ref": "#"}}, "allOf": [{"$ref": "#"}]});
        "from allOf and two keywords for one member"
    )]
    #[test_case(
        &json!({"$dynamicAnchor": "node", "minProperties": 2, "allOf": [{"$ref": "#"}]});
        "from allOf beside a dynamic anchor"
    )]
    #[test_case(&json!({"$dynamicAnchor": "node", "not": {"$ref": "#"}}); "under not beside a dynamic anchor")]
    fn root_referencing_itself_reports_as_a_ref_target(schema: &Value) {
        for draft in [
            crate::Draft::Draft4,
            crate::Draft::Draft7,
            crate::Draft::Draft201909,
            crate::Draft::Draft202012,
        ] {
            let definitions = definitions_keyword(draft);
            let pointer = format!("#/{definitions}/x");
            assert_reported_alike(
                draft,
                schema,
                &json!({"$ref": pointer, definitions: {"x": naming_root_by(schema, &pointer)}}),
            );
            let identified = with_id(schema, draft);
            assert_reported_alike(
                draft,
                &identified,
                &json!({"$ref": SELF_REFERENCING_ID, definitions: {"x": identified}}),
            );
        }
    }

    #[test_case(
        crate::Draft::Draft201909,
        &json!({"$recursiveAnchor": true, "minimum": 1, "allOf": [{"$recursiveRef": "#"}]});
        "recursive reference from allOf"
    )]
    #[test_case(
        crate::Draft::Draft201909,
        &json!({"$recursiveAnchor": true, "not": {"$recursiveRef": "#"}});
        "recursive reference under not"
    )]
    #[test_case(
        crate::Draft::Draft201909,
        &json!({"$recursiveAnchor": true, "type": "object", "properties": {"c": {"$recursiveRef": "#"}}, "patternProperties": {"^c": {"$recursiveRef": "#"}}, "allOf": [{"$recursiveRef": "#"}]});
        "recursive reference from allOf and two keywords for one member"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$dynamicAnchor": "node", "minimum": 1, "allOf": [{"$dynamicRef": "#node"}]});
        "dynamic reference from allOf"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$dynamicAnchor": "node", "not": {"$dynamicRef": "#node"}});
        "dynamic reference under not"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$dynamicAnchor": "node", "type": "object", "properties": {"c": {"$dynamicRef": "#node"}}, "patternProperties": {"^c": {"$dynamicRef": "#node"}}, "allOf": [{"$dynamicRef": "#node"}]});
        "dynamic reference from allOf and two keywords for one member"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$ref": "#", "minimum": 1, "allOf": [{"$ref": "#"}]});
        "from allOf beside a reference to itself"
    )]
    #[test_case(
        crate::Draft::Draft201909,
        &json!({"$recursiveAnchor": true, "type": "object", "properties": {"c": {"$id": "inner", "$recursiveAnchor": true, "properties": {"c": {"$recursiveRef": "#"}}}}});
        "recursive reference from an embedded resource"
    )]
    #[test_case(
        crate::Draft::Draft202012,
        &json!({"$dynamicAnchor": "node", "type": "object", "properties": {"c": {"$id": "inner", "$dynamicAnchor": "node", "properties": {"c": {"$dynamicRef": "#node"}}}}});
        "dynamic reference from an embedded resource"
    )]
    fn root_with_id_referencing_itself_reports_as_a_ref_target(
        draft: crate::Draft,
        schema: &Value,
    ) {
        let identified = with_id(schema, draft);
        assert_reported_alike(
            draft,
            &identified,
            &json!({"$ref": SELF_REFERENCING_ID, "$defs": {"x": identified}}),
        );
    }

    fn not_an_object_at(instance_path: &str, evaluation_path: &str) -> Value {
        json!([{
            "message": "1 is not of type \"object\"",
            "instancePath": instance_path,
            "schemaPath": "/type",
            "evaluationPath": evaluation_path,
            "absoluteKeywordLocation": "https://example.com/x#/type",
        }])
    }

    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$recursiveRef": "#", "type": "integer"}),
        &["/type"];
        "recursive reference in the root"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$recursiveAnchor": true, "$recursiveRef": "#", "type": "integer"}),
        &["/type"];
        "recursive reference beside a recursive anchor"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "allOf": [{"$id": "https://example.com/x", "$recursiveRef": "#", "type": "integer"}]}),
        &["/allOf/0/type"];
        "recursive reference in an embedded resource"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$ref": "https://example.com/x", "$defs": {"x": {"$id": "https://example.com/x", "$recursiveRef": "#", "type": "integer"}}}),
        &["/$ref/type"];
        "recursive reference in a reference target"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$dynamicAnchor": "node", "$dynamicRef": "#node", "type": "integer"}),
        &["/type"];
        "dynamic reference in the root"
    )]
    fn reference_to_the_schema_holding_it_repeats_no_error(schema: &Value, expected: &[&str]) {
        let validator = crate::validator_for(schema).expect("Invalid schema");
        let paths: Vec<_> = validator
            .iter_errors(&json!("a"))
            .map(|error| error.evaluation_path().to_string())
            .collect();
        assert_eq!(paths, expected);
        let evaluation = validator.evaluate(&json!("a"));
        assert_eq!(evaluation.iter_errors().count(), expected.len());
    }

    // A resource `x` holds stays in the dynamic scope below it, entered inline or by a pointer, so
    // a reference there lands on `x`, the outermost resource with the anchor.
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/x", "$recursiveAnchor": true, "type": "object", "properties": {"c": {"$id": "inner", "$recursiveAnchor": true, "properties": {"c": {"$recursiveRef": "#"}}}}}),
        &json!({"c": {"c": 1}}),
        &not_an_object_at("/c/c", "/properties/c/properties/c/$recursiveRef/type");
        "recursive reference"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/x", "$recursiveAnchor": true, "type": "object", "properties": {"c": {"$id": "inner", "$recursiveAnchor": true, "properties": {"c": {"$recursiveRef": "#"}}}}}),
        &json!({"c": {"c": {"c": 1}}}),
        &json!([]);
        "recursive reference, valid"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$ref": "https://example.com/x", "$defs": {"x": {"$id": "https://example.com/x", "$recursiveAnchor": true, "type": "object", "properties": {"c": {"$id": "inner", "$recursiveAnchor": true, "properties": {"c": {"$recursiveRef": "#"}}}}}}}),
        &json!({"c": {"c": 1}}),
        &not_an_object_at("/c/c", "/$ref/properties/c/properties/c/$recursiveRef/type");
        "recursive reference, resource reached by reference"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/x", "$dynamicAnchor": "node", "type": "object", "properties": {"c": {"$id": "inner", "$dynamicAnchor": "node", "properties": {"c": {"$dynamicRef": "#node"}}}}}),
        &json!({"c": {"c": 1}}),
        &not_an_object_at("/c/c", "/properties/c/properties/c/$dynamicRef/type");
        "dynamic reference"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/x", "$dynamicAnchor": "node", "type": "object", "properties": {"c": {"$id": "inner", "$dynamicAnchor": "node", "properties": {"c": {"$dynamicRef": "#node"}}}}}),
        &json!({"c": {"c": {"c": 1}}}),
        &json!([]);
        "dynamic reference, valid"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$ref": "https://example.com/x", "$defs": {"x": {"$id": "https://example.com/x", "$dynamicAnchor": "node", "type": "object", "properties": {"c": {"$id": "inner", "$dynamicAnchor": "node", "properties": {"c": {"$dynamicRef": "#node"}}}}}}}),
        &json!({"c": {"c": 1}}),
        &not_an_object_at("/c/c", "/$ref/properties/c/properties/c/$dynamicRef/type");
        "dynamic reference, resource reached by reference"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/x", "$dynamicAnchor": "node", "type": "object", "properties": {"a": {"$id": "middle", "properties": {"b": {"$id": "inner", "$dynamicAnchor": "node", "properties": {"c": {"$dynamicRef": "#node"}}}}}}}),
        &json!({"a": {"b": {"c": 1}}}),
        &not_an_object_at("/a/b/c", "/properties/a/properties/b/properties/c/$dynamicRef/type");
        "dynamic reference past a resource without the anchor"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/x", "$dynamicAnchor": "node", "type": "object", "properties": {"c": {"$id": "middle", "$ref": "leaf"}}, "$defs": {"leaf": {"$id": "leaf", "$dynamicAnchor": "node", "properties": {"c": {"$dynamicRef": "#node"}}}}}),
        &json!({"c": {"c": 1}}),
        &not_an_object_at("/c/c", "/properties/c/$ref/properties/c/$dynamicRef/type");
        "dynamic reference, resource held inline then a reference"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/w", "$ref": "x", "$defs": {"x": {"$id": "x", "$recursiveAnchor": true, "type": "object", "properties": {"c": {"$ref": "#/$defs/inner"}}, "$defs": {"inner": {"$id": "inner", "$recursiveAnchor": true, "properties": {"c": {"$recursiveRef": "#"}}}}}}}),
        &json!({"c": {"c": 1}}),
        &not_an_object_at("/c/c", "/$ref/properties/c/$ref/properties/c/$recursiveRef/type");
        "recursive reference, resource reached by a pointer"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/w", "$ref": "x", "$defs": {"x": {"$id": "x", "$dynamicAnchor": "node", "type": "object", "properties": {"c": {"$ref": "#/$defs/inner"}}, "$defs": {"inner": {"$id": "inner", "$dynamicAnchor": "node", "properties": {"c": {"$dynamicRef": "#node"}}}}}}}),
        &json!({"c": {"c": 1}}),
        &not_an_object_at("/c/c", "/$ref/properties/c/$ref/properties/c/$dynamicRef/type");
        "dynamic reference, resource reached by a pointer"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/x", "$dynamicAnchor": "node", "type": "object", "properties": {"c": {"items": {"$id": "inner", "$ref": "middle"}}}, "$defs": {"middle": {"$id": "middle", "$dynamicRef": "leaf#node"}, "leaf": {"$id": "leaf", "$dynamicAnchor": "node"}}}),
        &json!({"c": [1]}),
        &not_an_object_at("/c/0", "/properties/c/items/$ref/$dynamicRef/type");
        "dynamic reference behind a reference from a resource under items"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/x", "$dynamicAnchor": "node", "type": "object", "unevaluatedProperties": {"$id": "inner", "$dynamicRef": "middle#node"}, "$defs": {"middle": {"$id": "middle", "$dynamicAnchor": "node"}}}),
        &json!({"a": 1}),
        &json!([{
            "message": "Unevaluated properties are not allowed ('a' was unexpected)",
            "instancePath": "",
            "schemaPath": "/unevaluatedProperties",
            "evaluationPath": "/unevaluatedProperties",
            "absoluteKeywordLocation": "https://example.com/x#/unevaluatedProperties",
        }]);
        "dynamic reference in a resource under unevaluatedProperties"
    )]
    fn embedded_resource_keeps_the_enclosing_one_in_dynamic_scope(
        schema: &Value,
        instance: &Value,
        expected: &Value,
    ) {
        let validator = crate::validator_for(schema).expect("Valid schema");
        let errors: Vec<_> = validator
            .iter_errors(instance)
            .map(|error| reported_error(&error))
            .collect();
        assert_eq!(json!(errors), *expected);
        assert_eq!(
            validator
                .validate(instance)
                .err()
                .as_ref()
                .map(reported_error),
            expected.get(0).cloned()
        );
        assert_eq!(validator.is_valid(instance), errors.is_empty());
    }

    // A `$ref` from outside `x` to a resource `x` holds inline leaves `x` out of the dynamic scope.
    #[test_case(&json!({"d": {"c": 1}}); "number")]
    #[test_case(&json!({"d": {"c": {"c": 1}}}); "nested")]
    fn embedded_resource_reached_from_outside_its_holder(instance: &Value) {
        let validator = crate::validator_for(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/w",
            "properties": {"d": {"$ref": "inner"}},
            "$defs": {"x": {
                "$id": "x",
                "$dynamicAnchor": "node",
                "type": "object",
                "properties": {"c": {
                    "$id": "inner",
                    "$dynamicAnchor": "node",
                    "properties": {"c": {"$dynamicRef": "#node"}}
                }}
            }}
        }))
        .expect("Valid schema");
        assert_eq!(validator.iter_errors(instance).count(), 0);
        assert!(validator.is_valid(instance));
    }

    // A root registered under another URI than its `$id` is one resource, which a `$dynamicRef`
    // into it locates by its `$id`.
    #[test]
    fn dynamic_anchor_in_a_root_registered_under_another_uri() {
        let validator = crate::options()
            .with_base_uri("https://example.com/retrieved")
            .build(&json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "https://example.com/x",
                "properties": {"c": {"$dynamicRef": "#node"}},
                "$defs": {"n": {"$dynamicAnchor": "node", "type": "object"}}
            }))
            .expect("Valid schema");
        let errors: Vec<_> = validator
            .iter_errors(&json!({"c": 1}))
            .map(|error| reported_error(&error))
            .collect();
        assert_eq!(
            json!(errors),
            json!([{
                "message": "1 is not of type \"object\"",
                "instancePath": "/c",
                "schemaPath": "/$defs/n/type",
                "evaluationPath": "/properties/c/$dynamicRef/type",
                "absoluteKeywordLocation": "https://example.com/x#/$defs/n/type",
            }])
        );
    }

    // `strings` and `integers` both refer to `list`, whose items are what refers to it.
    #[test_case(
        &json!({"items": {"$dynamicRef": "#node"}});
        "in the resource"
    )]
    #[test_case(
        &json!({"items": {"$dynamicRef": "#node"}, "default": {"$id": "http://[invalid"}});
        "beside an invalid $id in a value"
    )]
    #[test_case(
        &json!({"$ref": "#/held/list", "held": {"list": {"$id": "held", "items": {"$dynamicRef": "list#node"}}}});
        "below an $id outside of the keywords that hold schemas"
    )]
    fn dynamic_ref_of_a_shared_resource_follows_each_reference_to_it(list: &Value) {
        let mut list = list.clone();
        list["$id"] = json!("list");
        list["$dynamicAnchor"] = json!("node");
        let validator = crate::validator_for(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            "properties": {"strings": {"$ref": "strings"}, "integers": {"$ref": "integers"}},
            "$defs": {
                "strings": {"$id": "strings", "$dynamicAnchor": "node", "$ref": "list", "type": ["array", "string"]},
                "integers": {"$id": "integers", "$dynamicAnchor": "node", "$ref": "list", "type": ["array", "integer"]},
                "list": list
            }
        }))
        .expect("Valid schema");
        for (instance, expected) in [
            (json!({"strings": ["a"], "integers": [1]}), true),
            (json!({"strings": [1]}), false),
            (json!({"integers": ["a"]}), false),
        ] {
            assert_eq!(validator.is_valid(&instance), expected, "{instance}");
        }
    }

    #[test_case("$ref"; "ref")]
    #[test_case("$dynamicRef"; "dynamic ref")]
    fn malformed(keyword: &str) {
        tests_util::assert_compile_error(
            &json!({keyword: 5}),
            "5 is not of type \"string\"",
            &format!("/{keyword}"),
        );
    }

    #[test_case(crate::Draft::Draft7, "$ref"; "draft 7 ref")]
    #[test_case(crate::Draft::Draft201909, "$recursiveRef"; "2019-09 recursive ref")]
    fn malformed_in_earlier_drafts(draft: crate::Draft, keyword: &str) {
        tests_util::assert_compile_error_with(
            &crate::options().with_draft(draft),
            &json!({keyword: 5}),
            "5 is not of type \"string\"",
            &format!("/{keyword}"),
        );
    }
}
