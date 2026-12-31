use super::super::{
    analyze_pattern, compile_regex_match, errors::invalid_keyword_value_expression,
    translate_and_validate_regex, CompileContext, CompiledExpr, RegexSite,
};
use crate::codegen::emit::ValueEmitter;
use jsonschema_graph::keyword_value;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde_json::Value;

fn pattern_check<E: ValueEmitter>(
    schema_path: &str,
    pattern: &str,
    check: TokenStream,
    located_check: Option<&TokenStream>,
) -> CompiledExpr {
    let err_instance = E::err_instance(format_ident!("instance"));
    let validate_check = located_check.unwrap_or(&check);
    let first_error = quote! {
        if !(#validate_check) {
            break '__first_error Some(__err::pattern(
                #schema_path, __path.into(), #err_instance, #pattern,
            ));
        }
    };
    CompiledExpr::from_first_error(check, first_error)
}

pub(crate) fn compile<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    value: &Value,
) -> CompiledExpr {
    let pattern = match keyword_value::string(value) {
        Ok(pattern) => pattern,
        Err(error) => return invalid_keyword_value_expression(error),
    };
    let schema_path = ctx.schema_path_for_keyword("pattern");
    match analyze_pattern(ctx, pattern) {
        Some(jsonschema_regex::PatternAnalysis::Prefix(prefix)) => {
            let prefix: &str = prefix.as_ref();
            pattern_check::<E>(
                &schema_path,
                pattern,
                quote! { s.starts_with(#prefix) },
                None,
            )
        }
        Some(jsonschema_regex::PatternAnalysis::Exact(exact)) => {
            let exact: &str = exact.as_ref();
            pattern_check::<E>(&schema_path, pattern, quote! { s == #exact }, None)
        }
        Some(jsonschema_regex::PatternAnalysis::Alternation(alts)) => {
            let alts: Vec<&str> = alts.iter().map(String::as_str).collect();
            let instance_as_str = E::string_as_str(format_ident!("s"));
            pattern_check::<E>(
                &schema_path,
                pattern,
                quote! { matches!(#instance_as_str, #(#alts)|*) },
                None,
            )
        }
        Some(jsonschema_regex::PatternAnalysis::NoWhitespace) => pattern_check::<E>(
            &schema_path,
            pattern,
            quote! { !__re::contains_ecma_whitespace(s) },
            None,
        ),
        None => match translate_and_validate_regex(ctx, "pattern", pattern) {
            Ok(regex) => {
                let mut site = RegexSite {
                    schema_path: &schema_path,
                    located: false,
                };
                let check = compile_regex_match(ctx, &regex, &quote! { s }, &site);
                site.located = true;
                let located_check = compile_regex_match(ctx, &regex, &quote! { s }, &site);
                pattern_check::<E>(&schema_path, pattern, check, Some(&located_check))
            }
            Err(error) => error,
        },
    }
}
