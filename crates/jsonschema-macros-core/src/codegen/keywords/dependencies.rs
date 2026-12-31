use crate::codegen::emit::ValueEmitter;
use std::collections::HashSet;

use super::super::{
    compile_schema,
    errors::{invalid_keyword_value_expression, invalid_schema_expression},
    expr::ErrorsBlock,
    CompileContext, CompiledExpr,
};
use jsonschema_graph::keyword_value;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde_json::Value;

/// Compile the legacy `dependencies` keyword (Draft 4/6/7).
pub(crate) fn compile<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    value: &Value,
) -> Option<CompiledExpr> {
    let err_instance = E::err_instance(format_ident!("instance"));
    let dependencies = match keyword_value::object(value) {
        Ok(dependencies) => dependencies,
        Err(error) => return Some(invalid_keyword_value_expression(error)),
    };
    if dependencies.is_empty() {
        return None;
    }
    let schema_path = ctx.schema_path_for_keyword("dependencies");
    let checks: Vec<CompiledExpr> = dependencies
        .iter()
        .map(|(prop, dependency)| match dependency {
            Value::Array(_) => {
                let mut props = match keyword_value::property_names(dependency) {
                    Ok(props) => props,
                    Err(error) => return invalid_keyword_value_expression(error),
                };
                let mut seen = HashSet::with_capacity(props.len());
                props.retain(|name| seen.insert(*name));
                if props.is_empty() {
                    CompiledExpr::always_true()
                } else {
                    let guard = E::object_contains_key(format_ident!("obj"), prop);
                    let checks: Vec<TokenStream> = props
                        .iter()
                        .map(|prop| E::object_contains_key(format_ident!("obj"), prop))
                        .collect();
                    CompiledExpr::with_errors(
                        quote! {
                            if #guard {
                                #(#checks)&&*
                            } else {
                                true
                            }
                        },
                        quote! {
                            if #guard {
                                #(
                                    if !#checks {
                                        if __errors.push(__err::required(
                                            #schema_path, __path.into(), #err_instance, #props,
                                        )) { return true; }
                                    }
                                )*
                            }
                        },
                    )
                }
            }
            schema => {
                let compiled = ctx.with_schema_path_segment("dependencies", |ctx| {
                    ctx.with_schema_path_segment(prop, |ctx| compile_schema(ctx, schema))
                });
                let is_valid = compiled.is_valid_token_stream();
                let guard = E::object_contains_key(format_ident!("obj"), prop);
                match &compiled.errors {
                    ErrorsBlock::Expr(_) => {
                        let child_errors = compiled.errors.as_token_stream();
                        CompiledExpr::with_errors(
                            quote! { if #guard { #is_valid } else { true } },
                            quote! { if #guard { #child_errors } },
                        )
                    }
                    ErrorsBlock::AlwaysValid => CompiledExpr::always_true(),
                }
            }
        })
        .collect();

    Some(CompiledExpr::combine_and(checks))
}

/// Compile the `dependentRequired` keyword (Draft 2019-09+).
pub(crate) fn compile_dependent_required<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    value: &Value,
) -> Option<CompiledExpr> {
    let err_instance = E::err_instance(format_ident!("instance"));
    let dependencies = match keyword_value::object(value) {
        Ok(dependencies) => dependencies,
        Err(error) => return Some(invalid_keyword_value_expression(error)),
    };
    if dependencies.is_empty() {
        return None;
    }
    let schema_path = ctx.schema_path_for_keyword("dependentRequired");
    let checks: Vec<CompiledExpr> = dependencies
        .iter()
        .map(|(prop, required)| {
            let required_props = match keyword_value::property_names(required) {
                Ok(names) => names,
                Err(error) => return invalid_keyword_value_expression(error),
            };
            let mut seen = HashSet::with_capacity(required_props.len());
            if !required_props.iter().all(|name| seen.insert(*name)) {
                return invalid_schema_expression(&format!("{required} has non-unique elements"));
            }
            if required_props.is_empty() {
                return CompiledExpr::always_true();
            }
            let guard = E::object_contains_key(format_ident!("obj"), prop);
            let required_checks: Vec<TokenStream> = required_props
                .iter()
                .map(|required_prop| E::object_contains_key(format_ident!("obj"), required_prop))
                .collect();
            CompiledExpr::with_errors(
                quote! {
                    if #guard {
                        #(#required_checks)&&*
                    } else {
                        true
                    }
                },
                quote! {
                    if #guard {
                        #(
                            if !#required_checks {
                                if __errors.push(__err::required(
                                    #schema_path, __path.into(), #err_instance, #required_props,
                                )) { return true; }
                            }
                        )*
                    }
                },
            )
        })
        .collect();

    Some(CompiledExpr::combine_and(checks))
}

/// Compile the `dependentSchemas` keyword (Draft 2019-09+).
pub(crate) fn compile_dependent_schemas<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    value: &Value,
) -> Option<CompiledExpr> {
    let dependencies = match keyword_value::object(value) {
        Ok(dependencies) => dependencies,
        Err(error) => return Some(invalid_keyword_value_expression(error)),
    };
    if dependencies.is_empty() {
        return None;
    }
    let checks: Vec<CompiledExpr> = dependencies
        .iter()
        .map(|(prop, subschema)| {
            let compiled = ctx.with_schema_path_segment("dependentSchemas", |ctx| {
                ctx.with_schema_path_segment(prop, |ctx| compile_schema(ctx, subschema))
            });
            let is_valid = compiled.is_valid_token_stream();
            let guard = E::object_contains_key(format_ident!("obj"), prop);
            match &compiled.errors {
                ErrorsBlock::Expr(_) => {
                    let child_errors = compiled.errors.as_token_stream();
                    CompiledExpr::with_errors(
                        quote! { if #guard { #is_valid } else { true } },
                        quote! { if #guard { #child_errors } },
                    )
                }
                ErrorsBlock::AlwaysValid => CompiledExpr::always_true(),
            }
        })
        .collect();
    Some(CompiledExpr::combine_and(checks))
}
