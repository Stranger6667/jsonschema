use crate::codegen::emit::ValueEmitter;
use jsonschema_graph::keyword_value;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use referencing::Draft;
use serde_json::Value;

use super::super::{
    draft::DraftExt, errors::invalid_keyword_value_expression, CompileContext, CompiledExpr,
};
use crate::context::{PatternEngineConfig, PatternSyntaxConfig, UriFormatCache};

fn validates_formats_by_default(draft: Draft) -> bool {
    matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7)
}

impl<E: ValueEmitter> CompileContext<'_, E> {
    pub(crate) fn validates_formats(&self) -> bool {
        self.config.validate_formats.unwrap_or_else(|| {
            self.asserts_formats_by_dialect() || validates_formats_by_default(self.draft)
        })
    }

    fn are_unknown_formats_ignored(&self) -> bool {
        !self.asserts_formats_by_dialect() && self.config.ignore_unknown_formats
    }
}

fn format_check<E: ValueEmitter>(
    schema_path: &str,
    format_name: &str,
    check: TokenStream,
) -> CompiledExpr {
    let err_instance = E::err_instance(format_ident!("instance"));
    let first_error = quote! {
        if !(#check) {
            break '__first_error Some(__err::format(
                #schema_path, __path.into(), #err_instance, #format_name,
            ));
        }
    };
    CompiledExpr::from_first_error(check, first_error)
}

