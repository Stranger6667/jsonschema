use super::super::{errors::invalid_keyword_value_expression, CompileContext, CompiledExpr};
use crate::codegen::emit::ValueEmitter;
use jsonschema_graph::keyword_value;
use quote::{format_ident, quote};
use serde_json::Value;

pub(crate) fn compile<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    value: &Value,
) -> Option<CompiledExpr> {
    let err_instance = E::err_instance(format_ident!("instance"));
    let is_unique = E::array_is_unique(format_ident!("arr"));
    match keyword_value::boolean(value) {
        Ok(true) => {
            let schema_path = ctx.schema_path_for_keyword("uniqueItems");
            Some(CompiledExpr::from_first_error(
                is_unique.clone(),
                quote! {
                    if !#is_unique {
                        break '__first_error Some(__err::unique_items(
                            #schema_path, __path.into(), #err_instance,
                        ));
                    }
                },
            ))
        }
        Ok(false) => None,
        Err(error) => Some(invalid_keyword_value_expression(error)),
    }
}
