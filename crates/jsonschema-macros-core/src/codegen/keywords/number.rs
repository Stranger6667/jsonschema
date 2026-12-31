use super::{
    super::{errors::invalid_keyword_value_expression, CompileContext, CompiledExpr},
    format,
    minmax::{self, ComparisonOp},
    multiple_of,
};
use crate::codegen::emit::ValueEmitter;
use jsonschema_graph::keyword_value;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use referencing::Draft;
use serde_json::{Map, Value};

/// Compile all number-specific keywords.
pub(in super::super) fn compile<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    schema: &Map<String, Value>,
) -> CompiledExpr {
    let mut items: Vec<CompiledExpr> = Vec::new();

    if matches!(ctx.draft, Draft::Draft4) {
        let minimum = schema.get("minimum");
        let maximum = schema.get("maximum");
        let mut is_exclusive = |keyword: &str, bound: Option<&Value>| {
            let value = bound.and_then(|_| schema.get(keyword));
            match value.map(keyword_value::boolean).transpose() {
                Ok(exclusive) => exclusive.unwrap_or(false),
                Err(error) => {
                    items.push(invalid_keyword_value_expression(error));
                    false
                }
            }
        };
        let exclusive_min = is_exclusive("exclusiveMinimum", minimum);
        let exclusive_max = is_exclusive("exclusiveMaximum", maximum);
        compile_inclusive_min_max(
            ctx,
            minimum.filter(|_| !exclusive_min),
            maximum.filter(|_| !exclusive_max),
            &mut items,
        );
        if let Some(value) = minimum.filter(|_| exclusive_min) {
            items.push(compile_exclusive_min(ctx, value, "exclusiveMinimum"));
        }
        if let Some(value) = maximum.filter(|_| exclusive_max) {
            items.push(compile_exclusive_max(ctx, value, "exclusiveMaximum"));
        }
    } else {
        compile_inclusive_min_max(
            ctx,
            schema.get("minimum"),
            schema.get("maximum"),
            &mut items,
        );
        if let Some(value) = schema.get("exclusiveMinimum") {
            items.push(compile_exclusive_min(ctx, value, "exclusiveMinimum"));
        }
        if let Some(value) = schema.get("exclusiveMaximum") {
            items.push(compile_exclusive_max(ctx, value, "exclusiveMaximum"));
        }
    }

    if let Some(value) = schema.get("multipleOf") {
        items.push(multiple_of::compile(ctx, value));
    }

    if let Some(compiled) = schema
        .get("format")
        .and_then(|value| format::compile_number(ctx, value))
    {
        items.push(compiled);
    }

    CompiledExpr::combine_and(items)
}

fn compile_min<E: ValueEmitter>(ctx: &CompileContext<'_, E>, value: &Value) -> CompiledExpr {
    compile_bound(ctx, value, ComparisonOp::Gte, "minimum")
}

fn compile_max<E: ValueEmitter>(ctx: &CompileContext<'_, E>, value: &Value) -> CompiledExpr {
    compile_bound(ctx, value, ComparisonOp::Lte, "maximum")
}

fn compile_inclusive_min_max<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    minimum: Option<&Value>,
    maximum: Option<&Value>,
    items: &mut Vec<CompiledExpr>,
) {
    if let (Some(min_value), Some(max_value)) = (minimum, maximum) {
        if let Some(folded) = compile_equal_bounds(ctx, min_value, max_value) {
            items.push(folded);
            return;
        }
    }
    if let Some(value) = minimum {
        items.push(compile_min(ctx, value));
    }
    if let Some(value) = maximum {
        items.push(compile_max(ctx, value));
    }
}

fn compile_equal_bounds<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    min_value: &Value,
    max_value: &Value,
) -> Option<CompiledExpr> {
    let err_instance = E::err_instance(format_ident!("instance"));
    if min_value != max_value {
        return None;
    }
    let limit = min_value
        .as_number()
        .filter(|limit| limit.is_u64() || limit.is_i64())?;
    let min_path = ctx.schema_path_for_keyword("minimum");
    let max_path = ctx.schema_path_for_keyword("maximum");
    let value_json = ctx.config.numbers.to_json(min_value);
    let limit_expr = build_limit_value_expr(min_value, &value_json);
    let eq_check = equal_bound_check(min_value);
    let below_check = minmax::generate_numeric_check(&ctx.config.numbers, ComparisonOp::Lt, limit);
    let above_check = minmax::generate_numeric_check(&ctx.config.numbers, ComparisonOp::Gt, limit);
    Some(CompiledExpr::from_first_error(
        eq_check,
        quote! {
            if #below_check {
                break '__first_error Some(__err::minimum(
                    #min_path, __path.into(), #err_instance, #limit_expr,
                ));
            }
            if #above_check {
                break '__first_error Some(__err::maximum(
                    #max_path, __path.into(), #err_instance, #limit_expr,
                ));
            }
        },
    ))
}

fn equal_bound_check(value: &Value) -> TokenStream {
    if let Some(unsigned) = value.as_u64() {
        quote! { __num::eq(n, #unsigned) }
    } else {
        let signed = value
            .as_i64()
            .expect("equal-bounds fold is restricted to integer limits");
        quote! { __num::eq(n, #signed) }
    }
}

/// `keyword` is the schema keyword whose path is emitted (either "minimum"/"maximum" for draft4
/// exclusive flags, or "exclusiveMinimum"/"exclusiveMaximum" for draft6+).
fn compile_exclusive_min<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    value: &Value,
    keyword: &str,
) -> CompiledExpr {
    compile_bound(ctx, value, ComparisonOp::Gt, keyword)
}

fn compile_exclusive_max<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    value: &Value,
    keyword: &str,
) -> CompiledExpr {
    compile_bound(ctx, value, ComparisonOp::Lt, keyword)
}

fn compile_bound<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    value: &Value,
    op: ComparisonOp,
    keyword: &str,
) -> CompiledExpr {
    let err_instance = E::err_instance(format_ident!("instance"));
    let limit = match keyword_value::number(keyword, value) {
        Ok(limit) => limit,
        Err(error) => return invalid_keyword_value_expression(error),
    };

    let check = minmax::generate_numeric_check(&ctx.config.numbers, op, limit);
    let schema_path = ctx.schema_path_for_keyword(keyword);
    let value_json = ctx.config.numbers.to_json(value);

    let error_fn: TokenStream = match op {
        ComparisonOp::Gt => quote! { __err::exclusive_minimum },
        ComparisonOp::Lt => quote! { __err::exclusive_maximum },
        ComparisonOp::Gte => quote! { __err::minimum },
        ComparisonOp::Lte => quote! { __err::maximum },
    };

    let limit_expr = build_limit_value_expr(value, &value_json);

    CompiledExpr::from_check_and_error(
        check,
        quote! { #error_fn(#schema_path, __path.into(), #err_instance, #limit_expr) },
    )
}

/// Build an expression evaluating to the limit as a `serde_json::Value`.
fn build_limit_value_expr(value: &Value, value_json: &str) -> TokenStream {
    if let Some(unsigned) = value.as_u64() {
        quote! { __sj::Value::Number(__sj::Number::from(#unsigned)) }
    } else if let Some(signed) = value.as_i64() {
        quote! { __sj::Value::Number(__sj::Number::from(#signed)) }
    } else {
        // Float or arbitrary-precision: parse once, on first use.
        quote! {
            {
                static LIMIT: __Lazy<__sj::Value> =
                    __Lazy::new(|| __sj::from_str(#value_json).expect("limit"));
                LIMIT.clone()
            }
        }
    }
}