fn compile_email_options_argument<E: ValueEmitter>(ctx: &CompileContext<'_, E>) -> TokenStream {
    let Some(options) = ctx.config.email_options else {
        return quote! { None };
    };

    let mut expr = quote! { jsonschema::EmailOptions::default() };
    if let Some(minimum_sub_domains) = options.minimum_sub_domains {
        expr = quote! { #expr.with_minimum_sub_domains(#minimum_sub_domains) };
    }
    if options.no_minimum_sub_domains {
        expr = quote! { #expr.with_no_minimum_sub_domains() };
    }
    if options.required_tld {
        expr = quote! { #expr.with_required_tld() };
    }
    if let Some(allow_domain_literal) = options.allow_domain_literal {
        expr = if allow_domain_literal {
            quote! { #expr.with_domain_literal() }
        } else {
            quote! { #expr.without_domain_literal() }
        };
    }
    if let Some(allow_display_text) = options.allow_display_text {
        expr = if allow_display_text {
            quote! { #expr.with_display_text() }
        } else {
            quote! { #expr.without_display_text() }
        };
    }

    quote! { Some(&(#expr)) }
}

/// Whether the configured regex engine compiles `s` unchanged.
fn engine_accepts(options: PatternEngineConfig) -> TokenStream {
    let limit =
        |limit: Option<usize>| limit.map_or_else(|| quote! { None }, |n| quote! { Some(#n) });
    match options {
        PatternEngineConfig::FancyRegex {
            backtrack_limit,
            size_limit,
            dfa_size_limit,
        } => {
            let (backtrack_limit, size_limit, dfa_size_limit) = (
                limit(backtrack_limit),
                limit(size_limit),
                limit(dfa_size_limit),
            );
            quote! {
                __fmt::is_valid_fancy_regex_engine_regex(
                    s, #backtrack_limit, #size_limit, #dfa_size_limit,
                )
            }
        }
        PatternEngineConfig::Regex {
            size_limit,
            dfa_size_limit,
        } => {
            let (size_limit, dfa_size_limit) = (limit(size_limit), limit(dfa_size_limit));
            quote! { __fmt::is_valid_regex_engine_regex(s, #size_limit, #dfa_size_limit) }
        }
    }
}

fn compile_builtin_format_check<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    format_name: &str,
) -> Option<TokenStream> {
    let draft = ctx.draft;
    match format_name {
        "date" => Some(quote! { __fmt::is_valid_date(s) }),
        "date-time" => Some(quote! { __fmt::is_valid_datetime(s) }),
        "duration" if draft.supports_draft201909_plus_formats() => {
            Some(quote! { __fmt::is_valid_duration(s) })
        }
        "email" => {
            let options = compile_email_options_argument(ctx);
            Some(quote! {
                __fmt::is_valid_email_with_options(s, #options)
            })
        }
        "hostname" if matches!(draft, Draft::Draft4 | Draft::Draft6) => {
            Some(quote! { __fmt::is_valid_hostname_rfc1034(s) })
        }
        "hostname" => Some(quote! { __fmt::is_valid_hostname(s) }),
        "idn-email" => {
            let options = compile_email_options_argument(ctx);
            Some(quote! {
                __fmt::is_valid_idn_email_with_options(s, #options)
            })
        }
        "idn-hostname" if draft.supports_draft7_plus_formats() => {
            Some(quote! { __fmt::is_valid_idn_hostname(s) })
        }
        "ipv4" => Some(quote! { __fmt::is_valid_ipv4(s) }),
        "ipv6" => Some(quote! { __fmt::is_valid_ipv6(s) }),
        "iri" if draft.supports_draft7_plus_formats() => Some(quote! { __fmt::is_valid_iri(s) }),
        "iri-reference" if draft.supports_draft7_plus_formats() => {
            Some(quote! { __fmt::is_valid_iri_reference(s) })
        }
        "json-pointer" if draft.supports_draft6_plus_formats() => {
            Some(quote! { __fmt::is_valid_json_pointer(s) })
        }
        "regex" => Some(match ctx.config.pattern_syntax {
            PatternSyntaxConfig::Ecma262 => quote! { __fmt::is_valid_regex(s) },
            PatternSyntaxConfig::Engine => engine_accepts(ctx.config.pattern_options),
        }),
        "relative-json-pointer" if draft.supports_draft7_plus_formats() => {
            Some(quote! { __fmt::is_valid_relative_json_pointer(s) })
        }
        "time" => Some(quote! { __fmt::is_valid_time(s) }),
        "uri" => Some(quote! { __fmt::is_valid_uri(s) }),
        "uri-reference" if draft.supports_draft6_plus_formats() => {
            Some(quote! { __fmt::is_valid_uri_reference(s) })
        }
        "uri-template" if draft.supports_draft6_plus_formats() => {
            Some(quote! { __fmt::is_valid_uri_template(s) })
        }
        "uuid" if draft.supports_draft201909_plus_formats() => {
            Some(quote! { __fmt::is_valid_uuid(s) })
        }
        _ => None,
    }
}

pub(crate) fn format_emits_assertion<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    value: &Value,
) -> bool {
    let Some(format_name) = value.as_str() else {
        return true;
    };

    if !ctx.validates_formats() {
        return false;
    }

    if ctx.config.custom_formats.contains_key(format_name)
        || ctx.config.custom_number_formats.contains_key(format_name)
    {
        return true;
    }
    if compile_builtin_format_check(ctx, format_name).is_some() {
        return true;
    }
    !ctx.are_unknown_formats_ignored()
}

/// Whether `value` names a format registered with `number(...)`.
pub(crate) fn reads_numbers<E: ValueEmitter>(ctx: &CompileContext<'_, E>, value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|name| ctx.config.custom_number_formats.contains_key(name))
}

/// The check of a format registered with `number(...)`, where `n` holds the number.
pub(crate) fn compile_number<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    value: &Value,
) -> Option<CompiledExpr> {
    let format_name = value.as_str()?;
    if !ctx.validates_formats() {
        return None;
    }
    let check = ctx.config.custom_number_formats.get(format_name)?;
    let schema_path = ctx.schema_path_for_keyword("format");
    Some(format_check::<E>(
        &schema_path,
        format_name,
        quote! { #check(n) },
    ))
}

pub(crate) fn compile<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    value: &Value,
) -> Option<CompiledExpr> {
    let format_name = match keyword_value::string(value) {
        Ok(format_name) => format_name.as_str(),
        Err(error) => return Some(invalid_keyword_value_expression(error)),
    };

    if !ctx.validates_formats() {
        return None;
    }

    if ctx.config.custom_number_formats.contains_key(format_name) {
        return None;
    }

    let schema_path = ctx.schema_path_for_keyword("format");

    if let Some(custom_call_path) = ctx.config.custom_formats.get(format_name) {
        return Some(format_check::<E>(
            &schema_path,
            format_name,
            quote! { #custom_call_path(s) },
        ));
    }

    if let Some(validation_call) = compile_builtin_format_check(ctx, format_name) {
        if let Some(cache) = UriFormatCache::for_format(format_name) {
            ctx.uri_format_caches.insert(cache);
            let wrapper = format_ident!("__cached_{}", cache.base());
            return Some(format_check::<E>(
                &schema_path,
                format_name,
                quote! { #wrapper(s) },
            ));
        }
        return Some(format_check::<E>(
            &schema_path,
            format_name,
            validation_call,
        ));
    }

    if ctx.are_unknown_formats_ignored() {
        None
    } else {
        let message = if ctx.asserts_formats_by_dialect() {
            format!(
                "Unknown format: '{format_name}'. The meta-schema asserts formats, so unrecognized ones cannot be ignored. Register a check for it or disable format validation"
            )
        } else {
            format!(
                "Unknown format: '{format_name}'. Adjust configuration to ignore unrecognized formats"
            )
        };
        Some(CompiledExpr::from(quote! {{
            compile_error!(#message);
            false
        }}))
    }
}
