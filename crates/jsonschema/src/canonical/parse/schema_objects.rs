//! Parsing many schemas of one document, each on its own, over definition bodies parsed once.
use std::{convert::Infallible, mem, sync::Arc};

use ahash::AHashSet;
use referencing::{Draft, Resolver};
use serde_json::Value;

use super::{
    address, definition_origins, is_written_in, parse_rounds, Assumptions, DocumentParse,
    DynamicScope, KeepParts, KnownTargets, Notes, ParseOutput, ParseState, Recording, Schema,
    Scope, UnnotedNodes,
};
use crate::canonical::context::{Allowance, CanonicalizationContext};

/// A schema of the document to parse, with where it resolves its references from. No root is inside
/// another.
pub(crate) struct SchemaRoot<'a> {
    pub(crate) pointer: String,
    pub(crate) schema: &'a Value,
    pub(crate) resolver: Resolver<'a>,
    /// The draft of the resource holding it.
    pub(crate) draft: Draft,
}

/// Stands for the root of a document that is not a schema itself, so no reference leads to it.
static NO_ROOT: Value = Value::Null;

/// Parse every one of `roots`, noting what each node parsed to. One that fails or has no form leaves
/// the others as they are, and only the definitions it is read through go with it.
///
/// `resolver` is at the base URI of `document`.
pub(crate) fn parse_schemas<'a>(
    document: &'a Value,
    roots: &[SchemaRoot<'a>],
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a>,
    assumptions: &Assumptions,
) -> Option<ParseOutput> {
    let Ok((output, _)) =
        parse_rounds::<Infallible>(assumptions, ctx, |assumptions, tracks_dynamic_scope| {
            Ok(parse_schemas_once(
                document,
                roots,
                ctx,
                resolver,
                assumptions,
                tracks_dynamic_scope,
            ))
        });
    output
}

fn parse_schemas_once<'a>(
    document: &'a Value,
    roots: &[SchemaRoot<'a>],
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a>,
    assumptions: &Assumptions,
    tracks_dynamic_scope: bool,
) -> DocumentParse {
    let mut state = ParseState::new(
        &NO_ROOT,
        resolver.base_uri().as_str(),
        assumptions,
        Recording::Record,
        None,
    );
    state.isolation = Some(Isolation::default());
    if !tracks_dynamic_scope {
        state.dynamic_scope = DynamicScope::Untracked {
            needs_tracking: false,
        };
    }
    for root in roots {
        let scope = Scope::of_resource(root.resolver.clone(), root.draft, ctx);
        state.note_dialect(&scope);
        state.open_schema(Purpose::Report, root.schema, &scope, ctx);
        let parsed = state
            .parse_or_abandon(root.schema, &scope, ctx)
            .ok()
            .flatten();
        state.note_parsed_node(scope.reading(root.schema), parsed.as_ref());
        state.close_schema(parsed, ctx);
        // This attempt is repeated with the scope tracked.
        if state.dynamic_scope.needs_tracking() {
            break;
        }
    }
    state.note_unnoted_subschemas(document, ctx);
    let needs_dynamic_scope = state.dynamic_scope.needs_tracking();
    let notes = state.finished_notes();
    DocumentParse {
        output: Some(ParseOutput {
            root: Schema::truthy(),
            definition_origins: definition_origins(&state),
            read_definitions: state.definitions.clone(),
            definitions: state.definitions,
            is_isolated: true,
            known_targets: KnownTargets::default(),
            has_references: state.facts.has_references,
            reads_draft4_under_a_later_draft: state.facts.reads_draft4_under_a_later_draft,
            pending_choices: state.facts.pending_choices,
            parsed_nodes: notes.parsed_nodes,
            parsed_definitions: state.parsed_definitions,
            kept_parts: state.kept_parts,
            sources: state.sources.clone(),
            definition_scopes: state.definition_scopes,
            with_reference: notes.with_reference,
            union_branches: notes.union_branches,
        }),
        needs_dynamic_scope,
        sources: state.sources,
        written: state.written,
    }
}

/// Keeps the schemas and definitions of one parse apart: each has the allowance of a run and notes
/// of its own, dropped when it turns out to have no form.
#[derive(Default)]
pub(super) struct Isolation<'a> {
    /// The schemas being parsed, outermost first.
    open: Vec<OpenSchema<'a>>,
    /// The notes of the ones that have a form.
    finished: Vec<Notes<'a>>,
    /// The notes of the ones without a form, where the dynamic scope is tracked: a node accepting
    /// nothing under the scope of another schema may accept values under theirs.
    left_out: Vec<Notes<'a>>,
    /// The definitions without one, which are not parsed again.
    declined: AHashSet<Arc<str>>,
}

/// What a schema is parsed for.
pub(super) enum Purpose {
    /// To report what is inside.
    Report,
    /// To know the body a reference leads to.
    Definition(Arc<str>),
    /// To know whether it accepts nothing, as a part of a schema that has no form.
    LeftOut,
}

struct OpenSchema<'a> {
    purpose: Purpose,
    node: usize,
    /// `None` where the dynamic scope is not tracked.
    scope: Option<Scope<'a>>,
    /// What the schema around it noted and may still spend.
    outer_notes: Notes<'a>,
    outer_allowance: Allowance,
}

