use crate::codegen::emit::ValueEmitter;
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use std::collections::BTreeSet;

use crate::context::{nested_fn, CompileContext, PatternEngineConfig, RefResultsKey};

use super::{
    helpers::DynamicAnchorBinding,
    stack_emit::{
        dynamic_scope_fn, pop_dynamic_errors_n, pop_dynamic_is_valid_n, pop_dynamic_item_eval_n,
        pop_dynamic_key_eval_n, pop_recursive_errors, pop_recursive_is_valid,
        pop_recursive_item_eval, pop_recursive_key_eval, push_dynamic_errors,
        push_dynamic_is_valid, push_dynamic_item_eval, push_dynamic_key_eval,
        push_recursive_errors, push_recursive_is_valid, push_recursive_item_eval,
        push_recursive_key_eval,
    },
    CompiledExpr,
};

pub(super) fn emit_root_module<E: ValueEmitter>(
    ctx: &CompileContext<'_, E>,
    runtime_crate: Option<&TokenStream>,
    recompile_trigger: &TokenStream,
    name: &Ident,
    impl_mod_name: &Ident,
    validation_expr: &CompiledExpr,
    evaluation_body: Option<&TokenStream>,
    recursive_stack_needed: bool,
    dynamic_stack_needed: bool,
    root_recursive_target: Option<&Ident>,
    root_key_eval_ident: Option<&Ident>,
    root_item_eval_ident: Option<&Ident>,
    root_dynamic_bindings: &[DynamicAnchorBinding],
) -> TokenStream {
    // The `impl` block is outside the aliased module, so it needs the full crate path.
    let runtime_crate_use = runtime_crate.map(|path| quote! { use #path as jsonschema; });
    let runtime_crate = runtime_crate
        .cloned()
        .unwrap_or_else(|| quote! { jsonschema });
    let ref_cycle_needed = ctx.uses_ref_cycle;
    let methods = ctx.config.methods;
    // Validity bodies and `is_branch_valid_*` serve every method and always stay. Error bodies serve
    // `validate`, `iter_errors` and `evaluate`, so they go only when all three are off.
    let emit_errors = methods.validate || methods.iter_errors || methods.evaluate;
    let module_prelude = E::module_prelude();
    let function_prelude = E::function_prelude();
    let node = E::node_param(None);
    let borrowed_node = E::node_param(Some(quote! { '__i }));
    let reborrowed_node = E::node_param(Some(quote! { '__r }));
    let map = E::map_param();
    let array = E::array_param();
    // Public `impl` methods live outside the aliased module, so they use the full type.
    let entry_points = E::entry_points(impl_mod_name, &runtime_crate, methods);
    let entry_bodies = E::entry_bodies(methods);
    let evaluation_import =
        evaluation_body.map(|_| quote! { use jsonschema::__private::evaluation as __eval; });
    let ref_memo_import = ctx
        .uses_ref_memo()
        .then(|| quote! { use jsonschema::__private::ref_memo as __ref_memo; });
    let nesting_import = ctx
        .counts_nesting()
        .then(|| quote! { use jsonschema::__private::nesting as __nesting; });
    let json = E::json_representation();
    // A run that comes back to a value that contains itself starts over
    let run = |body: TokenStream| {
        if ctx.counts_nesting() {
            quote! { __nesting::run::<#json, _>(|| { #body }) }
        } else {
            body
        }
    };
    let base = &ctx.config.base_uri;
    // `None` for the internal default base, which locates nothing
    let root_base = if base.scheme().as_str() == "json-schema" {
        quote! { None }
    } else {
        let base = base.as_str();
        quote! { Some(#base) }
    };
    let err_instance = E::err_instance(format_ident!("instance"));
    let regex_used = ctx.may_leave_matches_unfinished();
    let evaluate_fn = evaluation_body.map(|body| {
        if !regex_used {
            let body = run(body.clone());
            return quote! {
                pub(super) fn evaluate(instance: #node) -> jsonschema::Evaluation {
                    #recompile_trigger
                    #body
                }
            };
        }
        let entry = run(quote! {
            let reached_before = __unfinished::reached_unfinished_match();
            let evaluation = evaluate_once(instance);
            if !__unfinished::reached_unfinished_match() {
                return evaluation;
            }
            __unfinished::evaluate(
                reached_before,
                || ::core::convert::Into::into(#err_instance),
                #root_base,
                evaluate_once,
                errors,
                instance,
            )
        });
        quote! {
            fn evaluate_once(instance: #node) -> jsonschema::Evaluation {
                #recompile_trigger
                #body
            }

            pub(super) fn evaluate(instance: #node) -> jsonschema::Evaluation {
                #entry
            }
        }
    });

    let regex_helpers: Vec<TokenStream> = ctx
        .regex_helpers
        .iter()
        .map(|(name, pattern)| {
            let helper_ident = format_ident!("{}", name);
            if ctx.repeated_classes.contains(pattern) {
                let params = match ctx.config.pattern_options {
                    PatternEngineConfig::FancyRegex { .. } => quote! {
                        subject: &str,
                        _schema_path: &str,
                        _instance_path: Option<&__paths::LazyLocation>,
                    },
                    PatternEngineConfig::Regex { .. } => quote! { subject: &str },
                };
                // The engine would unroll the count into as many copies of the class.
                return quote! {
                    #[inline]
                    fn #helper_ident(#params) -> bool {
                        static CLASS: __Lazy<Option<__re::RepeatedClass>> =
                            __Lazy::new(|| __re::RepeatedClass::from_translated(#pattern));
                        CLASS.as_ref().is_some_and(|class| class.is_match(subject))
                    }
                };
            }
            match ctx.config.pattern_options {
                PatternEngineConfig::FancyRegex {
                    backtrack_limit,
                    size_limit,
                    dfa_size_limit,
                } => {
                    let set_backtrack_limit =
                        backtrack_limit.map(|limit| quote! { builder.backtrack_limit(#limit); });
                    let set_size_limit =
                        size_limit.map(|limit| quote! { builder.delegate_size_limit(#limit); });
                    let set_dfa_size_limit = dfa_size_limit
                        .map(|limit| quote! { builder.delegate_dfa_size_limit(#limit); });
                    quote! {
                        #[inline]
                        fn #helper_ident(
                            subject: &str,
                            schema_path: &str,
                            instance_path: Option<&__paths::LazyLocation>,
                        ) -> bool {
                            static REGEX: __Lazy<Option<__fancy::Regex>> =
                                __Lazy::new(|| {
                                    let mut builder = __fancy::RegexBuilder::new(#pattern);
                                    #set_backtrack_limit
                                    #set_size_limit
                                    #set_dfa_size_limit
                                    builder.build().ok()
                                });
                            REGEX.as_ref().is_some_and(|re| {
                                __unfinished::fancy_is_match(
                                    re, subject, schema_path, instance_path,
                                )
                            })
                        }
                    }
                }
                PatternEngineConfig::Regex {
                    size_limit,
                    dfa_size_limit,
                } => {
                    let set_size_limit =
                        size_limit.map(|limit| quote! { builder.size_limit(#limit); });
                    let set_dfa_size_limit =
                        dfa_size_limit.map(|limit| quote! { builder.dfa_size_limit(#limit); });
                    quote! {
                        #[inline]
                        fn #helper_ident(subject: &str) -> bool {
                            static REGEX: __Lazy<Option<__re::Regex>> =
                                __Lazy::new(|| {
                                    let mut builder = __re::RegexBuilder::new(#pattern);
                                    #set_size_limit
                                    #set_dfa_size_limit
                                    builder.build().ok()
                                });
                            REGEX.as_ref().is_some_and(|re| re.is_match(subject))
                        }
                    }
                }
            }
        })
        .collect();

    let mut uri_cache_statics: Vec<TokenStream> = Vec::new();
    let mut uri_cache_wrappers: Vec<TokenStream> = Vec::new();
    // State one run keeps and the next must not see.
    let mut run_clears: Vec<TokenStream> = Vec::new();
    for cache in &ctx.uri_format_caches {
        let static_ident =
            format_ident!("__JSONSCHEMA_{}_FORMAT_CACHE", cache.base().to_uppercase());
        let wrapper_ident = format_ident!("__cached_{}", cache.base());
        let format_fn = format_ident!("{}", cache.format_fn());
        uri_cache_statics.push(quote! {
            static #static_ident: std::cell::RefCell<__fmt::Cache> =
                std::cell::RefCell::new(__fmt::Cache::default());
        });
        uri_cache_wrappers.push(quote! {
            #[inline]
            fn #wrapper_ident(s: &str) -> bool {
                __fmt::cached(&#static_ident, s, __fmt::#format_fn)
            }
        });
        run_clears.push(quote! {
            __fmt::clear(&#static_ident);
        });
    }
    let uri_cache_defs = if uri_cache_statics.is_empty() {
        quote! {}
    } else {
        quote! {
            std::thread_local! {
                #(#uri_cache_statics)*
            }
            #(#uri_cache_wrappers)*
        }
    };
    if ctx.keeps_ref_results() {
        run_clears.push(match ctx.ref_results_key {
            RefResultsKey::Instance => quote! { __ref_memo::clear(); },
            RefResultsKey::InstanceAndScope { .. } => quote! { __ref_memo::clear_in_scope(); },
        });
    }
    if ctx.kept_evaluation_calls > 0 {
        run_clears.push(quote! { __ref_memo::clear_evaluated(); });
    }
    if ctx.counts_nesting() {
        run_clears.push(quote! { __nesting::clear(); });
    }
    let scope = if ctx.keeps_results_by_scope() {
        quote! { __dynamic_scope }
    } else {
        quote! { || 0 }
    };
    let run_clears = quote! { #(#run_clears)* };

    let counted_targets = ctx.counted_targets();
    let is_valid_fns: Vec<TokenStream> = ctx
        .is_valid_fns
        .iter_bodies()
        .map(|(fname, body)| {
            let func_ident = format_ident!("{}", fname);
            let errors_ident = format_ident!("{}_errors", fname);
            let errors = ctx
                .is_valid_fns
                .get_errors_body(fname)
                .expect("every is_valid fn stores an errors body");
            // Only a value that contains itself nests without an end, and every way into it goes
            // through these functions
            let is_counted = counted_targets.contains(fname);
            let mut entry = errors.entry.clone();
            if is_counted {
                // Without a closure around the call, which would take a stack frame at each level
                entry = quote! {
                    if !__nesting::enter() {
                        return false;
                    }
                    let __reported = { #entry };
                    __nesting::leave();
                    __reported
                };
            }
            let errors_body = ctx.with_level(errors.body.clone());
            let body_ident = format_ident!("{}_errors_body", fname);
            let errors_fn = emit_errors.then(|| {
                quote! {
                    #[inline(never)]
                    fn #errors_ident<'__i>(
                        instance: #borrowed_node,
                        __path: &__paths::LazyLocation,
                        __errors: &mut __err::Errors<'__i>,
                        __site: &str,
                    ) -> bool {
                        #function_prelude
                        // A valid instance reports nothing, and `is_valid` is the cheaper walk.
                        if #func_ident(instance) {
                            return false;
                        }
                        #entry
                    }
                    fn #body_ident<'__i>(
                        instance: #borrowed_node,
                        __path: &__paths::LazyLocation,
                        __errors: &mut __err::Errors<'__i>,
                    ) -> bool {
                        #function_prelude
                        #errors_body
                    }
                }
            });
            if ctx.counts_nesting() {
                let nested_ident = nested_fn(&func_ident);
                let tree_ident = format_ident!("{}_on_tree", fname);
                let mut on_tree = quote! { #tree_ident(instance, __level) };
                if is_counted {
                    on_tree = quote! {
                        if __level.enter() {
                            let __accepts = #on_tree;
                            __level.leave();
                            __accepts
                        } else {
                            true
                        }
                    };
                }
                return quote! {
                    fn #func_ident(instance: #node) -> bool {
                        __nesting::with(|__level| #nested_ident(instance, __level))
                    }
                    #[inline]
                    fn #nested_ident(instance: #node, __level: &__nesting::Level) -> bool {
                        if __level.is_on_tree() {
                            #on_tree
                        } else {
                            match __nesting::start_target::<#json>(#func_ident, &instance, #scope) {
                                Some(__accepts) => __accepts,
                                None => __nesting::end_check(#tree_ident(instance, __level)),
                            }
                        }
                    }
                    fn #tree_ident(instance: #node, __level: &__nesting::Level) -> bool {
                        #function_prelude
                        #body
                    }
                    #errors_fn
                };
            }
            let body = ctx.with_level(body.clone());
            quote! {
                fn #func_ident(instance: #node) -> bool { #function_prelude #body }
                #errors_fn
            }
        })
        .collect();

    let branch_helpers: Vec<TokenStream> = ctx
        .branch_helpers
        .iter()
        .enumerate()
        .map(|(idx, (is_valid, errors))| {
            let is_valid_ident = format_ident!("is_branch_valid_{}", idx);
            let collect_ident = format_ident!("collect_branch_errors_{}", idx);
            let collect_fn = emit_errors.then(|| {
                let errors = ctx.with_level(quote! { #errors false });
                quote! {
                    #[cold]
                    #[inline(never)]
                    fn #collect_ident<'__i>(
                        instance: #borrowed_node,
                        __path: &__paths::LazyLocation,
                        __errors: &mut __err::Errors<'__i>,
                    ) -> bool {
                        #function_prelude
                        #errors
                    }
                }
            });
            let level = ctx
                .reads_level(is_valid)
                .then(|| quote! { , __level: &__nesting::Level });
            quote! {
                fn #is_valid_ident(instance: #node #level) -> bool {
                    #function_prelude
                    #is_valid
                }
                #collect_fn
            }
        })
        .collect();

    let array_errors_helpers: Vec<TokenStream> = if emit_errors {
        ctx.array_errors_helpers
            .values()
            .map(|(helper_ident, body)| {
                quote! {
                    #[inline(never)]
                    fn #helper_ident<'__i>(
                        instance: #borrowed_node,
                        __path: &__paths::LazyLocation,
                        __errors: &mut __err::Errors<'__i>,
                        __type_path: &'static str,
                        __ref_path: &str,
                    ) -> bool {
                        #function_prelude
                        #body
                        false
                    }
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let key_eval_fns: Vec<TokenStream> = ctx
        .key_eval_fns
        .iter_bodies()
        .map(|(fname, body)| {
            let func_ident = format_ident!("{}", fname);
            let body = ctx.with_level(body.clone());
            quote! {
                #[inline]
                fn #func_ident(
                    instance: #node,
                    obj: #map,
                    key_str: &str
                ) -> bool { #function_prelude #body }
            }
        })
        .collect();

    let item_eval_fns: Vec<TokenStream> = ctx
        .item_eval_fns
        .iter_bodies()
        .map(|(fname, body)| {
            let func_ident = format_ident!("{}", fname);
            let body = ctx.with_level(body.clone());
            quote! {
                #[inline]
                fn #func_ident(
                    instance: #node,
                    arr: #array,
                    idx: usize,
                    item: #node
                ) -> bool { #function_prelude #body }
            }
        })
        .collect();

    let recursive_stack_defs = recursive_stack_needed.then(|| {
        [
            stack(
                "__JSONSCHEMA_RECURSIVE_STACK",
                &quote! { (fn(#node) -> bool, bool) },
            ),
            stack(
                "__JSONSCHEMA_RECURSIVE_KEY_EVAL_STACK",
                &quote! { (fn(#node, #map, &str) -> bool, bool) },
            ),
            stack(
                "__JSONSCHEMA_RECURSIVE_ITEM_EVAL_STACK",
                &quote! { (fn(#node, #array, usize, #node) -> bool, bool) },
            ),
            stack(
                "__JSONSCHEMA_RECURSIVE_ERRORS_STACK",
                &quote! { (for<'__r, '__a, '__b, '__c> fn(#reborrowed_node, &'__c __paths::LazyLocation<'__a, '__b>, &mut __err::Errors<'__r>, &str) -> bool, bool) },
            ),
        ]
    });
    let dynamic_stack_defs = dynamic_stack_needed.then(|| {
        [
            stack(
                "__JSONSCHEMA_DYNAMIC_STACK",
                &quote! { (&'static str, fn(#node) -> bool) },
            ),
            stack(
                "__JSONSCHEMA_DYNAMIC_KEY_EVAL_STACK",
                &quote! { (&'static str, fn(#node, #map, &str) -> bool) },
            ),
            stack(
                "__JSONSCHEMA_DYNAMIC_ITEM_EVAL_STACK",
                &quote! { (&'static str, fn(#node, #array, usize, #node) -> bool) },
            ),
            stack(
                "__JSONSCHEMA_DYNAMIC_ERRORS_STACK",
                &quote! { (&'static str, for<'__r, '__a, '__b, '__c> fn(#reborrowed_node, &'__c __paths::LazyLocation<'__a, '__b>, &mut __err::Errors<'__r>, &str) -> bool) },
            ),
        ]
    });
    // Cycle guards for `$ref`, `$dynamicRef` and `$recursiveRef` re-entries, keyed by
    // (helper fn pointer, instance pointer); `unevaluated*` tracking has its own stack.
    let mark_defs =
        (recursive_stack_needed || dynamic_stack_needed || ref_cycle_needed).then(|| {
            [
                stack("__JSONSCHEMA_VALIDATE_MARK", &quote! { (usize, usize) }),
                stack("__JSONSCHEMA_EVAL_MARK", &quote! { (usize, usize) }),
            ]
        });
    let stacks = recursive_stack_defs
        .into_iter()
        .flatten()
        .chain(dynamic_stack_defs.into_iter().flatten())
        .chain(mark_defs.into_iter().flatten());
    // A kept evaluation result depends on the dynamic scope once any code looks a target up in it.
    let keeps_evaluated_results = ctx.kept_evaluation_calls > 0;
    let evaluation_in_scope = keeps_evaluated_results && !ctx.looked_up_stacks.is_empty();
    let evaluation_scope = keeps_evaluated_results.then(|| {
        if evaluation_in_scope {
            quote! { fn __evaluation_scope() -> usize { __dynamic_scope() } }
        } else {
            quote! { fn __evaluation_scope() -> usize { 0 } }
        }
    });
    // The anchors any resource puts on the dynamic stacks, which are all a lookup can find there.
    let dynamic_scope = (evaluation_in_scope || ctx.keeps_results_by_scope()).then(|| {
        let names: BTreeSet<&str> = ctx
            .dynamic_anchor_bindings_cache
            .values()
            .flatten()
            .map(|binding| binding.anchor.as_str())
            .collect();
        dynamic_scope_fn(
            &names.into_iter().collect::<Vec<_>>(),
            &ctx.looked_up_stacks,
        )
    });

    let root_key_eval_ident = root_key_eval_ident
        .cloned()
        .unwrap_or_else(|| format_ident!("__unused_root_key_eval"));
    let root_item_eval_ident = root_item_eval_ident
        .cloned()
        .unwrap_or_else(|| format_ident!("__unused_root_item_eval"));
    let root_recursive_anchor = root_recursive_target.is_some();
    let is_valid_ident = format_ident!("is_valid");
    let recursive_push = if recursive_stack_needed {
        let push_is_valid = push_recursive_is_valid(
            root_recursive_target.unwrap_or(&is_valid_ident),
            root_recursive_anchor,
        );
        let push_key = push_recursive_key_eval(&root_key_eval_ident, root_recursive_anchor);
        let push_item = push_recursive_item_eval(&root_item_eval_ident, root_recursive_anchor);
        quote! {
            #push_is_valid
            #push_key
            #push_item
        }
    } else {
        quote! {}
    };
    let recursive_pop = if recursive_stack_needed {
        let pop_item = pop_recursive_item_eval();
        let pop_key = pop_recursive_key_eval();
        let pop_is_valid = pop_recursive_is_valid();
        quote! {
            #pop_item
            #pop_key
            #pop_is_valid
        }
    } else {
        quote! {}
    };
    let root_dynamic_is_valid_pushes: Vec<_> = root_dynamic_bindings
        .iter()
        .map(|b| {
            let is_valid_ident = format_ident!("{}", b.is_valid_name);
            push_dynamic_is_valid(&b.anchor, &is_valid_ident)
        })
        .collect();
    let root_dynamic_key_pushes: Vec<_> = root_dynamic_bindings
        .iter()
        .map(|b| {
            let key_eval_ident = format_ident!("{}", b.key_eval_name);
            push_dynamic_key_eval(&b.anchor, &key_eval_ident)
        })
        .collect();
    let root_dynamic_item_pushes: Vec<_> = root_dynamic_bindings
        .iter()
        .map(|b| {
            let item_eval_ident = format_ident!("{}", b.item_eval_name);
            push_dynamic_item_eval(&b.anchor, &item_eval_ident)
        })
        .collect();
    let root_dynamic_errors_pushes: Vec<_> = root_dynamic_bindings
        .iter()
        .map(|b| {
            let errors_ident = format_ident!("{}_errors", b.is_valid_name);
            push_dynamic_errors(&b.anchor, &errors_ident)
        })
        .collect();
    let root_dynamic_binding_count = root_dynamic_bindings.len();
    let dynamic_push = if dynamic_stack_needed {
        quote! {
            #(#root_dynamic_is_valid_pushes)*
            #(#root_dynamic_key_pushes)*
            #(#root_dynamic_item_pushes)*
        }
    } else {
        quote! {}
    };
    let dynamic_pop = if dynamic_stack_needed {
        let pop_items = pop_dynamic_item_eval_n(root_dynamic_binding_count);
        let pop_keys = pop_dynamic_key_eval_n(root_dynamic_binding_count);
        let pop_is_valid = pop_dynamic_is_valid_n(root_dynamic_binding_count);
        quote! {
            #pop_items
            #pop_keys
            #pop_is_valid
        }
    } else {
        quote! {}
    };
    let is_valid_body = if recursive_stack_needed || dynamic_stack_needed {
        quote! {
            #recursive_push
            #dynamic_push
            let __result = { #validation_expr };
            #dynamic_pop
            #recursive_pop
            __result
        }
    } else {
        quote! { #validation_expr }
    };
    let is_valid_body = ctx.with_level(is_valid_body);

    let errors_stmts = validation_expr.errors.as_token_stream();

    let errors_fns = emit_errors.then(|| {
        // The recursive stack holds error functions reached through a reference at a site.
        let errors_ident = root_recursive_target.map_or_else(
            || format_ident!("errors_at"),
            |target| format_ident!("{target}_errors"),
        );
        let errors_body = if recursive_stack_needed || dynamic_stack_needed {
            let recursive_errors_push = if recursive_stack_needed {
                push_recursive_errors(&errors_ident, root_recursive_anchor)
            } else {
                quote! {}
            };
            let recursive_errors_pop = if recursive_stack_needed {
                pop_recursive_errors()
            } else {
                quote! {}
            };
            let dynamic_errors_push = if dynamic_stack_needed {
                quote! { #(#root_dynamic_errors_pushes)* }
            } else {
                quote! {}
            };
            let dynamic_errors_pop = if dynamic_stack_needed {
                pop_dynamic_errors_n(root_dynamic_binding_count)
            } else {
                quote! {}
            };
            // A closure captures the early return, so the stacks are always popped.
            quote! {
                #recursive_push
                #recursive_errors_push
                #dynamic_push
                #dynamic_errors_push
                let __stop = (|| -> bool {
                    #errors_stmts
                    false
                })();
                #dynamic_errors_pop
                #dynamic_pop
                #recursive_errors_pop
                #recursive_pop
                __stop
            }
        } else {
            quote! { #errors_stmts false }
        };
        // A base other than the internal default locates the root resource's keywords.
        let base = &ctx.config.base_uri;
        let errors_body = if base.scheme().as_str() == "json-schema" {
            errors_body
        } else {
            let base = base.as_str();
            quote! {
                let __start = __errors.mark();
                let __stop = (|| -> bool { #errors_body })();
                __errors.locate_in(__start, Some(#base), 0);
                __stop
            }
        };
        let errors_body = ctx.with_level(errors_body);
        let errors_at = (recursive_stack_needed && !root_recursive_anchor).then(|| {
            quote! {
                fn errors_at<'__i>(
                    instance: #borrowed_node,
                    __path: &__paths::LazyLocation,
                    __errors: &mut __err::Errors<'__i>,
                    __site: &str,
                ) -> bool {
                    let __start = __errors.mark();
                    let __stop = errors(instance, __path, __errors);
                    __errors.place_below_reference(__start, "", None, 0, __site);
                    __stop
                }
            }
        });
        quote! {
            pub(super) fn errors<'__i>(
                instance: #borrowed_node,
                __path: &__paths::LazyLocation,
                __errors: &mut __err::Errors<'__i>,
            ) -> bool {
                #function_prelude
                #run_clears
                #errors_body
            }
            #errors_at
        }
    });

    // Entry points resolve regex matches the engine cannot finish; recursive calls must not, so
    // they keep calling `is_valid` and `errors` directly.
    let run_is_valid_body = if regex_used {
        quote! {
            let reached_before = __unfinished::reached_unfinished_match();
            let valid = is_valid(instance);
            if !__unfinished::reached_unfinished_match() {
                return valid;
            }
            __unfinished::is_valid(reached_before, is_valid, instance)
        }
    } else {
        quote! { is_valid(instance) }
    };
    let run_is_valid_body = run(run_is_valid_body);
    let run_validate_fn = methods.validate.then(|| {
        let first = quote! {
            let mut __errors = __err::Errors::new(true);
            let _ = errors(instance, &__paths::LazyLocation::new(), &mut __errors);
            __errors.into_first()
        };
        let body = if regex_used {
            quote! {
                let reached_before = __unfinished::reached_unfinished_match();
                let error = { #first };
                if !__unfinished::reached_unfinished_match() {
                    return error;
                }
                __unfinished::validate(
                    reached_before,
                    || ::core::convert::Into::into(#err_instance),
                    #root_base,
                    errors,
                    instance,
                )
            }
        } else {
            first
        };
        let body = run(body);
        quote! {
            pub(super) fn run_validate<'__i>(instance: #borrowed_node) -> Option<__VE<'__i>> {
                #function_prelude
                #body
            }
        }
    });
    let run_collect_fn = emit_errors.then(|| {
        let all = quote! {
            let mut __errors = __err::Errors::new(false);
            let _ = errors(instance, &__paths::LazyLocation::new(), &mut __errors);
            __errors.into_vec()
        };
        let body = if regex_used {
            quote! {
                let reached_before = __unfinished::reached_unfinished_match();
                let found = { #all };
                if !__unfinished::reached_unfinished_match() {
                    return found;
                }
                __unfinished::collect_errors(
                    reached_before,
                    || ::core::convert::Into::into(#err_instance),
                    #root_base,
                    errors,
                    instance,
                )
            }
        } else {
            all
        };
        let body = run(body);
        quote! {
            pub(super) fn run_collect_errors<'__i>(instance: #borrowed_node) -> Vec<__VE<'__i>> {
                #function_prelude
                #body
            }
        }
    });

    quote! {
        #[doc(hidden)]
        #[allow(non_snake_case, dead_code, unused_imports, unused_variables, unreachable_code, clippy::all)]
        mod #impl_mod_name {
            use super::*;
            #runtime_crate_use
            use jsonschema::__private::cmp as __cmp;
            use jsonschema::__private::content as __content;
            use jsonschema::__private::custom as __custom;
            use jsonschema::__private::error as __err;
            #evaluation_import
            use jsonschema::__private::fancy_regex as __fancy;
            use jsonschema::__private::format as __fmt;
            use jsonschema::__private::numeric as __num;
            #nesting_import
            #ref_memo_import
            use jsonschema::__private::regex as __re;
            use jsonschema::__private::serde_json as __sj;
            use jsonschema::__private::string as __str;
            use jsonschema::__private::types as __types;
            use jsonschema::__private::unique_items as __uniq;
            use jsonschema::__private::unfinished_matches as __unfinished;
            use jsonschema::paths as __paths;
            use jsonschema::JsonType as __JT;
            use jsonschema::JsonTypeSet as __JTS;
            use jsonschema::ErrorIterator as __EI;
            use jsonschema::ValidationError as __VE;
            #module_prelude

            #(#stacks)*
            #dynamic_scope
            #evaluation_scope
            #uri_cache_defs
            #(#regex_helpers)*
            #(#branch_helpers)*
            #(#array_errors_helpers)*
            #(#is_valid_fns)*
            #(#key_eval_fns)*
            #(#item_eval_fns)*

            pub(super) fn is_valid(instance: #node) -> bool {
                #function_prelude
                #recompile_trigger
                #run_clears
                #is_valid_body
            }

            #errors_fns

            pub(super) fn run_is_valid(instance: #node) -> bool {
                #function_prelude
                #run_is_valid_body
            }
            #run_validate_fn
            #run_collect_fn
            #evaluate_fn
            #entry_bodies
        }

        impl #name {
            #entry_points
        }
    }
}

/// A stack of `item`s generated code keeps on each thread.
fn stack(name: &str, item: &TokenStream) -> TokenStream {
    let name = format_ident!("{}", name);
    quote! {
        static #name: jsonschema::__private::stacks::Stack<#item> = {
            std::thread_local! {
                static ITEMS: std::cell::RefCell<Vec<#item>> =
                    const { std::cell::RefCell::new(Vec::new()) };
                static AT_EXIT: std::cell::RefCell<std::mem::ManuallyDrop<Vec<#item>>> =
                    const { std::cell::RefCell::new(std::mem::ManuallyDrop::new(Vec::new())) };
            }
            jsonschema::__private::stacks::Stack::new(&ITEMS, &AT_EXIT)
        };
    }
}
