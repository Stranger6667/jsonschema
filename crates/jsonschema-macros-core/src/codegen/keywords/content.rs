use crate::codegen::emit::ValueEmitter;
use jsonschema_graph::keyword_value;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde_json::{Map, Value};

use super::super::{errors::invalid_keyword_value_expression, CompileContext, CompiledExpr};

// Helper fns mirror the runtime validator's default content maps.
fn builtin_encoding_fns(name: &str) -> Option<(TokenStream, TokenStream)> {
    let fns = match name {
        "base64" => (
            quote! { __content::is_base64 },
            quote! { __content::from_base64 },
        ),
        "base64url" => (
            quote! { __content::is_base64url },
            quote! { __content::from_base64url },
        ),
        "base32" => (
            quote! { __content::is_base32 },
            quote! { __content::from_base32 },
        ),
        "base32hex" => (
            quote! { __content::is_base32hex },
            quote! { __content::from_base32hex },
        ),
        "base16" => (
            quote! { __content::is_base16 },
            quote! { __content::from_base16 },
        ),
        _ => return None,
    };
    Some(fns)
}

/// `(check, convert)` fns for an encoding: user-configured first, then builtins.
fn resolve_encoding<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    name: &str,
) -> Option<(TokenStream, TokenStream)> {
    if let Some((check, convert)) = ctx.config.content_encodings.get(name) {
        return Some((check.clone(), convert.clone()));
    }
    builtin_encoding_fns(name)
}

/// Check fn for a media type: user-configured first, then builtins.
fn resolve_media_type<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    name: &str,
) -> Option<TokenStream> {
    if let Some(check) = ctx.config.content_media_types.get(name) {
        return Some(check.clone());
    }
    (name == "application/json").then(|| quote! { __content::is_json })
}

/// Whether the runtime knows `contentMediaType` written as `value`.
pub(crate) fn checks_media_type<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    value: &Value,
) -> bool {
    value
        .as_str()
        .is_some_and(|media_name| resolve_media_type(ctx, media_name).is_some())
}

/// Whether the runtime knows `contentEncoding` written as `value`.
pub(crate) fn checks_encoding<E: ValueEmitter>(ctx: &CompileContext<'_, E>, value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|encoding_name| resolve_encoding(ctx, encoding_name).is_some())
}

pub(crate) fn compile<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    schema: &Map<String, Value>,
) -> Option<CompiledExpr> {
    let err_instance = E::err_instance(format_ident!("instance"));
    let media_type = match schema.get("contentMediaType") {
        Some(media_value) => {
            let media_name = match keyword_value::string(media_value) {
                Ok(media_name) => media_name,
                Err(error) => return Some(invalid_keyword_value_expression(error)),
            };
            resolve_media_type(ctx, media_name).map(|media_check| (media_name, media_check))
        }
        None => None,
    };
    // Mirrors the runtime dispatch: a supported `contentMediaType` owns the combined case, and
    // `contentEncoding` beside any other media type is checked alone.
    if let Some((media_name, media_check)) = media_type {
        let media_path = ctx.schema_path_for_keyword("contentMediaType");
        if let Some(encoding_value) = schema.get("contentEncoding") {
            let encoding_name = match keyword_value::string(encoding_value) {
                Ok(encoding_name) => encoding_name,
                Err(error) => return Some(invalid_keyword_value_expression(error)),
            };
            let (_, convert) = resolve_encoding(ctx, encoding_name)?;
            let encoding_path = ctx.schema_path_for_keyword("contentEncoding");
            Some(CompiledExpr::from_first_error(
                quote! {
                    match #convert(s) {
                        Ok(Some(__decoded)) => #media_check(&__decoded),
                        _ => false,
                    }
                },
                quote! {
                    match #convert(s) {
                        Ok(Some(__decoded)) => {
                            if !#media_check(&__decoded) {
                                break '__first_error Some(__err::content_media_type(
                                    #media_path, __path.into(), #err_instance, #media_name,
                                ));
                            }
                        }
                        Ok(None) => {
                            break '__first_error Some(__err::content_encoding(
                                #encoding_path, __path.into(), #err_instance, #encoding_name,
                            ));
                        }
                        Err(__err) => {
                            break '__first_error Some(__err::content_conversion(
                                #encoding_path, __path.into(), #err_instance, __err,
                            ));
                        }
                    }
                },
            ))
        } else {
            Some(CompiledExpr::from_first_error(
                quote! { #media_check(s) },
                quote! {
                    if !#media_check(s) {
                        break '__first_error Some(__err::content_media_type(
                            #media_path, __path.into(), #err_instance, #media_name,
                        ));
                    }
                },
            ))
        }
    } else if let Some(encoding_value) = schema.get("contentEncoding") {
        let encoding_name = match keyword_value::string(encoding_value) {
            Ok(encoding_name) => encoding_name,
            Err(error) => return Some(invalid_keyword_value_expression(error)),
        };
        let (check, _) = resolve_encoding(ctx, encoding_name)?;
        let encoding_path = ctx.schema_path_for_keyword("contentEncoding");
        Some(CompiledExpr::from_first_error(
            quote! { #check(s) },
            quote! {
                if !#check(s) {
                    break '__first_error Some(__err::content_encoding(
                        #encoding_path, __path.into(), #err_instance, #encoding_name,
                    ));
                }
            },
        ))
    } else {
        None
    }
}
