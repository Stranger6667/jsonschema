use super::super::{compile_schema, CompileContext, CompiledExpr};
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
    // Without branches only `evaluate` applies the condition, but the `$ref` targets it re-enters
    // are known only while they compile.
    if then_schema.is_none() && else_schema.is_none() && !ctx.config.methods.evaluate {
        return None;
    }

    let if_check = ctx.with_schema_path_segment("if", |ctx| compile_schema(ctx, if_schema));
    let then_check =
        then_schema.map(|s| ctx.with_schema_path_segment("then", |ctx| compile_schema(ctx, s)));
    let else_check =
        else_schema.map(|s| ctx.with_schema_path_segment("else", |ctx| compile_schema(ctx, s)));

    // A present branch that is trivially true adds no constraint; when every
    // present branch is trivial the whole keyword is a no-op.
    let then_trivial = then_check
        .as_ref()
        .is_none_or(CompiledExpr::is_trivially_true);
    let else_trivial = else_check
        .as_ref()
        .is_none_or(CompiledExpr::is_trivially_true);
    if then_trivial && else_trivial {
        return None;
    }

    let if_is_valid = if_check.is_valid_token_stream();
    let holds = if ctx.may_reach_unfinished_matches() {
        let schema_path = ctx.schema_path_for_keyword("if");
        quote! { __unfinished::condition(#schema_path, __path, || #if_is_valid) }
    } else {
        if_is_valid.clone()
    };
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
        quote! { if #holds { #then_errors } else { #else_errors } },
    ))
}
