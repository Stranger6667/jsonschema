use super::super::{compile_schema, CompileContext, CompiledExpr};
use crate::codegen::emit::ValueEmitter;
use quote::{format_ident, quote};
use serde_json::Value;

pub(crate) fn compile<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    value: &Value,
) -> CompiledExpr {
    let err_instance = E::err_instance(format_ident!("instance"));
    let inner = ctx.with_schema_path_segment("not", |ctx| compile_schema(ctx, value));
    let schema_path = ctx.schema_path_for_keyword("not");
    let not_schema_json = serde_json::to_string(value).expect("Failed to serialize not schema");

    let report_error = quote! {
        static NOT_SCHEMA: __Lazy<::std::sync::Arc<__sj::Value>> =
            __Lazy::new(|| {
                ::std::sync::Arc::new(
                    __sj::from_str(#not_schema_json).expect("Failed to parse not schema"),
                )
            });
        break '__first_error Some(__err::not(
            #schema_path, __path.into(), #err_instance, &*NOT_SCHEMA,
        ));
    };

    if inner.is_trivially_true() {
        // `not: true` (or `{}`) rejects every instance; the error sits at `/not`.
        return CompiledExpr::from_first_error(quote! { false }, report_error);
    }
    let is_valid = inner.is_valid_token_stream();

    CompiledExpr::from_first_error(
        quote! { !(#is_valid) },
        quote! {
            if #is_valid {
                #report_error
            }
        },
    )
}
