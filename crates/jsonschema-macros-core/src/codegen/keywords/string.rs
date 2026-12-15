use super::{
    super::{draft::DraftExt, parse_nonnegative_integer_keyword, CompileContext, CompiledExpr},
    compile_limit, content, format, pattern, Limit,
};
use crate::codegen::emit::ValueEmitter;
use quote::{format_ident, quote};
use serde_json::{Map, Value};

/// Compile all string-specific keywords.
pub(in super::super) fn compile<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    schema: &Map<String, Value>,
) -> CompiledExpr {
    let err_instance = E::err_instance(format_ident!("instance"));
    let mut items: Vec<CompiledExpr> = Vec::new();
    let validation_vocab_enabled = ctx.supports_validation_vocabulary();

    // Parse min/max length together to share the `len` binding when both are present.
    let min_length = if validation_vocab_enabled {
        schema
            .get("minLength")
            .map(|value| parse_nonnegative_integer_keyword(ctx.draft, value))
    } else {
        None
    };
    let max_length = if validation_vocab_enabled {
        schema
            .get("maxLength")
            .map(|value| parse_nonnegative_integer_keyword(ctx.draft, value))
    } else {
        None
    };

    match (&min_length, &max_length) {
        (Some(Ok(0)), Some(Ok(0))) => {
            let max_path = ctx.schema_path_for_keyword("maxLength");
            items.push(CompiledExpr::from_check_and_error(
                quote! { s.is_empty() },
                quote! {
                    __err::max_length(#max_path, __path.into(), #err_instance, 0)
                },
            ));
        }
        // Both report when `minLength` exceeds `maxLength`, which one first-error check cannot.
        (Some(Ok(min)), Some(Ok(max))) if min <= max => {
            let min_path = ctx.schema_path_for_keyword("minLength");
            let max_path = ctx.schema_path_for_keyword("maxLength");
            let min = proc_macro2::Literal::u64_unsuffixed(*min);
            let max = proc_macro2::Literal::u64_unsuffixed(*max);
            items.push(CompiledExpr::from_first_error(
                quote! { __str::length_within(s, #min, #max) },
                quote! {
                    if !__str::length_within(s, #min, #max) {
                        if __str::length(s) < #min {
                            break '__first_error Some(__err::min_length(
                                #min_path, __path.into(), #err_instance, #min,
                            ));
                        }
                        break '__first_error Some(__err::max_length(
                            #max_path, __path.into(), #err_instance, #max,
                        ));
                    }
                },
            ));
        }
        _ => {
            if matches!(&min_length, Some(Ok(1))) {
                let min_path = ctx.schema_path_for_keyword("minLength");
                items.push(CompiledExpr::from_check_and_error(
                    quote! { !s.is_empty() },
                    quote! {
                        __err::min_length(#min_path, __path.into(), #err_instance, 1)
                    },
                ));
            } else if let Some(value) = schema.get("minLength").filter(|_| validation_vocab_enabled)
            {
                items.push(compile_limit(
                    ctx,
                    value,
                    "minLength",
                    "min_length",
                    &Limit::Min,
                    |min| quote! { __str::length_within(s, #min, u64::MAX) },
                ));
            }
            if matches!(&max_length, Some(Ok(0))) {
                let max_path = ctx.schema_path_for_keyword("maxLength");
                items.push(CompiledExpr::from_check_and_error(
                    quote! { s.is_empty() },
                    quote! {
                        __err::max_length(#max_path, __path.into(), #err_instance, 0)
                    },
                ));
            } else if let Some(value) = schema.get("maxLength").filter(|_| validation_vocab_enabled)
            {
                items.push(compile_limit(
                    ctx,
                    value,
                    "maxLength",
                    "max_length",
                    &Limit::Max,
                    |max| quote! { __str::length_within(s, 0, #max) },
                ));
            }
        }
    }

    if validation_vocab_enabled {
        if let Some(value) = schema.get("pattern") {
            items.push(pattern::compile(ctx, value));
        }
    }

    if let Some(compiled) = schema
        .get("format")
        .and_then(|value| format::compile(ctx, value))
    {
        items.push(compiled);
    }

    if ctx.draft.supports_content_validation_keywords() {
        if let Some(compiled) = content::compile(ctx, schema) {
            items.push(compiled);
        }
    }

    CompiledExpr::combine_and(items)
}
