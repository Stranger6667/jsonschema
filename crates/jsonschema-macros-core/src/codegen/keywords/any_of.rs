use super::super::{
    compile_schema,
    errors::{invalid_schema_non_empty_array_expression, invalid_schema_type_expression},
    CompileContext, CompiledExpr,
};
use crate::codegen::emit::ValueEmitter;
use quote::{format_ident, quote};
use serde_json::Value;

pub(crate) fn compile<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    value: &Value,
) -> CompiledExpr {
    let err_instance = E::err_instance(format_ident!("instance"));
    let Some(schemas) = value.as_array() else {
        return invalid_schema_type_expression(value, &["array"]);
    };
    if schemas.is_empty() {
        return invalid_schema_non_empty_array_expression();
    }
    let compiled: Vec<_> = ctx.with_schema_path_segment("anyOf", |ctx| {
        schemas
            .iter()
            .enumerate()
            .map(|(idx, schema)| {
                ctx.with_schema_path_segment(&idx.to_string(), |ctx| {
                    ctx.in_own_function(|ctx| compile_schema(ctx, schema))
                })
            })
            .collect()
    });
    if compiled.iter().any(CompiledExpr::is_trivially_true) {
        return CompiledExpr::always_true();
    }

    let branch_helpers: Vec<_> = compiled
        .iter()
        .map(|branch| ctx.register_branch_helper(branch))
        .collect();
    let schema_path = ctx.schema_path_for_keyword("anyOf");
    let is_valid_checks = branch_helpers.iter().map(|helper| &helper.is_valid);
    let is_valid = quote! { (#(#is_valid_checks)||*) };
    let branch_collectors: Vec<_> = branch_helpers
        .iter()
        .map(|helper| &helper.collect_errors)
        .collect();
    let branch_count = branch_collectors.len();

    CompiledExpr::from_first_error(
        is_valid.clone(),
        quote! {
            if !(#is_valid) {
                let mut __context = Vec::with_capacity(#branch_count);
                #({
                    let mut __branch_errors = __err::Errors::new(false);
                    let _ = #branch_collectors(instance, __path, &mut __branch_errors);
                    __context.push(__branch_errors.into_vec());
                })*
                break '__first_error Some(__err::any_of(
                    #schema_path, __path.into(), #err_instance, __context,
                ));
            }
        },
    )
}