impl<'a> ParseState<'a, '_> {
    pub(super) fn is_isolated(&self) -> bool {
        self.isolation.is_some()
    }

    pub(super) fn is_declined(&self, key: &str) -> bool {
        self.isolation
            .as_ref()
            .is_some_and(|isolation| isolation.declined.contains(key))
    }

    /// Start `value`, a schema of its own or the body of a definition.
    pub(super) fn open_schema(
        &mut self,
        purpose: Purpose,
        value: &Value,
        scope: &Scope<'a>,
        ctx: &CanonicalizationContext,
    ) {
        if let Some(isolation) = &mut self.isolation {
            isolation.open.push(OpenSchema {
                purpose,
                node: address(value),
                scope: self.dynamic_scope.is_tracked().then(|| scope.clone()),
                outer_notes: mem::take(&mut self.notes),
                outer_allowance: ctx.replace_allowance(Allowance::whole_run()),
            });
        }
    }

    /// End the schema opened last, handing back its form if the run can hold it.
    pub(super) fn close_schema(
        &mut self,
        parsed: Option<Schema>,
        ctx: &CanonicalizationContext,
    ) -> Option<Schema> {
        let Some(isolation) = &mut self.isolation else {
            return parsed;
        };
        let opened = isolation.open.pop().expect("a schema closes once");
        let spent = ctx.replace_allowance(opened.outer_allowance);
        let mut notes = mem::replace(&mut self.notes, opened.outer_notes);
        let reads_another_draft = self.facts.reads_another_draft;
        let form = parsed.filter(|schema| {
            spent.is_exact() && (!reads_another_draft || is_written_in(schema, ctx.root_dialect()))
        });
        let is_left_out = matches!(opened.purpose, Purpose::LeftOut);
        if form.is_some() && !is_left_out {
            isolation.finished.push(notes);
            return form;
        }
        if form.is_none() {
            if let Some(scope) = &opened.scope {
                notes.forget_forms();
                notes.note_unfinished(opened.node, scope);
            }
            if let Purpose::Definition(key) = opened.purpose {
                isolation.declined.insert(key);
            }
        }
        if opened.scope.is_some() {
            isolation.left_out.push(notes);
        }
        form
    }

    pub(super) fn opened_schemas(&self) -> usize {
        self.isolation
            .as_ref()
            .map_or(0, |isolation| isolation.open.len())
    }

    /// Give up on every schema opened after the first `opened`, where the parse failed.
    pub(super) fn abandon_schemas(&mut self, opened: usize, ctx: &CanonicalizationContext) {
        while self.opened_schemas() > opened {
            self.close_schema(None, ctx);
        }
    }

    /// Parse `value` once more on its own and note what is inside.
    pub(super) fn note_isolated_subschema(
        &mut self,
        value: &Value,
        is_union_branch: bool,
        is_left_out: bool,
        scope: &Scope<'a>,
        ctx: &CanonicalizationContext,
    ) {
        let purpose = if is_left_out {
            Purpose::LeftOut
        } else {
            Purpose::Report
        };
        let Ok(scope) = scope.descend_into(value) else {
            return;
        };
        self.open_schema(purpose, value, &scope, ctx);
        if is_union_branch {
            self.keep_next_parts = KeepParts::UnlessSplit;
        }
        // It fails on a reference that leads nowhere, under a keyword the document form does not
        // need.
        let parsed = self.parse_or_abandon(value, &scope, ctx).ok().flatten();
        self.note_copied_subschema(scope.reading(value), is_union_branch, parsed.as_ref());
        self.close_schema(parsed, ctx);
    }

    /// Take the nodes with subschemas left to note off every schema that has a form or, once those have
    /// none left, off the ones without a form.
    pub(super) fn take_unnoted(&mut self) -> (UnnotedNodes<'a>, bool) {
        let mut taken = Notes {
            unnoted: mem::take(&mut self.notes.unnoted),
            ..Notes::default()
        };
        let Some(isolation) = &mut self.isolation else {
            return (taken.unnoted, false);
        };
        for notes in &mut isolation.finished {
            taken.add_unnoted(mem::take(&mut notes.unnoted));
        }
        let is_left_out = taken.unnoted.is_empty();
        if is_left_out {
            for notes in &mut isolation.left_out {
                taken.add_unnoted(mem::take(&mut notes.unnoted));
            }
        }
        (taken.unnoted, is_left_out)
    }

    fn finished_notes(&mut self) -> Notes<'a> {
        let mut all = Notes::default();
        let Some(isolation) = &mut self.isolation else {
            return all;
        };
        for notes in mem::take(&mut isolation.finished) {
            all.extend(notes);
        }
        let mut left_out = Notes::default();
        for notes in mem::take(&mut isolation.left_out) {
            left_out.extend(notes);
        }
        // A schema without a form reports nothing by itself.
        left_out
            .parsed_nodes
            .retain(|node, _| all.parsed_nodes.contains_key(node));
        left_out
            .with_reference
            .retain(|(reading, _)| all.parsed_nodes.contains_key(&reading.node));
        all.extend(left_out);
        all
    }
}
