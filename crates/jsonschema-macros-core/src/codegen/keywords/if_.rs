use super::super::{compile_schema, evaluation::references, CompileContext, CompiledExpr};
use crate::codegen::emit::ValueEmitter;
use quote::quote;
use serde_json::{Map, Value};

pub(crate) fn compile<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    parent: &Map<String, Value>,
    if_schema: &Value,
) -> Option<CompiledExpr> {
    let then_schema = parent.get("then");
    let else_schema = parent.get("else");
    if then_schema.is_none() && else_schema.is_none() {
        return None;
    }

    let if_check = ctx.with_schema_path_segment("if", |ctx| compile_schema(ctx, if_schema));
    let then_check =
        then_schema.map(|s| ctx.with_schema_path_segment("then", |ctx| compile_schema(ctx, s)));
    let else_check =
        else_schema.map(|s| ctx.with_schema_path_segment("else", |ctx| compile_schema(ctx, s)));

    // A present branch that is trivially true adds no constraint; when every
    // present branch is trivial the whole keyword is a no-op, unless `if` may loop, which the run
    // reports.
    let then_trivial = then_check
        .as_ref()
        .is_none_or(CompiledExpr::is_trivially_true);
    let else_trivial = else_check
        .as_ref()
        .is_none_or(CompiledExpr::is_trivially_true);
    let may_loop = !ctx.same_instance_ref_targets.is_empty() && references(if_schema);
    if then_trivial && else_trivial && !may_loop {
        return None;
    }

    let if_is_valid = if_check.is_valid_token_stream();
    let then_is_valid = then_check
        .as_ref()
        .map_or_else(|| quote! { true }, CompiledExpr::is_valid_token_stream);
    let else_is_valid = else_check
        .as_ref()
        .map_or_else(|| quote! { true }, CompiledExpr::is_valid_token_stream);
    let then_errors = then_check
        .as_ref()
        .map_or_else(|| quote! {}, |check| check.errors.as_token_stream());
    let else_errors = else_check
        .as_ref()
        .map_or_else(|| quote! {}, |check| check.errors.as_token_stream());

    Some(CompiledExpr::with_errors(
        quote! { if #if_is_valid { #then_is_valid } else { #else_is_valid } },
        quote! { if #if_is_valid { #then_errors } else { #else_errors } },
    ))
}
