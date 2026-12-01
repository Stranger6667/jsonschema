use super::super::{
    errors::{invalid_schema_exclusive_minimum_expression, invalid_schema_type_expression},
    CompileContext, CompiledExpr,
};
use crate::codegen::emit::ValueEmitter;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde_json::Value;

pub(crate) fn compile<E: ValueEmitter>(ctx: &CompileContext<'_, E>, value: &Value) -> CompiledExpr {
    let err_instance = E::err_instance(format_ident!("instance"));
    let check = generate_multiple_of_check(value);

    // For an invalid `multipleOf` value the check is a compile error.
    if !value.is_number() || !is_strictly_positive_number(value) {
        return CompiledExpr::from_error(check);
    }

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
    if !value.is_number() {
        return invalid_schema_type_expression(value, &["number"]).into_token_stream();
    }
    if !is_strictly_positive_number(value) {
        return invalid_schema_exclusive_minimum_expression(value, "0").into_token_stream();
    }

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

fn is_strictly_positive_number(value: &Value) -> bool {
    let number = value.as_number().expect("multipleOf is a JSON number");
    if let Some(unsigned) = number.as_u64() {
        return unsigned > 0;
    }
    if let Some(signed) = number.as_i64() {
        return signed > 0;
    }
    // The written digits, not `as_f64`: a tiny positive number reads as `0.0` there.
    let raw = number.to_string();
    if raw.starts_with('-') {
        return false;
    }
    raw.split(['e', 'E']).next().is_some_and(|significand| {
        significand
            .bytes()
            .any(|byte| byte.is_ascii_digit() && byte != b'0')
    })
}

#[cfg(feature = "arbitrary-precision")]
fn requires_arbitrary_precision_path(value: &Value) -> bool {
    const MAX_SAFE_INTEGER: u64 = 1u64 << 53;
    if let Some(value) = value.as_u64() {
        return value > MAX_SAFE_INTEGER;
    }
    true
}
