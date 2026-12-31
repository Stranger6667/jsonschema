use proc_macro2::TokenStream;
use quote::quote;
use serde_json::Number;

use crate::written_numbers::WrittenNumbers;

#[derive(Clone, Copy)]
pub(crate) enum ComparisonOp {
    Lt,
    Lte,
    Gt,
    Gte,
}

pub(crate) fn generate_numeric_check(
    numbers: &WrittenNumbers,
    op: ComparisonOp,
    number: &Number,
) -> TokenStream {
    let (compare, op) = match op {
        ComparisonOp::Lt => (quote! { lt }, quote! { Lt }),
        ComparisonOp::Lte => (quote! { le }, quote! { Lte }),
        ComparisonOp::Gt => (quote! { gt }, quote! { Gt }),
        ComparisonOp::Gte => (quote! { ge }, quote! { Gte }),
    };
    if let Some(unsigned) = number.as_u64() {
        quote! { __num::#compare(n, #unsigned) }
    } else if let Some(signed) = number.as_i64() {
        quote! { __num::#compare(n, #signed) }
    } else {
        let digits = numbers.text(number);
        let limit = match numbers.float(number) {
            Some(float) => quote! { #float },
            None if digits.starts_with('-') => quote! { f64::NEG_INFINITY },
            None => quote! { f64::INFINITY },
        };
        quote! { __num::check_written_bound(n, __num::BoundOp::#op, #limit, #digits) }
    }
}
