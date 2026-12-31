use super::super::{errors::invalid_keyword_value_expression, CompileContext, CompiledExpr};
use crate::codegen::emit::ValueEmitter;
use jsonschema_graph::keyword_value;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde_json::Value;

pub(crate) fn compile<E: ValueEmitter>(ctx: &CompileContext<'_, E>, value: &Value) -> CompiledExpr {
    let err_instance = E::err_instance(format_ident!("instance"));
    if let Err(error) = keyword_value::number("multipleOf", value) {
        return invalid_keyword_value_expression(error);
    }
    let check = generate_multiple_of_check(value);
    let schema_path = ctx.schema_path_for_keyword("multipleOf");

    #[cfg(not(feature = "arbitrary-precision"))]
    let error_expr = {
        let divisor = value.as_f64().expect("multipleOf is a JSON number");
        quote! { __err::multiple_of(#schema_path, __path.into(), #err_instance, #divisor) }
    };

    #[cfg(feature = "arbitrary-precision")]
    let error_expr = {
        // Preserve the divisor's JSON representation so the message matches the runtime:
        // an integer `multipleOf` renders as `2`, not `2.0`.
        let limit_value = if requires_arbitrary_precision_path(value) {
            let value_json = serde_json::to_string(value).unwrap();
            quote! {
                {
                    static MULTIPLE_OF: __Lazy<__sj::Value> =
                        __Lazy::new(|| __sj::from_str(#value_json).expect("multipleOf"));
                    MULTIPLE_OF.clone()
                }
            }
        } else {
            let unsigned = value
                .as_u64()
                .expect("multipleOf below the safe-integer bound is a positive u64");
            quote! { __sj::Value::Number(__sj::Number::from(#unsigned)) }
        };
        quote! { __err::multiple_of(#schema_path, __path.into(), #err_instance, #limit_value) }
    };

    CompiledExpr::from_check_and_error(check, error_expr)
}

fn generate_multiple_of_check(value: &Value) -> TokenStream {
    #[cfg(feature = "arbitrary-precision")]
    if requires_arbitrary_precision_path(value) {
        let limit_literal = value.to_string();
        return quote! {
            __num::check_compiled_multiple_of(
                n,
                #limit_literal
            )
        };
    }

    #[cfg(not(feature = "arbitrary-precision"))]
    if let Some(whole) = value.as_u64().filter(|whole| *whole > 1u64 << 53) {
        return quote! { __num::is_multiple_of_whole(n, #whole) };
    }

    let divisor = value.as_f64().expect("multipleOf is a finite JSON number");
    if divisor.fract() == 0.0 {
        quote! { __num::is_multiple_of_integer(n, #divisor) }
    } else {
        quote! { __num::is_multiple_of_float(n, #divisor) }
    }
}

#[cfg(feature = "arbitrary-precision")]
fn requires_arbitrary_precision_path(value: &Value) -> bool {
    const MAX_SAFE_INTEGER: u64 = 1u64 << 53;
    if let Some(value) = value.as_u64() {
        return value > MAX_SAFE_INTEGER;
    }
    true
}
