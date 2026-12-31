use super::super::{
    errors::{invalid_keyword_value_expression, invalid_schema_expression},
    CompileContext, CompiledExpr,
};
use crate::{codegen::emit::ValueEmitter, written_numbers::WrittenNumbers};
use jsonschema_graph::keyword_value;
use jsonschema_value::numeric::float_to_u64;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde_json::{Number, Value};

const MAX_SAFE_INTEGER: u64 = 1 << 53;

pub(crate) fn compile<E: ValueEmitter>(ctx: &CompileContext<'_, E>, value: &Value) -> CompiledExpr {
    let err_instance = E::err_instance(format_ident!("instance"));
    let number = match keyword_value::number("multipleOf", value) {
        Ok(number) => number,
        Err(error) => return invalid_keyword_value_expression(error),
    };
    let numbers = &ctx.config.numbers;
    if let Some(digits) = numbers.digits(number) {
        // Below the smallest float
        if float(numbers, number) == 0.0 {
            return invalid_schema_expression(&format!(
                "{digits} is less than or equal to the minimum of 0"
            ));
        }
    }
    let check = generate_multiple_of_check(numbers, number);
    let schema_path = ctx.schema_path_for_keyword("multipleOf");

    #[cfg(not(feature = "arbitrary-precision"))]
    let error_expr = {
        let divisor = float(numbers, number);
        quote! { __err::multiple_of(#schema_path, __path.into(), #err_instance, #divisor) }
    };

    #[cfg(feature = "arbitrary-precision")]
    let error_expr = {
        // Preserve the divisor's JSON representation so the message matches the runtime:
        // an integer `multipleOf` renders as `2`, not `2.0`.
        let limit_value = if requires_arbitrary_precision_path(number) {
            let value_json = numbers.to_json(value);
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

#[allow(clippy::cast_precision_loss)]
fn generate_multiple_of_check(numbers: &WrittenNumbers, divisor: &Number) -> TokenStream {
    #[cfg(feature = "arbitrary-precision")]
    if requires_arbitrary_precision_path(divisor) {
        let limit_literal = divisor.to_string();
        return quote! {
            __num::check_compiled_multiple_of(
                n,
                #limit_literal
            )
        };
    }

    let float = float(numbers, divisor);
    let whole = divisor.as_u64().or_else(|| {
        float_to_u64(float)
            .filter(|whole| *whole <= MAX_SAFE_INTEGER && numbers.digits(divisor).is_none())
    });
    if let Some(whole) = whole {
        quote! { __num::is_multiple_of_whole(n, #whole) }
    } else {
        let digits = numbers.text(divisor);
        quote! { __num::is_multiple_of_written(n, #float, #digits) }
    }
}

fn float(numbers: &WrittenNumbers, divisor: &Number) -> f64 {
    numbers
        .float(divisor)
        .expect("multipleOf is a finite JSON number")
}

#[cfg(feature = "arbitrary-precision")]
fn requires_arbitrary_precision_path(divisor: &Number) -> bool {
    divisor
        .as_u64()
        .is_none_or(|divisor| divisor > MAX_SAFE_INTEGER)
}
