use crate::codegen::emit::ValueEmitter;
use jsonschema_value::types::JsonType;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde_json::Value;

use super::super::{dispatch::build_type_error_expr, CompileContext, CompiledExpr};

/// Match pattern for a type checked by its JSON type alone.
/// `None` for "number"/"integer", whose checks include an integer sub-guard.
pub(crate) fn simple_type_pattern<E: ValueEmitter>(ty: JsonType) -> Option<TokenStream> {
    Some(match ty {
        JsonType::String => E::pattern_string(),
        JsonType::Boolean => E::pattern_boolean(),
        JsonType::Null => E::pattern_null(),
        JsonType::Array => E::pattern_array(),
        JsonType::Object => E::pattern_object(),
        JsonType::Number | JsonType::Integer => return None,
    })
}

fn wrap_type_check(is_valid: &TokenStream, error_expr: &TokenStream) -> CompiledExpr {
    CompiledExpr::from_check_and_error(is_valid.clone(), error_expr.clone())
}

/// The check for a `type` that `keyword_value::types` takes.
pub(crate) fn compile<E: ValueEmitter>(ctx: &CompileContext<'_, E>, value: &Value) -> CompiledExpr {
    let schema_path = ctx.schema_path_for_keyword("type");
    let named = |name: &Value| name.as_str().and_then(|name| name.parse().ok());

    match value {
        Value::Array(names) => {
            let types: Vec<JsonType> = names.iter().filter_map(named).collect();
            if let &[ty] = types.as_slice() {
                return generate_type_check(ctx, ty, &schema_path);
            }

            let has_integer = types.contains(&JsonType::Integer);
            let has_number = types.contains(&JsonType::Number);

            if has_integer || has_number {
                // Bare (non-block) arms, so each carries its own trailing comma: `type_match`
                // concatenates arms with no separator.
                let number_arm = if has_number {
                    let pattern = E::pattern_number();
                    quote! { #pattern => true, }
                } else {
                    let pattern = E::pattern_number_binding();
                    let integer_check = E::integer_number_guard(ctx.draft);
                    quote! { #pattern => #integer_check, }
                };
                let mut arms = vec![number_arm];
                for &ty in &types {
                    if let Some(pattern) = simple_type_pattern::<E>(ty) {
                        arms.push(quote! { #pattern => true, });
                    }
                }
                arms.push(quote! { _ => false, });
                wrap_type_check(
                    &E::type_match(format_ident!("instance"), arms),
                    &build_type_error_expr::<E>(value, &schema_path),
                )
            } else {
                let patterns: Vec<TokenStream> = types
                    .iter()
                    .filter_map(|&ty| simple_type_pattern::<E>(ty))
                    .collect();
                wrap_type_check(
                    &E::type_matches(patterns),
                    &build_type_error_expr::<E>(value, &schema_path),
                )
            }
        }
        name => named(name).map_or_else(CompiledExpr::always_true, |ty| {
            generate_type_check(ctx, ty, &schema_path)
        }),
    }
}

fn generate_type_check<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    ty: JsonType,
    schema_path: &str,
) -> CompiledExpr {
    let is_valid = match ty {
        JsonType::String => E::instance_is_string(),
        JsonType::Number => E::instance_is_number(),
        JsonType::Integer => E::instance_is_integer(ctx.draft),
        JsonType::Boolean => E::instance_is_boolean(),
        JsonType::Null => E::instance_is_null(),
        JsonType::Array => E::instance_is_array(),
        JsonType::Object => E::instance_is_object(),
    };
    let error_expr = build_type_error_expr::<E>(&Value::from(ty.as_str()), schema_path);
    wrap_type_check(&is_valid, &error_expr)
}
