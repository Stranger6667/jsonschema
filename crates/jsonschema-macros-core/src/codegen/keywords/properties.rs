use super::{
    super::{CompileContext, CompiledExpr},
    additional_properties::compile_wildcard_arm,
    object_pass::ClusterSubschemas,
    required,
};
use crate::codegen::emit::ValueEmitter;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Comparisons a `match` on a member name spends on average before a binary search over the sorted
/// names costs less.
const SEARCHED_COMPARISONS: usize = 128;

/// Whether a `match` on a member name compares it with more than `SEARCHED_COMPARISONS` declared
/// names on average: the `match` tells names of different lengths apart at once and compares names
/// of one length one by one.
fn compares_many_names<'a>(names: impl ExactSizeIterator<Item = &'a str>) -> bool {
    let count = names.len();
    let mut sizes: BTreeMap<usize, usize> = BTreeMap::new();
    for name in names {
        *sizes.entry(name.len()).or_default() += 1;
    }
    let compared: usize = sizes.values().map(|size| size * size).sum();
    compared > 2 * count * SEARCHED_COMPARISONS
}

/// `match` on a member name: one arm per declared name, and `fallback` for any other.
pub(super) fn match_name(
    name: &TokenStream,
    mut arms: Vec<(&str, TokenStream)>,
    fallback: &TokenStream,
) -> TokenStream {
    if !compares_many_names(arms.iter().map(|(declared, _)| *declared)) {
        let arms = arms
            .iter()
            .map(|(declared, body)| quote! { #declared => #body, });
        return quote! { match #name { #(#arms)* _ => #fallback } };
    }
    arms.sort_unstable_by(|left, right| left.0.cmp(right.0));
    let count = arms.len();
    let declared = arms.iter().map(|(declared, _)| declared);
    let arms = arms
        .iter()
        .enumerate()
        .map(|(index, (_, body))| quote! { Ok(#index) => #body, });
    quote! {
        match {
            const __NAMES: [&str; #count] = [#(#declared),*];
            __NAMES.binary_search(&#name)
        } {
            #(#arms)*
            _ => #fallback
        }
    }
}

/// `is_valid` for an object whose keys must all be declared `properties`.
fn known_keys_is_valid<E: ValueEmitter>(properties: &Map<String, Value>) -> TokenStream {
    let known_props: Vec<&str> = properties.keys().map(String::as_str).collect();
    if known_props.is_empty() {
        E::object_is_empty(format_ident!("obj"))
    } else {
        let keys_iter = E::object_keys_iter(format_ident!("obj"));
        let key_as_str = E::key_as_str(format_ident!("key"));
        if !compares_many_names(known_props.iter().copied()) {
            return quote! {
                #keys_iter.all(|key| {
                    matches!(#key_as_str, #(#known_props)|*)
                })
            };
        }
        let arms = known_props
            .into_iter()
            .map(|name| (name, quote! { true }))
            .collect();
        let known = match_name(&key_as_str, arms, &quote! { false });
        quote! {
            #keys_iter.all(|key| #known)
        }
    }
}

/// Compile `properties` together with the `additionalProperties` wildcard arm into one loop over
/// the members, matching each key.
///
/// `required` names are checked ahead of the property values, as the runtime does.
pub(crate) fn compile<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    properties: &Map<String, Value>,
    additional_properties: Option<&Value>,
    cluster: &ClusterSubschemas<'_>,
    required: &[&str],
) -> CompiledExpr {
    let additional_properties_path = ctx.schema_path_for_keyword("additionalProperties");
    let use_known_keys_precheck = matches!(additional_properties, Some(Value::Bool(false)));

    let wildcard_arm_body = if use_known_keys_precheck {
        CompiledExpr::always_true()
    } else {
        compile_wildcard_arm(ctx, additional_properties, cluster.additional.as_ref())
    };

    let compiled_props = &cluster.properties;

    let mut is_valid_match_arms = Vec::new();
    let mut all_arms_trivially_true = true;
    for (name, compiled) in compiled_props {
        if !compiled.is_trivially_true() {
            all_arms_trivially_true = false;
        }
        is_valid_match_arms.push((*name, compiled.is_valid_token_stream()));
    }

    let iter_trivially_true = all_arms_trivially_true && wildcard_arm_body.is_trivially_true();

    let errors = || {
        build_errors_block::<E>(
            compiled_props,
            use_known_keys_precheck,
            &wildcard_arm_body,
            &additional_properties_path,
        )
    };
    let compiled = if !iter_trivially_true {
        let key_as_str = E::key_as_str(format_ident!("key"));
        // With `additionalProperties: false` and no patternProperties, the wildcard arm
        // rejects unknown keys in this single pass, so `is_valid` needs no separate
        // key-membership scan.
        let is_valid_wildcard = if use_known_keys_precheck {
            quote! { false }
        } else {
            wildcard_arm_body.is_valid_token_stream()
        };
        let label = ctx.next_loop_label();
        let entries = E::object_iter_entries(format_ident!("obj"));
        let member_is_valid =
            match_name(&quote! { key_str }, is_valid_match_arms, &is_valid_wildcard);
        let main_is_valid = quote! {
            #label: {
                for (key, instance) in #entries {
                    let key_str = #key_as_str;
                    if !(#member_is_valid) {
                        break #label false;
                    }
                }
                true
            }
        };
        CompiledExpr::with_errors(quote! { { #main_is_valid } }, errors())
    } else if use_known_keys_precheck {
        // Trivial property values leave no covered-value errors to interleave with, so the
        // known-keys check alone decides validity.
        let known_keys_is_valid = known_keys_is_valid::<E>(properties);
        CompiledExpr::with_errors(quote! { { #known_keys_is_valid } }, errors())
    } else {
        CompiledExpr::always_true()
    };
    if required.is_empty() {
        return compiled;
    }
    let required_checks: Vec<CompiledExpr> = required
        .iter()
        .map(|name| required::compile_single(ctx, name))
        .collect();
    CompiledExpr::combine_and(required_checks.into_iter().chain([compiled]))
}

/// Build the errors block. It iterates the instance's keys, like `is_valid`, with
/// `additionalProperties: false` aggregating unexpected keys into one trailing error.
pub(super) fn build_errors_block<E: ValueEmitter>(
    compiled_props: &[(&str, CompiledExpr)],
    use_known_keys_precheck: bool,
    wildcard_arm_body: &CompiledExpr,
    additional_properties_path: &str,
) -> TokenStream {
    let key_as_str = E::key_as_str(format_ident!("key"));
    let entries = E::object_iter_entries(format_ident!("obj"));
    let match_arms: Vec<(&str, TokenStream)> = compiled_props
        .iter()
        .map(|(name, compiled)| {
            if compiled.is_trivially_true() {
                return (*name, quote! { {} });
            }
            let child = compiled.errors.as_token_stream();
            let errors = compiled.guard_errors(&quote! {
                let __path = &__path.push(#name);
                #child
            });
            (
                *name,
                quote! {
                    {
                        let instance = value;
                        #errors
                    }
                },
            )
        })
        .collect();
    let key_str = quote! { key_str };
    if use_known_keys_precheck {
        let err_instance = E::err_instance(format_ident!("instance"));
        let owned_key = E::key_to_owned(format_ident!("key"));
        let declared = compiled_props
            .iter()
            .map(|(name, _)| (*name, quote! { {} }))
            .collect();
        let collect_unexpected = match_name(
            &key_str,
            declared,
            &quote! { { __unexpected.push(#owned_key); } },
        );
        let member = match_name(
            &key_str,
            match_arms,
            &quote! {
                {
                    // `validate` stops at the first unexpected key and names all of them.
                    if __errors.first_only() {
                        let mut __unexpected = vec![#owned_key];
                        for (key, _) in __entries {
                            let key_str = #key_as_str;
                            #collect_unexpected
                        }
                        return __errors.push(__err::additional_properties(
                            #additional_properties_path, __path.into(), #err_instance, __unexpected,
                        ));
                    }
                    __unexpected.push(#owned_key);
                }
            },
        );
        quote! {
            let mut __unexpected: Vec<String> = Vec::new();
            let mut __entries = #entries;
            while let Some((key, value)) = __entries.next() {
                let key_str = #key_as_str;
                #member
            }
            if !__unexpected.is_empty() {
                if __errors.push(__err::additional_properties(
                    #additional_properties_path, __path.into(), #err_instance, __unexpected,
                )) { return true; }
            }
        }
    } else {
        let wildcard_errors = wildcard_arm_body.errors.as_token_stream();
        let member = match_name(&key_str, match_arms, &quote! { { #wildcard_errors } });
        quote! {
            for (key, value) in #entries {
                let key_str = #key_as_str;
                #member
            }
        }
    }
}
