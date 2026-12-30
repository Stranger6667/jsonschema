//! `unevaluatedProperties`. Compilation builds a `PropertyValidators` tree; reference cycles share
//! one `Arc<OnceLock>` cell.
use crate::hash::{AHashMap, AHashSet};
use referencing::Vocabulary;
use serde_json::{Map, Value};
use std::{
    fmt,
    sync::{Arc, OnceLock},
};

use crate::{
    compiler,
    evaluation::{Annotations, ChildList, ErrorDescription},
    node::SchemaNode,
    paths::{LazyLocation, Location, RefTracker},
    properties::NameSet,
    regex::{Compiled, LazyRegex, LiteralMatcher, SequenceMatcher},
    unfinished_matches::MatchSite,
    validator::{EvaluationResult, Validate, ValidationContext},
    Json, Node, Object, SerdeJson, ValidationError,
};

use super::{
    pattern_properties::invalid_regex,
    properties::{checked_by_unevaluated, SmallPropertiesValidator},
    ref_,
    unevaluated::{self, expect_initialized, Checked, Marking, ReferenceTarget, Subschema},
    CompilationResult,
};

/// The cell reference cycles share while their target compiles.
pub(crate) type PendingPropertyValidators<F = SerdeJson> = Arc<OnceLock<PropertyValidators<F>>>;

/// A reference keyword and the validators of its target.
type PropertyReference<F> = Checked<F, ReferenceTarget<PropertyValidators<F>>>;
type PropertySubschema<F> = Subschema<PropertyValidators<F>>;
type CompiledPropertySubschemas<F> = Vec<(SchemaNode<F>, PropertySubschema<F>)>;

/// Evaluated properties for a schema whose set cannot depend on the instance.
#[derive(Default)]
struct StaticEvaluated {
    names: AHashSet<String>,
    /// `names` for lookups during validation, built by `freeze` once the set is complete.
    lookup: NameSet,
    patterns: Patterns,
    /// `additionalProperties` anywhere evaluates everything.
    saturated: bool,
}

impl StaticEvaluated {
    /// Whether everything `self` evaluates, `other` evaluates too.
    fn is_within(&self, other: &StaticEvaluated) -> bool {
        other.saturated
            || (!self.saturated
                && self.names.iter().all(|name| other.names.contains(name))
                && self
                    .patterns
                    .sources()
                    .all(|source| other.patterns.sources().any(|other| other == source)))
    }

    fn is_empty(&self) -> bool {
        !self.saturated && self.names.is_empty() && self.patterns.is_empty()
    }

    fn extend(&mut self, other: &StaticEvaluated) {
        self.names.extend(other.names.iter().cloned());
        self.patterns.extend(&other.patterns);
        self.saturated |= other.saturated;
    }

    fn copy(&self) -> StaticEvaluated {
        let mut copy = StaticEvaluated::default();
        copy.extend(self);
        copy
    }

    fn freeze(mut self) -> Self {
        self.lookup = NameSet::new(self.names.iter().map(String::as_str));
        self
    }

    #[inline]
    fn covers(&self, property: &str, ctx: &mut ValidationContext) -> bool {
        self.lookup.contains(property) || self.patterns.is_match(property, ctx)
    }
}

impl<F: Json> Contributions<F> {
    /// The properties of `object` these contributions evaluate. Each part's conditions are
    /// checked at most once, and only for a property no other source evaluates.
    fn evaluated_properties<'i>(
        &self,
        instance: &F::Node<'i>,
        object: &<F::Node<'i> as Node<'i, F>>::Object,
        ctx: &mut ValidationContext,
    ) -> Evaluated {
        let mut evaluated = Evaluated::new(object.len());
        if self.base.saturated {
            evaluated.insert_all(object.len());
            return evaluated;
        }
        let mut checked = 0u64;
        let mut holding = 0u64;
        for (index, (property, _)) in object.members().enumerate() {
            let property = property.as_ref();
            if self.base.covers(property, ctx) {
                evaluated.insert(index);
                continue;
            }
            for (position, part) in self.parts.iter().enumerate() {
                let bit = 1u64 << position;
                if (checked & bit != 0 && holding & bit == 0)
                    || !(part.evaluated.saturated || part.evaluated.covers(property, ctx))
                {
                    continue;
                }
                if checked & bit == 0 {
                    checked |= bit;
                    if part
                        .conditions
                        .iter()
                        .all(|condition| condition.holds(instance, object, ctx))
                    {
                        holding |= bit;
                    }
                }
                if holding & bit != 0 {
                    evaluated.insert(index);
                    break;
                }
            }
        }
        evaluated
    }
}

/// Evaluated properties as a set that holds for every instance plus parts that hold under conditions.
///
/// Only the true/false result is exact: a sibling keyword that fails fails the schema anyway, so
/// the parts assume every `allOf` branch and every present `dependentSchemas` entry validates.
struct Contributions<F: Json> {
    base: StaticEvaluated,
    parts: Vec<Part<F>>,
}

struct Part<F: Json> {
    conditions: Vec<Condition<F>>,
    evaluated: StaticEvaluated,
}

enum Condition<F: Json> {
    Present(Arc<F::PreparedKey>),
    Valid(SchemaNode<F>),
    Invalid(SchemaNode<F>),
}

impl<F: Json> Clone for Condition<F> {
    fn clone(&self) -> Self {
        match self {
            Condition::Present(key) => Condition::Present(Arc::clone(key)),
            Condition::Valid(node) => Condition::Valid(node.clone()),
            Condition::Invalid(node) => Condition::Invalid(node.clone()),
        }
    }
}

impl<F: Json> Condition<F> {
    fn holds<'i>(
        &self,
        instance: &F::Node<'i>,
        object: &<F::Node<'i> as Node<'i, F>>::Object,
        ctx: &mut ValidationContext,
    ) -> bool {
        match self {
            Condition::Present(key) => object.get(key).is_some(),
            Condition::Valid(node) => node.is_valid_while_marking(instance, ctx),
            Condition::Invalid(node) => !node.is_valid_while_marking(instance, ctx),
        }
    }

    fn is_on_cycle(&self) -> bool {
        match self {
            Condition::Present(_) => false,
            Condition::Valid(node) | Condition::Invalid(node) => node.is_on_cycle(),
        }
    }

    /// Whether `self` holds exactly where `other` does.
    fn is_same(&self, other: &Condition<F>) -> bool {
        match (self, other) {
            (Condition::Present(key), Condition::Present(other)) => Arc::ptr_eq(key, other),
            (Condition::Valid(node), Condition::Valid(other))
            | (Condition::Invalid(node), Condition::Invalid(other)) => {
                node.has_same_validators(other)
            }
            _ => false,
        }
    }
}

/// What a set of sibling branches may evaluate, which must already be in the base set.
struct Collected<F: Json> {
    parts: Vec<Part<F>>,
    /// `anyOf` / `oneOf` branches: which of them holds is not tracked.
    within_base: Vec<StaticEvaluated>,
}

impl<F: Json> Collected<F> {
    fn new() -> Self {
        Collected {
            parts: Vec::new(),
            within_base: Vec::new(),
        }
    }

    /// Adds `part`, into a part under the same conditions if there is one: several paths to one
    /// `$ref` target bring the same parts.
    fn push_part(&mut self, part: Part<F>) {
        let same = self.parts.iter_mut().find(|existing| {
            existing.conditions.len() == part.conditions.len()
                && existing
                    .conditions
                    .iter()
                    .zip(&part.conditions)
                    .all(|(existing, condition)| existing.is_same(condition))
        });
        match same {
            Some(existing) => {
                if !part.evaluated.is_within(&existing.evaluated) {
                    existing.evaluated.extend(&part.evaluated);
                }
            }
            None => self.parts.push(part),
        }
    }

    /// Drops the branches found since `start` that `out` contains: `out` holds wherever they apply.
    fn drop_branches_within(&mut self, start: usize, out: &StaticEvaluated) {
        let mut index = start;
        while index < self.within_base.len() {
            if self.within_base[index].is_within(out) {
                self.within_base.swap_remove(index);
            } else {
                index += 1;
            }
        }
    }
}

/// What a schema below the root contributes under none of its callers' conditions.
struct Relative<F: Json> {
    evaluated: StaticEvaluated,
    collected: Collected<F>,
}

impl<F: Json> Relative<F> {
    /// Adds these contributions to a caller that reaches them under `conditions`.
    fn add_to(
        &self,
        out: &mut StaticEvaluated,
        conditions: &[Condition<F>],
        collected: &mut Collected<F>,
    ) {
        out.extend(&self.evaluated);
        for part in &self.collected.parts {
            collected.push_part(Part {
                conditions: conditions.iter().chain(&part.conditions).cloned().collect(),
                evaluated: part.evaluated.copy(),
            });
        }
        collected
            .within_base
            .extend(self.collected.within_base.iter().map(StaticEvaluated::copy));
    }
}

/// State of one walk collecting contributions.
struct Walk<F: Json> {
    /// Schemas this path is collecting, to cut reference cycles.
    path: Vec<usize>,
    /// A cycle was cut below the schema collecting now, so what it contributes depends on the path.
    cut: bool,
    /// Contributions of schemas reached along several paths.
    done: AHashMap<usize, Relative<F>>,
}

impl<F: Json> Walk<F> {
    fn new() -> Self {
        Walk {
            path: Vec::new(),
            cut: false,
            done: AHashMap::default(),
        }
    }
}

/// Parts beyond this many make the walk the cheaper path.
const MAX_PARTS: usize = 64;
/// Parts the base set contains are dropped only once it is complete, so collecting allows more.
/// Paths through `then`, `else` or `dependentSchemas` to one `$ref` target bring their parts under
/// other conditions each, and paths through `anyOf` bring its branches again, so without a bound
/// they double at every level.
const MAX_COLLECTED_PARTS: usize = MAX_PARTS * 4;

/// `patternProperties` regexes built with the configured engine, as `patternProperties` builds them.
/// One list per engine keeps the engine choice out of the per-pattern loop.
#[derive(Clone, Default)]
pub(crate) struct Patterns {
    literal: Vec<Pattern<LiteralMatcher>>,
    sequence: Vec<Pattern<SequenceMatcher<LazyRegex>>>,
    fancy: Vec<Pattern<Compiled<fancy_regex::Regex>>>,
    standard: Vec<Pattern<Compiled<regex::Regex>>>,
}

struct Pattern<R> {
    regex: Arc<R>,
    /// The `patternProperties` subschema for this pattern.
    location: Location,
    source: Arc<str>,
}

// Not derived: that would require `R: Clone`, while only the `Arc` is cloned.
impl<R> Clone for Pattern<R> {
    fn clone(&self) -> Self {
        Pattern {
            regex: Arc::clone(&self.regex),
            location: self.location.clone(),
            source: Arc::clone(&self.source),
        }
    }
}

impl Patterns {
    pub(crate) fn push<F: Json>(
        &mut self,
        ctx: &compiler::Context<'_, F>,
        pattern: &str,
    ) -> Result<(), ()> {
        if let Some(optimization) = ctx.analyze_pattern(pattern) {
            self.literal.push(Pattern {
                regex: Arc::new(LiteralMatcher::from(optimization)),
                location: ctx.location().clone(),
                source: pattern.into(),
            });
            return Ok(());
        }
        if let Some(sequence) = ctx.sequence_without_limits(pattern) {
            self.sequence.push(Pattern {
                regex: sequence,
                location: ctx.location().clone(),
                source: pattern.into(),
            });
            return Ok(());
        }
        match ctx.config().pattern_options() {
            crate::options::PatternEngineOptions::FancyRegex { .. } => {
                self.fancy.push(Pattern {
                    regex: ctx.get_or_compile_regex(pattern)?,
                    location: ctx.location().clone(),
                    source: pattern.into(),
                });
            }
            crate::options::PatternEngineOptions::Regex { .. } => {
                self.standard.push(Pattern {
                    regex: ctx.get_or_compile_standard_regex(pattern)?,
                    location: ctx.location().clone(),
                    source: pattern.into(),
                });
            }
        }
        Ok(())
    }

    fn extend(&mut self, other: &Patterns) {
        self.literal.extend(other.literal.iter().cloned());
        self.sequence.extend(other.sequence.iter().cloned());
        self.fancy.extend(other.fancy.iter().cloned());
        self.standard.extend(other.standard.iter().cloned());
    }

    fn is_empty(&self) -> bool {
        self.literal.is_empty()
            && self.sequence.is_empty()
            && self.fancy.is_empty()
            && self.standard.is_empty()
    }

    fn sources(&self) -> impl Iterator<Item = &str> {
        self.literal
            .iter()
            .map(|pattern| &*pattern.source)
            .chain(self.sequence.iter().map(|pattern| &*pattern.source))
            .chain(self.fancy.iter().map(|pattern| &*pattern.source))
            .chain(self.standard.iter().map(|pattern| &*pattern.source))
    }

    #[inline]
    pub(crate) fn is_match(&self, property: &str, ctx: &mut ValidationContext) -> bool {
        self.literal
            .iter()
            .any(|pattern| ctx.is_match(&*pattern.regex, property, || MatchSite::Unlocated))
            || self
                .sequence
                .iter()
                .any(|pattern| ctx.is_match(&*pattern.regex, property, || MatchSite::Unlocated))
            || self
                .fancy
                .iter()
                .any(|pattern| ctx.is_match(&*pattern.regex, property, || MatchSite::Unlocated))
            || self
                .standard
                .iter()
                .any(|pattern| ctx.is_match(&*pattern.regex, property, || MatchSite::Unlocated))
    }
}

/// Members of one object already evaluated, by their position in it.
struct Evaluated {
    first: u64,
    rest: Vec<u64>,
    count: usize,
    members: usize,
    /// `$ref` targets already marked into this set: marking one again adds nothing.
    marked: AHashSet<usize>,
}

impl Evaluated {
    fn new(members: usize) -> Self {
        Evaluated {
            first: 0,
            rest: vec![0; members.saturating_sub(1) / 64],
            count: 0,
            members,
            marked: AHashSet::default(),
        }
    }

    #[inline]
    fn contains(&self, index: usize) -> bool {
        let word = match index / 64 {
            0 => self.first,
            word => self.rest[word - 1],
        };
        word & (1 << (index % 64)) != 0
    }

    #[inline]
    fn insert(&mut self, index: usize) {
        let bit = 1 << (index % 64);
        let word = match index / 64 {
            0 => &mut self.first,
            word => &mut self.rest[word - 1],
        };
        if *word & bit == 0 {
            *word |= bit;
            self.count += 1;
        }
    }

    fn insert_all(&mut self, members: usize) {
        self.first = u64::MAX;
        self.rest.fill(u64::MAX);
        self.count = members;
    }

    fn count(&self) -> usize {
        self.count
    }

    /// Whether every member is evaluated, so that no other schema can add one.
    #[inline]
    fn is_complete(&self) -> bool {
        self.count == self.members
    }
}

pub(crate) struct PropertyValidators<F: Json = SerdeJson> {
    /// Property names from "properties" keyword for O(1) lookup
    properties: AHashSet<String>,
    additional: Option<SchemaNode<F>>,
    pattern_properties: Patterns,
    unevaluated: Option<SchemaNode<F>>,
    all_of: CompiledPropertySubschemas<F>,
    any_of: CompiledPropertySubschemas<F>,
    one_of: CompiledPropertySubschemas<F>,
    conditional: Option<Box<ConditionalValidators<F>>>,
    ref_: Option<PropertyReference<F>>,
    dynamic_ref: Option<PropertyReference<F>>,
    recursive_ref: Option<PropertyReference<F>>,
    /// Dependent schema validators from "dependentSchemas" keyword.
    /// `Arc` keeps this struct `Clone` for the pending cell: `F::PreparedKey` itself has no `Clone` bound.
    dependent: Vec<DependentEntry<F>>,
    /// The cell references back into this schema point at, when this is a copy of it.
    referenced: Option<PendingPropertyValidators<F>>,
}

impl<F: Json> Drop for PropertyValidators<F> {
    fn drop(&mut self) {
        unevaluated::drop_references([
            self.ref_.take(),
            self.dynamic_ref.take(),
            self.recursive_ref.take(),
        ]);
    }
}

impl<F: Json> Clone for PropertyValidators<F> {
    fn clone(&self) -> Self {
        PropertyValidators {
            properties: self.properties.clone(),
            additional: self.additional.clone(),
            pattern_properties: self.pattern_properties.clone(),
            unevaluated: self.unevaluated.clone(),
            all_of: self.all_of.clone(),
            any_of: self.any_of.clone(),
            one_of: self.one_of.clone(),
            conditional: self.conditional.clone(),
            ref_: self.ref_.clone(),
            dynamic_ref: self.dynamic_ref.clone(),
            recursive_ref: self.recursive_ref.clone(),
            dependent: self.dependent.clone(),
            referenced: self.referenced.clone(),
        }
    }
}

impl<F: Json> fmt::Debug for PropertyValidators<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PropertyValidators").finish_non_exhaustive()
    }
}

/// Conditional validators from "if/then/else" keywords
struct ConditionalValidators<F: Json = SerdeJson> {
    condition: SchemaNode<F>,
    /// `None` for a boolean `if`, which evaluates nothing.
    if_: Option<PropertySubschema<F>>,
    then_: Option<Checked<F, PropertySubschema<F>>>,
    else_: Option<Checked<F, PropertySubschema<F>>>,
}

impl<F: Json> Clone for ConditionalValidators<F> {
    fn clone(&self) -> Self {
        ConditionalValidators {
            condition: self.condition.clone(),
            if_: self.if_.clone(),
            then_: self.then_.clone(),
            else_: self.else_.clone(),
        }
    }
}

impl<F: Json> PropertyValidators<F> {
    /// Collects what this schema evaluates into `out` and, under `conditions`, into parts;
    /// `false` if the set depends on the instance in a way the parts cannot express.
    fn collect_contributions(
        &self,
        root: bool,
        out: &mut StaticEvaluated,
        conditions: &[Condition<F>],
        collected: &mut Collected<F>,
        walk: &mut Walk<F>,
        marking: Marking,
    ) -> bool {
        if self.dynamic_ref.is_some()
            || self.recursive_ref.is_some()
            || (!root && self.unevaluated.is_some())
        {
            return false;
        }
        // A cycle returns to a node this path is already collecting.
        let id = std::ptr::from_ref(self) as usize;
        if walk.path.contains(&id) {
            walk.cut = true;
            return true;
        }
        walk.path.push(id);
        let branches = collected.within_base.len();
        let collected_all = self
            .collect_contributions_inner(out, conditions, collected, walk, marking)
            && collected.parts.len() <= MAX_COLLECTED_PARTS
            && collected.within_base.len() <= MAX_COLLECTED_PARTS;
        walk.path.pop();
        collected.drop_branches_within(branches, out);
        collected_all
    }

    /// [`Self::collect_contributions`] below the root for a `$ref` target other references share.
    /// Every condition a schema adds extends its caller's, so what it contributes under none of
    /// them serves every path that reaches it.
    fn collect_shared_contributions(
        &self,
        out: &mut StaticEvaluated,
        conditions: &[Condition<F>],
        collected: &mut Collected<F>,
        walk: &mut Walk<F>,
    ) -> bool {
        let id = std::ptr::from_ref(self) as usize;
        if let Some(relative) = walk.done.get(&id) {
            relative.add_to(out, conditions, collected);
            return true;
        }
        let mut relative = Relative {
            evaluated: StaticEvaluated::default(),
            collected: Collected::new(),
        };
        let outer_cut = std::mem::replace(&mut walk.cut, false);
        let collected_all = self.collect_contributions(
            false,
            &mut relative.evaluated,
            &[],
            &mut relative.collected,
            walk,
            Marking::Verdict,
        );
        let cut = std::mem::replace(&mut walk.cut, outer_cut);
        walk.cut |= cut;
        if collected_all {
            relative.add_to(out, conditions, collected);
            if !cut {
                walk.done.insert(id, relative);
            }
        }
        collected_all
    }

    fn collect_contributions_inner(
        &self,
        out: &mut StaticEvaluated,
        conditions: &[Condition<F>],
        collected: &mut Collected<F>,
        walk: &mut Walk<F>,
        marking: Marking,
    ) -> bool {
        out.names.extend(self.properties.iter().cloned());
        out.patterns.extend(&self.pattern_properties);
        out.saturated |= self.additional.is_some();
        // A subschema that fails evaluates nothing: when reporting, each one this schema applies in
        // place is a part that holds only where it validates. Below it, the ones they apply in
        // place validate whenever they do.
        let report = marking == Marking::Report;
        let guarded = |check: Condition<F>| {
            let mut nested = conditions.to_vec();
            nested.push(check);
            nested
        };
        for (node, branch) in &self.all_of {
            let collected_all = if report {
                Self::collect_part(
                    branch,
                    guarded(Condition::Valid(node.clone())),
                    collected,
                    walk,
                    Marking::Verdict,
                )
            } else {
                branch.collect_contributions(
                    false,
                    out,
                    conditions,
                    collected,
                    walk,
                    Marking::Verdict,
                )
            };
            if !collected_all {
                return false;
            }
        }
        if let Some(ref_) = &self.ref_ {
            let target = ref_.validators.get();
            let collected_all = match ref_.check().filter(|_| report) {
                Some(check) => Self::collect_part(
                    &target,
                    guarded(Condition::Valid(check.clone())),
                    collected,
                    walk,
                    Marking::Verdict,
                ),
                None if ref_.validators.is_shared() => {
                    target.collect_shared_contributions(out, conditions, collected, walk)
                }
                None => target.collect_contributions(
                    false,
                    out,
                    conditions,
                    collected,
                    walk,
                    Marking::Verdict,
                ),
            };
            if !collected_all {
                return false;
            }
        }
        for (key, dependent) in &self.dependent {
            let mut nested = guarded(Condition::Present(Arc::clone(key)));
            if let Some(check) = dependent.check().filter(|_| report) {
                nested.push(Condition::Valid(check.clone()));
            }
            if !Self::collect_part(
                &dependent.validators,
                nested,
                collected,
                walk,
                Marking::Verdict,
            ) {
                return false;
            }
        }
        if let Some(conditional) = &self.conditional {
            let when_valid = guarded(Condition::Valid(conditional.condition.clone()));
            let mut evaluated = StaticEvaluated::default();
            if let Some(if_) = &conditional.if_ {
                if !if_.collect_contributions(
                    false,
                    &mut evaluated,
                    &when_valid,
                    collected,
                    walk,
                    Marking::Verdict,
                ) {
                    return false;
                }
            }
            if let Some(then_) = &conditional.then_ {
                let collected_all = match then_.check().filter(|_| report) {
                    Some(check) => {
                        let mut nested = when_valid.clone();
                        nested.push(Condition::Valid(check.clone()));
                        Self::collect_part(
                            &then_.validators,
                            nested,
                            collected,
                            walk,
                            Marking::Verdict,
                        )
                    }
                    None => then_.validators.collect_contributions(
                        false,
                        &mut evaluated,
                        &when_valid,
                        collected,
                        walk,
                        Marking::Verdict,
                    ),
                };
                if !collected_all {
                    return false;
                }
            }
            collected.push_part(Part {
                conditions: when_valid,
                evaluated,
            });
            if let Some(else_) = &conditional.else_ {
                let mut when_invalid = guarded(Condition::Invalid(conditional.condition.clone()));
                if let Some(check) = else_.check().filter(|_| report) {
                    when_invalid.push(Condition::Valid(check.clone()));
                }
                if !Self::collect_part(
                    &else_.validators,
                    when_invalid,
                    collected,
                    walk,
                    Marking::Verdict,
                ) {
                    return false;
                }
            }
        }
        for (_, branch) in self.any_of.iter().chain(&self.one_of) {
            let mut evaluated = StaticEvaluated::default();
            let mut nested = Collected::new();
            if !branch.collect_contributions(
                false,
                &mut evaluated,
                &[],
                &mut nested,
                walk,
                Marking::Verdict,
            ) || !nested.parts.iter().all(|part| part.evaluated.is_empty())
            {
                return false;
            }
            collected.within_base.push(evaluated);
            collected.within_base.extend(nested.within_base);
        }
        true
    }

    fn collect_part(
        branch: &PropertyValidators<F>,
        conditions: Vec<Condition<F>>,
        collected: &mut Collected<F>,
        walk: &mut Walk<F>,
        marking: Marking,
    ) -> bool {
        let mut evaluated = StaticEvaluated::default();
        if !branch.collect_contributions(
            false,
            &mut evaluated,
            &conditions,
            collected,
            walk,
            marking,
        ) {
            return false;
        }
        collected.push_part(Part {
            conditions,
            evaluated,
        });
        true
    }

    /// Core implementation for marking evaluated properties.
    ///
    /// When `include_unevaluated` is `true` (used by `is_valid`/`validate`), also marks
    /// properties validated by `unevaluatedProperties` itself — needed so nested schemas
    /// can propagate evaluations upward. When `false` (used by `evaluate`), those properties
    /// are left unmarked so `evaluate_instance()` is called on them to collect annotations.
    fn mark_evaluated_properties_impl(
        &self,
        instance: &F::Node<'_>,
        properties: &mut Evaluated,
        ctx: &mut ValidationContext,
        include_unevaluated: bool,
        marking: Marking,
    ) {
        // Break cycles from self-referential `$dynamicRef`/`$recursiveRef` where the
        // pending node resolves back to this same validators for the same instance.
        let validators_id = std::ptr::from_ref(self) as usize;
        if ctx.enter_marking::<F>(validators_id, instance) {
            return;
        }
        self.mark_evaluated_properties_inner(
            instance,
            properties,
            ctx,
            include_unevaluated,
            marking,
        );
        if instance.identity().is_some() {
            ctx.exit_marking();
        }
    }

    fn mark_evaluated_properties_inner(
        &self,
        instance: &F::Node<'_>,
        properties: &mut Evaluated,
        ctx: &mut ValidationContext,
        include_unevaluated: bool,
        marking: Marking,
    ) {
        for reference in [&self.ref_, &self.recursive_ref, &self.dynamic_ref]
            .into_iter()
            .flatten()
        {
            if properties.is_complete() {
                return;
            }
            if reference.counts(instance, ctx, marking) {
                let target = reference.validators.get();
                // A `$ref` target is reached along many paths, which would otherwise repeat its walk
                // once per path
                if properties
                    .marked
                    .insert(std::ptr::from_ref(&*target) as usize)
                {
                    let marking = reference.validators.marking(marking);
                    target.mark_evaluated_properties(instance, properties, ctx, marking);
                }
            }
        }

        if let Some(obj) = instance.as_object() {
            if !self.properties.is_empty() {
                for (index, (property, _)) in obj.members().enumerate() {
                    if self.properties.contains(property.as_ref()) {
                        properties.insert(index);
                    }
                }
            }

            if !self.pattern_properties.is_empty() {
                for (index, (property, _)) in obj.members().enumerate() {
                    if properties.contains(index) {
                        continue; // Already marked by "properties"
                    }
                    if self.pattern_properties.is_match(property.as_ref(), ctx) {
                        properties.insert(index);
                    }
                }
            }

            // `additionalProperties` evaluates what `properties` and `patternProperties` leave, so
            // every member counts.
            if self.additional.is_some() {
                properties.insert_all(obj.len());
            }

            // A nested `unevaluatedProperties` marks the members it accepts for the schemas above
            // it. Skipped when called from evaluate() so evaluate_instance() can collect
            // annotations.
            if include_unevaluated {
                if let Some(unevaluated) = &self.unevaluated {
                    for (index, (_, value)) in obj.members().enumerate() {
                        if properties.contains(index) {
                            continue;
                        }
                        if unevaluated.is_valid(&value, ctx) {
                            properties.insert(index);
                        }
                    }
                }
            }

            for (dep_property, dependent) in &self.dependent {
                if obj.get(&**dep_property).is_some() && dependent.counts(instance, ctx, marking) {
                    dependent.validators.mark_evaluated_properties(
                        instance,
                        properties,
                        ctx,
                        marking.below(),
                    );
                }
            }
        }

        if properties.is_complete() {
            return;
        }

        if let Some(conditional) = &self.conditional {
            conditional.mark_evaluated_properties(instance, properties, ctx, marking);
        }

        for (node, validators) in self.all_of.iter().chain(&self.any_of) {
            if properties.is_complete() {
                return;
            }
            if node.is_valid_while_marking(instance, ctx) {
                validators.mark_evaluated_properties(instance, properties, ctx, Marking::Validated);
            }
        }

        if properties.is_complete() {
            return;
        }

        // Handle "oneOf" keyword - only if exactly one matches
        // Short-circuit: stop checking after finding 2 matches
        let mut match_count = 0;
        let mut matched_validators = None;
        for (node, validators) in &self.one_of {
            if node.is_valid_while_marking(instance, ctx) {
                match_count += 1;
                if match_count > 1 {
                    break; // More than one match, don't mark any properties
                }
                matched_validators = Some(validators);
            }
        }
        if match_count == 1 {
            if let Some(validators) = matched_validators {
                validators.mark_evaluated_properties(instance, properties, ctx, Marking::Validated);
            }
        }
    }

    /// Mark all properties evaluated by this schema (including by `unevaluatedProperties` itself).
    fn mark_evaluated_properties(
        &self,
        instance: &F::Node<'_>,
        properties: &mut Evaluated,
        ctx: &mut ValidationContext,
        marking: Marking,
    ) {
        if let Some(unevaluated) = &self.unevaluated {
            if unevaluated::evaluates_every_member(unevaluated, marking, ctx) {
                properties.insert_all(properties.members);
                return;
            }
        }
        self.mark_evaluated_properties_impl(instance, properties, ctx, true, marking);
    }

    /// Mark properties evaluated by all keywords *except* `unevaluatedProperties` itself.
    ///
    /// Used in `evaluate()` so that properties that would be covered by `unevaluatedProperties`
    /// are still visited by `evaluate_instance()`, allowing their annotations to be collected.
    fn mark_evaluated_by_other_keywords(
        &self,
        instance: &F::Node<'_>,
        properties: &mut Evaluated,
        ctx: &mut ValidationContext,
    ) {
        self.mark_evaluated_properties_impl(instance, properties, ctx, false, Marking::Report);
    }
}

impl<F: Json> ConditionalValidators<F> {
    fn mark_evaluated_properties(
        &self,
        instance: &F::Node<'_>,
        properties: &mut Evaluated,
        ctx: &mut ValidationContext,
        marking: Marking,
    ) {
        let branch = if self.condition.is_valid_while_marking(instance, ctx) {
            if let Some(if_) = &self.if_ {
                if_.mark_evaluated_properties(instance, properties, ctx, Marking::Validated);
            }
            &self.then_
        } else {
            &self.else_
        };
        if let Some(branch) = branch {
            if branch.counts(instance, ctx, marking) {
                branch.validators.mark_evaluated_properties(
                    instance,
                    properties,
                    ctx,
                    marking.below(),
                );
            }
        }
    }
}

/// Compile all property validators for a schema.
///
/// Recursively builds the `PropertyValidators` tree by examining all keywords that
/// can evaluate properties. Handles circular references via pending nodes cached
/// by schema pointer.
fn compile_property_validators<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
    root: bool,
) -> Result<PropertyValidators<F>, ValidationError<'a>> {
    let deferred = ctx.deferred_property_targets();
    let pending = Arc::new(OnceLock::new());
    fill_property_validators(ctx, parent, root, &pending)?;
    ctx.compile_deferred_property_targets(deferred)?;
    // References back into this schema hold the cell weakly, so the copy keeps it for them
    if Arc::weak_count(&pending) > 0 {
        let mut validators = expect_initialized(&pending).clone();
        validators.referenced = Some(pending);
        return Ok(validators);
    }
    Ok(Arc::try_unwrap(pending)
        .ok()
        .and_then(OnceLock::into_inner)
        .expect("pending node is initialized before it is returned"))
}

/// The validators of `schema`, which another one applies in place. Every schema around one with
/// `unevaluatedProperties` checks what it evaluates, so those share its validators.
fn compile_subschema<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    schema: &'a Map<String, Value>,
) -> Result<PropertySubschema<F>, ValidationError<'a>> {
    let compile = || compile_property_validators(ctx, schema, false);
    let validators = if unevaluated::keyword(ctx, schema, "unevaluatedProperties").is_some() {
        ctx.property_validators_for_subschema(schema, compile)?
    } else {
        Arc::new(OnceLock::from(compile()?))
    };
    Ok(Subschema::new(validators))
}

/// The validators of the `$ref` target `parent`, into the cell references to it share.
fn fill_target_property_validators<'a, F: Json>(
    ctx: &compiler::Context<'a, F>,
    parent: &'a Map<String, Value>,
    pending: &PendingPropertyValidators<F>,
) -> Result<(), ValidationError<'static>> {
    fill_property_validators(ctx, parent, false, pending).map_err(ValidationError::to_owned)
}

/// The same compilation, into the cell cyclic references share.
/// `root` is the schema with the keyword, the only one whose subschemas are checked: below it, a
/// subschema that validates implies every one it applies in place.
fn fill_property_validators<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
    root: bool,
    pending: &PendingPropertyValidators<F>,
) -> Result<(), ValidationError<'a>> {
    // Cache the cell before compiling to handle circular refs
    let shadowed = ctx.cache_pending_property_validators_for_schema(parent, pending.clone());

    let applicator = ctx.has_vocabulary(&Vocabulary::Applicator);

    let validators = PropertyValidators {
        properties: if applicator {
            compile_properties(ctx, parent)?
        } else {
            AHashSet::default()
        },
        additional: if applicator {
            compile_additional(ctx, parent)?
        } else {
            None
        },
        pattern_properties: if applicator {
            compile_pattern_properties(ctx, parent)?
        } else {
            Patterns::default()
        },
        unevaluated: compile_unevaluated(ctx, parent)?,
        all_of: if applicator {
            compile_all_of(ctx, parent)?
        } else {
            Vec::new()
        },
        any_of: if applicator {
            compile_any_of(ctx, parent)?
        } else {
            Vec::new()
        },
        one_of: if applicator {
            compile_one_of(ctx, parent)?
        } else {
            Vec::new()
        },
        conditional: if applicator {
            compile_conditional(ctx, parent, root)?
        } else {
            None
        },
        ref_: compile_ref(ctx, parent, root).map_err(ValidationError::to_owned)?,
        dynamic_ref: compile_dynamic_ref(ctx, parent, root).map_err(ValidationError::to_owned)?,
        recursive_ref: compile_recursive_ref(ctx, parent, root)?,
        dependent: if applicator {
            compile_dependent(ctx, parent, root)?
        } else {
            Vec::new()
        },
        referenced: None,
    };

    pending
        .set(validators)
        .expect("pending node should not be initialized yet");

    // Hand the entry back to an outer compilation of the same schema, if any
    ctx.restore_pending_property_validators_for_schema(parent, shadowed);

    Ok(())
}

fn compile_properties<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
) -> Result<AHashSet<String>, ValidationError<'a>> {
    let Some(Value::Object(map)) = unevaluated::keyword(ctx, parent, "properties") else {
        return Ok(AHashSet::default());
    };
    // Only need property names for evaluation tracking, not the validators
    Ok(map.keys().cloned().collect())
}

fn compile_additional<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
) -> Result<Option<SchemaNode<F>>, ValidationError<'a>> {
    let Some(subschema) = unevaluated::keyword(ctx, parent, "additionalProperties") else {
        return Ok(None);
    };

    let additional_ctx = ctx.new_at_location("additionalProperties");
    let node = compiler::compile(&additional_ctx, additional_ctx.as_resource_ref(subschema))
        .map_err(ValidationError::to_owned)?;
    Ok(Some(node))
}

fn compile_pattern_properties<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
) -> Result<Patterns, ValidationError<'a>> {
    let Some(Value::Object(patterns)) = unevaluated::keyword(ctx, parent, "patternProperties")
    else {
        return Ok(Patterns::default());
    };

    let pat_ctx = ctx.new_at_location("patternProperties");
    let mut result = Patterns::default();

    for pattern in patterns.keys() {
        let schema_ctx = pat_ctx.new_at_location(pattern.as_str());
        let Ok(()) = result.push(&schema_ctx, pattern) else {
            return Err(invalid_regex(&schema_ctx, pattern));
        };
    }

    Ok(result)
}

fn compile_unevaluated<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
) -> Result<Option<SchemaNode<F>>, ValidationError<'a>> {
    let Some(subschema) = unevaluated::keyword(ctx, parent, "unevaluatedProperties") else {
        return Ok(None);
    };

    let unevaluated_ctx = ctx.new_at_location("unevaluatedProperties");
    let node = compiler::compile(&unevaluated_ctx, unevaluated_ctx.as_resource_ref(subschema))
        .map_err(ValidationError::to_owned)?;
    Ok(Some(node))
}

fn compile_all_of<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
) -> Result<CompiledPropertySubschemas<F>, ValidationError<'a>> {
    let Some(Some(subschemas)) = unevaluated::keyword(ctx, parent, "allOf").map(Value::as_array)
    else {
        return Ok(Vec::new());
    };

    let all_of_ctx = ctx.new_at_location("allOf");
    let mut result = Vec::with_capacity(subschemas.len());

    for (idx, subschema) in subschemas.iter().enumerate() {
        let subschema_ctx = all_of_ctx.new_at_location(idx);
        let resource = subschema_ctx.as_resource_ref(subschema);
        let node =
            compiler::compile(&subschema_ctx, resource).map_err(ValidationError::to_owned)?;

        if let Value::Object(obj) = subschema {
            let inner_ctx = subschema_ctx.in_subresource(resource)?;
            let validators = compile_subschema(&inner_ctx, obj)?;
            result.push((node, validators));
        }
    }

    Ok(result)
}

fn compile_any_of<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
) -> Result<CompiledPropertySubschemas<F>, ValidationError<'a>> {
    let Some(Some(subschemas)) = unevaluated::keyword(ctx, parent, "anyOf").map(Value::as_array)
    else {
        return Ok(Vec::new());
    };

    let any_of_ctx = ctx.new_at_location("anyOf");
    let mut result = Vec::with_capacity(subschemas.len());

    for (idx, subschema) in subschemas.iter().enumerate() {
        let subschema_ctx = any_of_ctx.new_at_location(idx);
        let resource = subschema_ctx.as_resource_ref(subschema);
        let node =
            compiler::compile(&subschema_ctx, resource).map_err(ValidationError::to_owned)?;

        if let Value::Object(obj) = subschema {
            let inner_ctx = subschema_ctx.in_subresource(resource)?;
            let validators = compile_subschema(&inner_ctx, obj)?;
            result.push((node, validators));
        }
    }

    Ok(result)
}

fn compile_one_of<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
) -> Result<CompiledPropertySubschemas<F>, ValidationError<'a>> {
    let Some(Some(subschemas)) = unevaluated::keyword(ctx, parent, "oneOf").map(Value::as_array)
    else {
        return Ok(Vec::new());
    };

    let one_of_ctx = ctx.new_at_location("oneOf");
    let mut result = Vec::with_capacity(subschemas.len());

    for (idx, subschema) in subschemas.iter().enumerate() {
        let subschema_ctx = one_of_ctx.new_at_location(idx);
        let resource = subschema_ctx.as_resource_ref(subschema);
        let node =
            compiler::compile(&subschema_ctx, resource).map_err(ValidationError::to_owned)?;

        if let Value::Object(obj) = subschema {
            let inner_ctx = subschema_ctx.in_subresource(resource)?;
            let validators = compile_subschema(&inner_ctx, obj)?;
            result.push((node, validators));
        }
    }

    Ok(result)
}

/// Compile the property validators for a `then`/`else` branch, entering its subresource so a
/// nested `$id` shifts the base URI for anything resolved inside it.
fn compile_branch<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
    keyword: &'static str,
    root: bool,
) -> Result<Option<Checked<F, PropertySubschema<F>>>, ValidationError<'a>> {
    let Some(value) = parent.get(keyword) else {
        return Ok(None);
    };
    let Value::Object(schema) = value else {
        return Ok(None);
    };
    let branch_ctx = ctx.new_at_location(keyword);
    let inner_ctx = branch_ctx.in_subresource(branch_ctx.as_resource_ref(value))?;
    let check = if root {
        Some(unevaluated::subschema(&branch_ctx, value).map_err(ValidationError::to_owned)?)
    } else {
        None
    };
    Ok(Some(Checked::new(
        check,
        compile_subschema(&inner_ctx, schema)?,
    )))
}

fn compile_conditional<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
    root: bool,
) -> Result<Option<Box<ConditionalValidators<F>>>, ValidationError<'a>> {
    let Some(if_value @ (Value::Object(_) | Value::Bool(_))) =
        unevaluated::keyword(ctx, parent, "if")
    else {
        return Ok(None);
    };
    let if_ctx = ctx.new_at_location("if");
    let if_resource = if_ctx.as_resource_ref(if_value);
    let condition = compiler::compile(&if_ctx, if_resource).map_err(ValidationError::to_owned)?;
    let if_ = if let Value::Object(if_schema) = if_value {
        let if_inner_ctx = if_ctx.in_subresource(if_resource)?;
        Some(compile_subschema(&if_inner_ctx, if_schema)?)
    } else {
        None
    };

    let then_ = compile_branch(ctx, parent, "then", root)?;
    let else_ = compile_branch(ctx, parent, "else", root)?;

    Ok(Some(Box::new(ConditionalValidators {
        condition,
        if_,
        then_,
        else_,
    })))
}

fn compile_ref<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &Map<String, Value>,
    root: bool,
) -> Result<Option<PropertyReference<F>>, ValidationError<'a>> {
    let Some(Value::String(reference)) = unevaluated::keyword(ctx, parent, "$ref") else {
        return Ok(None);
    };

    let Some(resolved) = unevaluated::target(ctx, ctx.lookup(reference))? else {
        return Ok(None);
    };

    let target = ref_::locate_reference_target(ctx, "$ref", reference, &resolved)
        .map_err(ValidationError::from)?;
    let (contents, resolver, draft) = resolved.into_inner();
    if let Value::Object(subschema) = &contents {
        let vocabularies = resolver.find_vocabularies(draft, contents);
        // At the target's own location, the same for every reference to it
        let ref_ctx = ctx
            .with_resolver_and_draft(resolver, draft, vocabularies, target.location)?
            .with_resource_start(target.resource_start);

        let check = if root {
            unevaluated::reference(ctx, parent, "$ref").map_err(ValidationError::to_owned)?
        } else {
            None
        };
        let validators =
            ref_ctx.property_validators_for_target(subschema, fill_target_property_validators)?;
        Ok(Some(Checked::new(check, validators)))
    } else {
        Ok(None)
    }
}

fn compile_dynamic_ref<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &Map<String, Value>,
    root: bool,
) -> Result<Option<PropertyReference<F>>, ValidationError<'a>> {
    let Some(Value::String(reference)) = unevaluated::keyword(ctx, parent, "$dynamicRef") else {
        return Ok(None);
    };

    let Some(resolved) = unevaluated::target(ctx, ctx.lookup_dynamic_ref(reference))? else {
        return Ok(None);
    };

    let target = ref_::locate_reference_target(ctx, "$dynamicRef", reference, &resolved)
        .map_err(ValidationError::from)?;
    let (contents, resolver, draft) = resolved.into_inner();
    if let Value::Object(subschema) = &contents {
        let vocabularies = resolver.find_vocabularies(draft, contents);
        // At the target's own location, the same for every reference to it
        let ref_ctx = ctx
            .with_resolver_and_draft(resolver, draft, vocabularies, target.location)?
            .with_resource_start(target.resource_start);

        let check = if root {
            unevaluated::reference(ctx, parent, "$dynamicRef").map_err(ValidationError::to_owned)?
        } else {
            None
        };
        let validators =
            ref_ctx.property_validators_for_target(subschema, fill_target_property_validators)?;
        Ok(Some(Checked::new(check, validators)))
    } else {
        Ok(None)
    }
}

fn compile_recursive_ref<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &Map<String, Value>,
    root: bool,
) -> Result<Option<PropertyReference<F>>, ValidationError<'a>> {
    let Some(Value::String(reference)) = unevaluated::keyword(ctx, parent, "$recursiveRef") else {
        return Ok(None);
    };

    // For $recursiveRef, we need to resolve the reference and check if it's already being compiled
    let resolved = ctx
        .lookup_recursive_reference()
        .map_err(ValidationError::from)?;

    // Create context for the resolved reference and check its cache key
    let target = ref_::locate_reference_target(ctx, "$recursiveRef", reference, &resolved)
        .map_err(ValidationError::from)?;
    let (contents, resolver, draft) = resolved.into_inner();
    if let Value::Object(subschema) = &contents {
        let vocabularies = resolver.find_vocabularies(draft, contents);
        // At the target's own location, the same for every reference to it
        let ref_ctx = ctx
            .with_resolver_and_draft(resolver, draft, vocabularies, target.location)?
            .with_resource_start(target.resource_start);

        let check = if root {
            unevaluated::reference(ctx, parent, "$recursiveRef")
                .map_err(ValidationError::to_owned)?
        } else {
            None
        };
        let validators =
            ref_ctx.property_validators_for_target(subschema, fill_target_property_validators)?;
        Ok(Some(Checked::new(check, validators)))
    } else {
        Ok(None)
    }
}

type DependentEntry<F> = (
    Arc<<F as Json>::PreparedKey>,
    Checked<F, PropertySubschema<F>>,
);

fn compile_dependent<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
    root: bool,
) -> Result<Vec<DependentEntry<F>>, ValidationError<'a>> {
    let Some(Value::Object(map)) = unevaluated::keyword(ctx, parent, "dependentSchemas") else {
        return Ok(Vec::new());
    };

    let dependent_ctx = ctx.new_at_location("dependentSchemas");
    let mut result = Vec::with_capacity(map.len());

    for (property, subschema) in map {
        if let Value::Object(obj) = subschema {
            let property_ctx = dependent_ctx.new_at_location(property.as_str());
            let inner_ctx = property_ctx.in_subresource(property_ctx.as_resource_ref(subschema))?;
            let check = if root {
                Some(unevaluated::subschema(&property_ctx, subschema)?)
            } else {
                None
            };
            let validators = compile_subschema(&inner_ctx, obj)?;
            result.push((
                Arc::new(F::prepare_key(property)),
                Checked::new(check, validators),
            ));
        }
    }

    Ok(result)
}

/// Validator for the `unevaluatedProperties` keyword.
pub(crate) struct UnevaluatedPropertiesValidator<F: Json = SerdeJson> {
    location: Location,
    validators: PropertyValidators<F>,
    /// The sibling `properties`, which `is_valid` checks in its own walk instead of `properties`.
    own: Option<SmallPropertiesValidator<F>>,
    /// The subschema is `false`, which leaves no name to annotate.
    closed: bool,
    /// Filled on first use: `$ref` targets are wired up only after compilation.
    contributions: OnceLock<Option<Contributions<F>>>,
    report_contributions: OnceLock<Option<Contributions<F>>>,
}

impl<F: Json> UnevaluatedPropertiesValidator<F> {
    #[inline]
    fn own_node(&self, property: &str) -> Option<&SchemaNode<F>> {
        self.own.as_ref()?.find(property)
    }

    fn own_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        self.own
            .as_ref()
            .is_none_or(|own| own.is_valid(instance, ctx))
    }

    /// Only for callers that need the true/false result. A failing `allOf` branch fails the
    /// schema anyway, so including it cannot change that result, but it can drop errors.
    fn contributions(&self) -> Option<&Contributions<F>> {
        self.contributions
            .get_or_init(|| self.collect_contributions(Marking::Verdict))
            .as_ref()
    }

    /// The properties errors and `evaluate()` report as evaluated: a subschema that fails
    /// evaluates none of them.
    fn report_contributions(&self) -> Option<&Contributions<F>> {
        self.report_contributions
            .get_or_init(|| self.collect_contributions(Marking::Report))
            .as_ref()
    }

    /// The properties keywords other than `unevaluatedProperties` evaluate, as errors and
    /// `evaluate()` report them.
    fn evaluated_properties_for_report<'i>(
        &self,
        instance: &F::Node<'i>,
        object: &<F::Node<'i> as Node<'i, F>>::Object,
        ctx: &mut ValidationContext,
    ) -> Evaluated {
        if let Some(contributions) = self.report_contributions() {
            return contributions.evaluated_properties(instance, object, ctx);
        }
        let mut evaluated = Evaluated::new(object.len());
        self.validators
            .mark_evaluated_by_other_keywords(instance, &mut evaluated, ctx);
        evaluated
    }

    fn collect_contributions(&self, marking: Marking) -> Option<Contributions<F>> {
        let mut base = StaticEvaluated::default();
        let mut collected = Collected::new();
        if !self.validators.collect_contributions(
            true,
            &mut base,
            &[],
            &mut collected,
            &mut Walk::new(),
            marking,
        ) || !collected
            .within_base
            .iter()
            .all(|evaluated| evaluated.is_within(&base))
        {
            return None;
        }
        // A condition on a cycle can come back to this keyword on the same instance. Only marking
        // stops there.
        if collected
            .parts
            .iter()
            .flat_map(|part| &part.conditions)
            .any(Condition::is_on_cycle)
        {
            return None;
        }
        let parts: Vec<_> = collected
            .parts
            .into_iter()
            .filter(|part| !part.evaluated.is_within(&base))
            .map(|part| Part {
                evaluated: part.evaluated.freeze(),
                ..part
            })
            .collect();
        (parts.len() <= MAX_PARTS).then(|| Contributions {
            base: base.freeze(),
            parts,
        })
    }
}

impl UnevaluatedPropertiesValidator {
    pub(crate) fn compile<'a, F: Json>(
        ctx: &'a compiler::Context<F>,
        parent: &'a Map<String, Value>,
    ) -> CompilationResult<'a, F> {
        let validators =
            compile_property_validators(ctx, parent, true).map_err(ValidationError::to_owned)?;
        let own = checked_by_unevaluated(ctx, parent)
            .map(|properties| SmallPropertiesValidator::new(ctx, properties))
            .transpose()
            .map_err(ValidationError::to_owned)?;

        Ok(Box::new(UnevaluatedPropertiesValidator {
            location: ctx.location().join("unevaluatedProperties"),
            validators,
            own,
            closed: parent.get("unevaluatedProperties") == Some(&Value::Bool(false)),
            contributions: OnceLock::new(),
            report_contributions: OnceLock::new(),
        }))
    }
}

impl<F: Json> Validate<F> for UnevaluatedPropertiesValidator<F> {
    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(object) = instance.as_object() {
            let evaluated = self.evaluated_properties_for_report(instance, &object, ctx);

            // Early return if all properties are evaluated
            if evaluated.count() == object.len() {
                return Ok(());
            }

            // Check for unevaluated properties
            let mut unevaluated = Vec::new();
            for (index, (property, value)) in object.members().enumerate() {
                if evaluated.contains(index) {
                    continue;
                }
                // Check against unevaluatedProperties schema
                if let Some(unevaluated_schema) = &self.validators.unevaluated {
                    if !unevaluated_schema.is_valid(&value, ctx) {
                        unevaluated.push(property.as_ref().to_owned());
                    }
                }
            }

            if !unevaluated.is_empty() {
                return Err(ValidationError::unevaluated_properties(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    unevaluated,
                ));
            }
        }
        Ok(())
    }

    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            // A branch checked to see what it evaluates reached this keyword again, and the outer
            // check decides for both.
            if ctx.assume_marking::<F>(std::ptr::from_ref(&self.validators) as usize, instance) {
                return true;
            }
            if let Some(contributions) = self.contributions() {
                if contributions.base.saturated {
                    return self.own_valid(instance, ctx);
                }
                let mut active = 0u64;
                for (index, part) in contributions.parts.iter().enumerate() {
                    if part
                        .conditions
                        .iter()
                        .all(|condition| condition.holds(instance, &object, ctx))
                    {
                        if part.evaluated.saturated {
                            return self.own_valid(instance, ctx);
                        }
                        active |= 1 << index;
                    }
                }
                for (property, value) in object.members() {
                    let property = property.as_ref();
                    if let Some(node) = self.own_node(property) {
                        if !node.is_valid_child(&value, ctx) {
                            return false;
                        }
                        continue;
                    }
                    if contributions.base.covers(property, ctx)
                        || contributions.parts.iter().enumerate().any(|(index, part)| {
                            active & (1 << index) != 0 && part.evaluated.covers(property, ctx)
                        })
                    {
                        continue;
                    }
                    match &self.validators.unevaluated {
                        Some(schema) if schema.is_valid(&value, ctx) => {}
                        _ => return false,
                    }
                }
                return true;
            }
            if !self.own_valid(instance, ctx) {
                return false;
            }
            let mut evaluated = Evaluated::new(object.len());
            self.validators.mark_evaluated_properties_impl(
                instance,
                &mut evaluated,
                ctx,
                true,
                Marking::Verdict,
            );

            // Early return if all properties are evaluated
            if evaluated.count() == object.len() {
                return true;
            }

            for (index, (_, value)) in object.members().enumerate() {
                if evaluated.contains(index) {
                    continue;
                }
                if let Some(unevaluated_schema) = &self.validators.unevaluated {
                    if !unevaluated_schema.is_valid(&value, ctx) {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn evaluate(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        if let Some(object) = instance.as_object() {
            let evaluated = self.evaluated_properties_for_report(instance, &object, ctx);
            let mut children = ChildList::default();
            let mut names = Vec::new();
            let mut unevaluated = Vec::new();
            let mut invalid = false;

            for (index, (property, value)) in object.members().enumerate() {
                if evaluated.contains(index) {
                    continue;
                }
                if let Some(validator) = &self.validators.unevaluated {
                    let child = validator.evaluate_instance_below(
                        &value,
                        &location.push(property.as_ref()),
                        tracker,
                        ctx,
                    );
                    if !child.valid {
                        invalid = true;
                        unevaluated.push(property.as_ref().to_owned());
                    }
                    if !self.closed {
                        names.push(Value::String(property.as_ref().to_owned()));
                    }
                    children.push(ctx.arena(), child);
                }
            }

            let mut errors = Vec::new();
            if !unevaluated.is_empty() {
                errors.push(ErrorDescription::from_validation_error(
                    &ValidationError::unevaluated_properties(
                        self.location.clone(),
                        crate::paths::capture_evaluation_path(tracker, &self.location),
                        location.into(),
                        instance.lazy_value(),
                        unevaluated,
                    ),
                ));
            }

            let annotations = (!self.closed).then(|| Annotations::new(Value::Array(names)));
            if invalid {
                EvaluationResult::Invalid {
                    errors,
                    children,
                    annotations,
                }
            } else {
                EvaluationResult::Valid {
                    annotations,
                    children,
                }
            }
        } else {
            EvaluationResult::valid_empty()
        }
    }
}

pub(crate) fn compile<'a, F: Json>(
    ctx: &'a compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    // Only `evaluate` runs `true`; the results the other methods keep don't depend on it
    if *schema != Value::Bool(true) {
        ctx.record_unevaluated();
    }
    Some(UnevaluatedPropertiesValidator::compile(ctx, parent))
}

#[cfg(test)]
mod tests {
    use crate::{error::ValidationErrorKind, tests_util};
    use serde_json::{json, Map, Value};
    use test_case::{test_case, test_matrix};

    const LONG: &str = "aaaaaaaaXXbbbbbbbb";
    const LONG_OTHER_MIDDLE: &str = "aaaaaaaaYYbbbbbbbb";

    fn declaring(names: &[&str], extra: usize) -> Value {
        let mut properties: Map<String, Value> = names
            .iter()
            .map(|name| ((*name).to_owned(), json!({})))
            .collect();
        properties.extend((0..extra).map(|index| (format!("p{index}"), json!({}))));
        json!({"properties": properties, "unevaluatedProperties": false})
    }

    fn declaring_conditionally(names: &[&str]) -> Value {
        let properties: Map<String, Value> = names
            .iter()
            .map(|name| ((*name).to_owned(), json!({})))
            .collect();
        json!({
            "properties": {"kind": {}},
            "if": {"required": ["kind"]},
            "then": {"properties": properties},
            "unevaluatedProperties": false
        })
    }

    // Names of every length class, in a small set, a set past the bucket threshold, and a set
    // that applies under a condition.
    #[test_case(&declaring(&["ab", "parameters", LONG], 0), &json!({"ab": 1, "parameters": 1, LONG: 1}), true; "small set, declared")]
    #[test_case(&declaring(&["ab", "parameters", LONG], 0), &json!({"abc": 1}), false; "small set, longer short name")]
    #[test_case(&declaring(&["ab", "parameters", LONG], 0), &json!({"parameterz": 1}), false; "small set, same length")]
    #[test_case(&declaring(&["ab", "parameters", LONG], 0), &json!({LONG_OTHER_MIDDLE: 1}), false; "small set, other middle")]
    #[test_case(&declaring(&["ab", "parameters", LONG], 20), &json!({"p19": 1, LONG: 1}), true; "big set, declared")]
    #[test_case(&declaring(&["ab", "parameters", LONG], 20), &json!({"p20": 1}), false; "big set, undeclared")]
    #[test_case(&declaring(&["ab", "parameters", LONG], 20), &json!({LONG_OTHER_MIDDLE: 1}), false; "big set, other middle")]
    #[test_case(&declaring_conditionally(&["parameters", LONG]), &json!({"kind": 1, LONG: 1}), true; "condition holds")]
    #[test_case(&declaring_conditionally(&["parameters", LONG]), &json!({"kind": 1, LONG_OTHER_MIDDLE: 1}), false; "condition holds, other middle")]
    #[test_case(&declaring_conditionally(&["parameters", LONG]), &json!({LONG: 1}), false; "condition fails")]
    #[test_case(&json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$recursiveRef": "#foo", "properties": {"a": {}}, "unevaluatedProperties": false}), &json!({"a": 1}), true; "named recursive reference, declared")]
    #[test_case(&json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$recursiveRef": "#foo", "properties": {"a": {}}, "unevaluatedProperties": false}), &json!({"b": 1}), false; "named recursive reference, undeclared")]
    #[test_case(&json!({"anyOf": [{"properties": {"a": {}}, "patternProperties": {"^a": {}}}], "unevaluatedProperties": false}), &json!({"a": 1, "ab": 1}), true; "branch with patterns, declared and matching")]
    #[test_case(&json!({"anyOf": [{"properties": {"a": {}}, "patternProperties": {"^a": {}}}], "unevaluatedProperties": false}), &json!({"a": 1, "b": 1}), false; "branch with patterns, undeclared beside a name both keywords match")]
    #[test_case(&json!({"$defs": {"c": {"properties": {"c": {}}}}, "$ref": "#/$defs/c", "allOf": [{"$ref": "#"}], "unevaluatedProperties": false}), &json!({"c": 1}), true; "reference beside a cycle, declared")]
    #[test_case(&json!({"$defs": {"c": {"properties": {"c": {}}}}, "$ref": "#/$defs/c", "allOf": [{"$ref": "#"}], "unevaluatedProperties": false}), &json!({"d": 1}), false; "reference beside a cycle, undeclared")]
    #[test_case(&json!({"$defs": {"a": {"$ref": "#/$defs/a"}}, "allOf": [{"$ref": "#/$defs/a"}, {"anyOf": [{"properties": {"b": {}}}]}], "unevaluatedProperties": false}), &json!({"b": 1}), true; "self recursive definition beside anyOf, declared")]
    #[test_case(&json!({"$defs": {"a": {"$ref": "#/$defs/a"}}, "allOf": [{"$ref": "#/$defs/a"}, {"anyOf": [{"properties": {"b": {}}}]}], "unevaluatedProperties": false}), &json!({"c": 1}), false; "self recursive definition beside anyOf, undeclared")]
    fn names_evaluated_by_properties(schema: &Value, instance: &Value, valid: bool) {
        tests_util::assert_validity(schema, instance, valid);
    }

    // Declared properties stay checked where something else evaluates every name
    #[test_case(&json!({"properties": {"a": {"type": "string"}}, "allOf": [{"additionalProperties": true}], "unevaluatedProperties": false}), &json!({"a": 1}); "every name evaluated")]
    #[test_case(&json!({"properties": {"a": {"type": "string"}}, "if": {"required": ["k"]}, "then": {"additionalProperties": true}, "unevaluatedProperties": false}), &json!({"k": 1, "a": 1}); "every name evaluated under a condition")]
    fn declared_property_checked_when_every_name_is_evaluated(schema: &Value, instance: &Value) {
        tests_util::is_not_valid(schema, instance);
    }

    fn errors(schema: &Value, instance: &Value) -> Vec<(String, String, String)> {
        let validator = crate::validator_for(schema).expect("schema compiles");
        validator
            .iter_errors(instance)
            .map(|error| {
                (
                    error.instance_path().as_str().to_owned(),
                    error.evaluation_path().as_str().to_owned(),
                    error.to_string(),
                )
            })
            .collect()
    }

    /// `is_valid`, `iter_errors`, `evaluate()` validity and `evaluate()` errors, each error as
    /// a (schema location, message) pair.
    type Outcome = (bool, Vec<(String, String)>, bool, Vec<(String, String)>);

    fn errors_and_evaluation(schema: &Value, instance: &Value) -> Outcome {
        let validator = crate::validator_for(schema).expect("schema compiles");
        let errors = validator
            .iter_errors(instance)
            .map(|error| {
                (
                    error.evaluation_path().as_str().to_owned(),
                    error.to_string(),
                )
            })
            .collect();
        let evaluation = validator.evaluate(instance);
        let evaluation_errors = evaluation
            .iter_errors()
            .map(|entry| (entry.schema_location.to_owned(), entry.error.to_string()))
            .collect();
        (
            validator.is_valid(instance),
            errors,
            evaluation.flag().valid,
            evaluation_errors,
        )
    }

    // Past 64 members the evaluated set spans more than one word; `if: true` forces the walk.
    #[test_case(None, None; "every member declared")]
    #[test_case(Some(66), Some("Unevaluated properties are not allowed ('k66' was unexpected)"); "undeclared member past the first word")]
    #[test_case(Some(3), Some("Unevaluated properties are not allowed ('k3' was unexpected)"); "undeclared member in the first word")]
    fn wide_object(undeclared: Option<usize>, expected: Option<&str>) {
        let names: Vec<String> = (0..70).map(|index| format!("k{index}")).collect();
        let properties: serde_json::Map<String, Value> = names
            .iter()
            .enumerate()
            .filter(|(index, _)| Some(*index) != undeclared)
            .map(|(_, name)| (name.clone(), json!({})))
            .collect();
        let schema =
            json!({"if": true, "then": {"properties": properties}, "unevaluatedProperties": false});
        let instance: Value = names
            .iter()
            .map(|name| (name.clone(), json!(1)))
            .collect::<serde_json::Map<_, _>>()
            .into();
        let validator = crate::validator_for(&schema).expect("schema compiles");
        assert_eq!(validator.is_valid(&instance), expected.is_none());
        assert_eq!(
            validator
                .validate(&instance)
                .err()
                .map(|error| error.to_string())
                .as_deref(),
            expected
        );
        assert_eq!(
            validator.evaluate(&instance).flag().valid,
            expected.is_none()
        );
    }

    // Literal patterns: a prefix, an alternation and an exact name, with and without the walk
    #[test_case(false, "x-tag", true; "prefix")]
    #[test_case(false, "b", true; "alternation")]
    #[test_case(false, "exact", true; "exact")]
    #[test_case(false, "exactly", false; "longer than exact")]
    #[test_case(false, "y-tag", false; "other prefix")]
    #[test_case(true, "x-tag", true; "prefix in the walk")]
    #[test_case(true, "a", true; "alternation in the walk")]
    #[test_case(true, "exactly", false; "longer than exact in the walk")]
    #[test_case(true, "ab", false; "joined alternatives in the walk")]
    fn literal_patterns(walk: bool, name: &str, expected: bool) {
        let mut schema = json!({
            "$defs": {"extensions": {"patternProperties": {"^x-": true, "^(a|b)$": true, "^exact$": true}}},
            "$ref": "#/$defs/extensions",
            "unevaluatedProperties": false
        });
        if walk {
            schema["if"] = json!(true);
        }
        let instance = json!({ name: 1 });
        let validator = crate::validator_for(&schema).expect("schema compiles");
        assert_eq!(validator.is_valid(&instance), expected);
        assert_eq!(validator.validate(&instance).is_ok(), expected);
        assert_eq!(validator.evaluate(&instance).flag().valid, expected);
    }

    const A_UNEXPECTED: &[(&str, &str)] = &[(
        "/unevaluatedProperties",
        "Unevaluated properties are not allowed ('a' was unexpected)",
    )];

    // Boolean and empty subschemas evaluate nothing; the branches they select still do
    #[test_case(&json!({"if": true, "then": {"properties": {"a": {}}}}), &[]; "if true with then")]
    #[test_case(&json!({"if": false, "else": {"properties": {"a": {}}}}), &[]; "if false with else")]
    #[test_case(&json!({"if": true, "else": {"properties": {"a": {}}}}), A_UNEXPECTED; "if true with else only")]
    #[test_case(&json!({"if": false, "then": {"properties": {"a": {}}}}), A_UNEXPECTED; "if false with then only")]
    #[test_case(&json!({"if": true, "then": true}), A_UNEXPECTED; "if true with then true")]
    #[test_case(&json!({"if": {}, "then": {"properties": {"a": {}}}}), &[]; "if empty with then")]
    #[test_case(&json!({"if": true, "then": {"if": false, "else": {"properties": {"a": {}}}}}), &[]; "nested boolean if")]
    #[test_case(&json!({"$defs": {"d": {"properties": {"a": {}}}}, "if": true, "then": {"$ref": "#/$defs/d"}}), &[]; "if true with then ref")]
    #[test_case(&json!({"allOf": [true]}), A_UNEXPECTED; "allOf true")]
    #[test_case(&json!({"allOf": [true, {"properties": {"a": {}}}]}), &[]; "allOf true and object")]
    #[test_case(&json!({"anyOf": [true, {"properties": {"a": {}}}]}), &[]; "anyOf true and object")]
    #[test_case(&json!({"oneOf": [true, {"required": ["b"], "properties": {"a": {}}}]}), A_UNEXPECTED; "oneOf true and failing object")]
    #[test_case(&json!({"oneOf": [false, {"properties": {"a": {}}}]}), &[]; "oneOf false and object")]
    #[test_case(&json!({"dependentSchemas": {"a": true}}), A_UNEXPECTED; "dependentSchemas true")]
    #[test_case(&json!({"dependentSchemas": {"a": {"properties": {"a": {}}}, "b": true}}), &[]; "dependentSchemas object and true")]
    #[test_case(&json!({"not": false}), A_UNEXPECTED; "not false")]
    #[test_case(&json!({"$defs": {"t": true}, "$ref": "#/$defs/t"}), A_UNEXPECTED; "ref to true")]
    #[test_case(&json!({"$defs": {"t": true}, "$dynamicRef": "#/$defs/t"}), A_UNEXPECTED; "dynamic ref to true")]
    #[test_case(&json!({"properties": {"a": true}}), &[]; "properties true")]
    #[test_case(&json!({"patternProperties": {"^a": true}}), &[]; "patternProperties true")]
    #[test_case(&json!({"additionalProperties": true}), &[]; "additionalProperties true")]
    #[test_case(&json!({"if": {"required": ["a"]}, "then": {"additionalProperties": true}}), &[]; "then additionalProperties true")]
    #[test_case(&json!({"if": {"required": ["b"]}, "then": {"additionalProperties": true}}), A_UNEXPECTED; "failing if with then additionalProperties true")]
    #[test_case(&json!({"if": {"required": ["b"]}, "else": {"additionalProperties": true}}), &[]; "else additionalProperties true")]
    #[test_case(&json!({"dependentSchemas": {"a": {"additionalProperties": true}}}), &[]; "dependentSchemas additionalProperties true")]
    fn boolean_subschemas(applicator: &Value, expected: &[(&str, &str)]) {
        let expected: Vec<_> = expected
            .iter()
            .map(|(location, message)| ((*location).to_owned(), (*message).to_owned()))
            .collect();
        // `evaluate()` also lists the `false` subschema rejecting the unevaluated value
        let mut evaluation_expected = expected.clone();
        if !expected.is_empty() {
            evaluation_expected.push((
                "/unevaluatedProperties".to_owned(),
                "False schema does not allow 1".to_owned(),
            ));
        }
        for draft in [
            "https://json-schema.org/draft/2019-09/schema",
            "https://json-schema.org/draft/2020-12/schema",
        ] {
            let mut schema = json!({"$schema": draft, "unevaluatedProperties": false});
            schema
                .as_object_mut()
                .expect("object schema")
                .extend(applicator.as_object().expect("object applicator").clone());
            assert_eq!(
                errors_and_evaluation(&schema, &json!({"a": 1})),
                (
                    expected.is_empty(),
                    expected.clone(),
                    expected.is_empty(),
                    evaluation_expected.clone()
                ),
                "{draft}"
            );
        }
    }

    fn recursive_child(draft: &str, reference: &str) -> Value {
        json!({
            "$schema": draft,
            "$defs": {
                "R": {
                    "properties": {
                        "foo": {"type": "integer"},
                        "child": {reference: "#", "unevaluatedProperties": false}
                    }
                }
            },
            "$ref": "#/$defs/R"
        })
    }

    // The reference beside the keyword evaluates the properties of the node it points to
    #[test_case("https://json-schema.org/draft/2019-09/schema", "$recursiveRef", &json!({"child": {"foo": 1}}), &[]; "2019-09 declared property")]
    #[test_case("https://json-schema.org/draft/2019-09/schema", "$recursiveRef", &json!({"child": {"child": {"foo": 1}}}), &[]; "2019-09 nested declared property")]
    #[test_case("https://json-schema.org/draft/2019-09/schema", "$recursiveRef", &json!({"child": {"bar": 1}}), &[("/child", "/$ref/properties/child/unevaluatedProperties", "Unevaluated properties are not allowed ('bar' was unexpected)")]; "2019-09 undeclared property")]
    #[test_case("https://json-schema.org/draft/2019-09/schema", "$recursiveRef", &json!({"child": {"child": {"bar": 1}}}), &[("/child", "/$ref/properties/child/unevaluatedProperties", "Unevaluated properties are not allowed ('child' was unexpected)"), ("/child/child", "/$ref/properties/child/$recursiveRef/$ref/properties/child/unevaluatedProperties", "Unevaluated properties are not allowed ('bar' was unexpected)")]; "2019-09 nested undeclared property")]
    #[test_case("https://json-schema.org/draft/2019-09/schema", "$recursiveRef", &json!({"child": {"foo": "x"}}), &[("/child", "/$ref/properties/child/unevaluatedProperties", "Unevaluated properties are not allowed ('foo' was unexpected)"), ("/child/foo", "/$ref/properties/child/$recursiveRef/$ref/properties/foo/type", r#""x" is not of type "integer""#)]; "2019-09 declared property of the wrong type")]
    #[test_case("https://json-schema.org/draft/2020-12/schema", "$dynamicRef", &json!({"child": {"foo": 1}}), &[]; "2020-12 declared property")]
    #[test_case("https://json-schema.org/draft/2020-12/schema", "$dynamicRef", &json!({"child": {"bar": 1}}), &[("/child", "/$ref/properties/child/unevaluatedProperties", "Unevaluated properties are not allowed ('bar' was unexpected)")]; "2020-12 undeclared property")]
    #[test_case("https://json-schema.org/draft/2020-12/schema", "$dynamicRef", &json!({"child": {"foo": "x"}}), &[("/child", "/$ref/properties/child/unevaluatedProperties", "Unevaluated properties are not allowed ('foo' was unexpected)"), ("/child/foo", "/$ref/properties/child/$dynamicRef/$ref/properties/foo/type", r#""x" is not of type "integer""#)]; "2020-12 declared property of the wrong type")]
    fn reference_to_root_evaluates_the_root_properties(
        draft: &str,
        reference: &str,
        instance: &Value,
        expected: &[(&str, &str, &str)],
    ) {
        let expected: Vec<_> = expected
            .iter()
            .map(|(instance_path, evaluation_path, message)| {
                (
                    (*instance_path).to_owned(),
                    (*evaluation_path).to_owned(),
                    (*message).to_owned(),
                )
            })
            .collect();
        assert_eq!(
            errors(&recursive_child(draft, reference), instance),
            expected
        );
    }

    /// Names `unevaluatedProperties` reports: through `iter_errors`, and as failing `evaluate()`
    /// units.
    fn unevaluated(schema: &Value, instance: &Value) -> (Vec<String>, Vec<String>) {
        let validator = crate::validator_for(schema).expect("schema compiles");
        let reported = validator
            .iter_errors(instance)
            .find_map(|error| match error.kind() {
                ValidationErrorKind::UnevaluatedProperties { unexpected } => {
                    Some(unexpected.clone())
                }
                _ => None,
            })
            .unwrap_or_default();
        let units = validator
            .evaluate(instance)
            .iter_errors()
            .filter(|entry| {
                entry.schema_location == "/unevaluatedProperties"
                    && !entry.instance_location.as_str().is_empty()
            })
            .map(|entry| entry.instance_location.as_str().to_owned())
            .collect();
        (reported, units)
    }

    // A subschema that fails evaluates none of the names; keywords beside `unevaluatedProperties`
    // evaluate theirs whether they pass or not.
    #[test_case(&json!({"$defs": {"t": {"properties": {"a": {"type": "string"}}}}, "$ref": "#/$defs/t", "unevaluatedProperties": false}), &json!({"a": 1, "b": 2}), &["a", "b"]; "reference")]
    #[test_case(&json!({"$defs": {"t": {"properties": {"a": {"type": "string"}}}}, "$ref": "#/$defs/t", "unevaluatedProperties": false}), &json!({"a": 1}), &["a"]; "reference evaluating the only name")]
    #[test_case(&json!({"$defs": {"t": {"properties": {"a": {"type": "string"}}}}, "$ref": "#/$defs/t", "unevaluatedProperties": false}), &json!({"a": "x", "b": 2}), &["b"]; "valid reference")]
    #[test_case(&json!({"$defs": {"t": {"$dynamicAnchor": "n", "properties": {"a": {"type": "string"}}}}, "$dynamicRef": "#n", "unevaluatedProperties": false}), &json!({"a": 1, "b": 2}), &["a", "b"]; "dynamic reference")]
    #[test_case(&json!({"if": true, "then": {"properties": {"a": {"type": "string"}}}, "unevaluatedProperties": false}), &json!({"a": 1, "b": 2}), &["a", "b"]; "then")]
    #[test_case(&json!({"if": false, "else": {"properties": {"a": {"type": "string"}}}, "unevaluatedProperties": false}), &json!({"a": 1, "b": 2}), &["a", "b"]; "else")]
    #[test_case(&json!({"dependentSchemas": {"a": {"properties": {"c": {"type": "string"}}}}, "unevaluatedProperties": false}), &json!({"a": 1, "b": 3, "c": 2}), &["a", "b", "c"]; "dependent schema")]
    #[test_case(&json!({"allOf": [{"properties": {"a": {"type": "string"}}}], "unevaluatedProperties": false}), &json!({"a": 1, "b": 2}), &["a", "b"]; "allOf branch")]
    #[test_case(&json!({"properties": {"a": {"type": "string"}}, "unevaluatedProperties": false}), &json!({"a": 1, "b": 2}), &["b"]; "properties beside")]
    fn failing_subschema_evaluates_nothing(schema: &Value, instance: &Value, expected: &[&str]) {
        let (reported, units) = unevaluated(schema, instance);
        assert_eq!(reported, expected);
        let locations: Vec<String> = expected.iter().map(|name| format!("/{name}")).collect();
        assert_eq!(units, locations);
    }

    #[test]
    fn evaluated_keys_across_ref_use_target_applicator_vocabulary() {
        let meta = json!({
            "$id": "json-schema:///meta/no-applicator",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/applicator": false,
                "https://json-schema.org/draft/2020-12/vocab/validation": true,
                "https://json-schema.org/draft/2020-12/vocab/unevaluated": true
            }
        });
        let target = json!({
            "$id": "https://example.com/t",
            "$schema": "json-schema:///meta/no-applicator",
            "$defs": {"x": {"properties": {"a": {}}}}
        });
        let root = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "allOf": [{"$ref": "https://example.com/t#/$defs/x"}],
            "unevaluatedProperties": false
        });
        let registry = crate::Registry::new()
            .add("json-schema:///meta/no-applicator", &meta)
            .unwrap()
            .add("https://example.com/t", &target)
            .unwrap()
            .prepare()
            .unwrap();
        let validator = crate::options()
            .with_registry(&registry)
            .build(&root)
            .unwrap();
        assert!(!validator.is_valid(&json!({"a": 1})));
    }

    #[test]
    fn dynamic_ref_cycle_does_not_overflow() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            "$dynamicAnchor": "node",
            "type": "object",
            "$dynamicRef": "#node",
            "unevaluatedProperties": false
        });

        let validator = crate::options().build(&schema).expect("schema compiles");

        assert!(validator.is_valid(&json!({})));
    }

    // A `$ref` cycle back to the node evaluates exactly what the node evaluates
    #[test_case(&json!({"$ref": "#"}); "self reference")]
    #[test_case(&json!({"$id": "https://example.com/root.json", "$ref": "https://example.com/root.json"}); "self through id")]
    #[test_case(&json!({"allOf": [{"$ref": "#"}]}); "self through allOf")]
    #[test_case(&json!({"if": {"$ref": "#"}}); "self through if")]
    #[test_case(&json!({"dependentSchemas": {"a": {"$ref": "#"}}}); "self through dependentSchemas")]
    #[test_case(&json!({"$defs": {"a": {"$ref": "#/$defs/b"}, "b": {"$ref": "#/$defs/a"}}, "$ref": "#/$defs/a"}); "mutually recursive definitions")]
    #[test_case(&json!({"$defs": {"a": {"$ref": "#/$defs/a"}}, "$ref": "#/$defs/a"}); "self recursive definition")]
    fn ref_cycle_evaluates_what_the_node_evaluates(applicator: &Value) {
        let mut schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {"a": true},
            "unevaluatedProperties": false
        });
        schema
            .as_object_mut()
            .expect("object schema")
            .extend(applicator.as_object().expect("object applicator").clone());

        let validator = crate::validator_for(&schema).expect("schema compiles");

        assert!(validator.is_valid(&json!({"a": 1})));
        assert!(!validator.is_valid(&json!({"b": 1})));
    }

    // The keyword inside a recursive definition sees the definition's own properties
    #[test]
    fn ref_cycle_inside_definition_evaluates_the_definition() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "node": {
                    "properties": {"child": {"$ref": "#/$defs/node"}},
                    "allOf": [{"$ref": "#/$defs/node"}],
                    "unevaluatedProperties": false
                }
            },
            "$ref": "#/$defs/node"
        });

        let validator = crate::validator_for(&schema).expect("schema compiles");

        assert!(validator.is_valid(&json!({"child": {"child": {}}})));
        assert!(!validator.is_valid(&json!({"child": {"other": 1}})));
    }

    // Checking what `extended` evaluates leads back to `extended` on the same instance
    #[test_case(&json!({"allOf": [{"$ref": "#/$defs/base"}]}); "all_of")]
    #[test_case(&json!({"anyOf": [{"$ref": "#/$defs/base"}]}); "any_of")]
    #[test_case(&json!({"oneOf": [{"$ref": "#/$defs/base"}]}); "one_of")]
    #[test_case(&json!({"if": {"$ref": "#/$defs/base"}}); "if_")]
    fn mutual_references_evaluate_what_both_schemas_evaluate(applicator: &Value) {
        let mut extended = applicator.clone();
        extended["unevaluatedProperties"] = json!(false);
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/$defs/base",
            "$defs": {
                "base": {"properties": {"a": true}, "allOf": [{"$ref": "#/$defs/extended"}]},
                "extended": extended
            }
        });

        let validator = crate::validator_for(&schema).expect("schema compiles");

        let valid = json!({"a": 1});
        assert!(validator.is_valid(&valid));
        assert!(validator.validate(&valid).is_ok());
        assert!(validator.evaluate(&valid).flag().valid);
        let invalid = json!({"a": 1, "b": 1});
        assert!(!validator.is_valid(&invalid));
        assert!(validator.validate(&invalid).is_err());
        assert!(!validator.evaluate(&invalid).flag().valid);
    }

    // `closed` rejects the instance, so no result that assumed otherwise is kept for `open`
    #[test]
    fn rejected_mutual_reference_stays_rejected_in_a_later_branch() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/$defs/open",
            "$defs": {
                "open": {"anyOf": [{"$ref": "#/$defs/closed"}, {"$ref": "#/$defs/closed"}]},
                "members": {
                    "properties": {"b": {"$ref": "#/$defs/open"}},
                    "anyOf": [{"$ref": "#/$defs/members"}],
                    "allOf": [{"$ref": "#/$defs/open"}]
                },
                "closed": {"$ref": "#/$defs/members", "unevaluatedProperties": false}
            }
        });

        let validator = crate::validator_for(&schema).expect("schema compiles");

        assert!(validator.is_valid(&json!({"b": {}})));
        assert!(!validator.is_valid(&json!({"a": 1, "b": {}})));
    }

    // Checking `if` leads back to the schema on the same instance
    #[test_case(&json!({}); "if_")]
    #[test_case(&json!({"then": true}); "then")]
    #[test_case(&json!({"else": true}); "else_")]
    fn negated_self_reference_in_if(branches: &Value) {
        let mut schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "if": {
                "additionalProperties": true,
                "not": {"$ref": "#", "unevaluatedProperties": false}
            }
        });
        schema
            .as_object_mut()
            .expect("object schema")
            .extend(branches.as_object().expect("object branches").clone());

        tests_util::is_valid(&schema, &json!({}));
        tests_util::is_valid(&schema, &json!({"a": 1}));
    }

    #[test]
    fn properties_do_not_evaluate_without_applicator_vocabulary() {
        let meta = json!({
            "$id": "json-schema:///meta/no-applicator",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": true,
                "https://json-schema.org/draft/2020-12/vocab/unevaluated": true,
                "https://json-schema.org/draft/2020-12/vocab/format-annotation": true
            }
        });
        let registry = crate::Registry::new()
            .add("json-schema:///meta/no-applicator", &meta)
            .expect("resource accepted")
            .prepare()
            .expect("registry build failed");
        let schema = json!({
            "$schema": "json-schema:///meta/no-applicator",
            "properties": {"a": {"type": "integer"}},
            "unevaluatedProperties": false
        });
        let validator = crate::options()
            .with_registry(&registry)
            .build(&schema)
            .expect("schema compiles");
        assert!(validator.is_valid(&json!({})));
        assert!(!validator.is_valid(&json!({"a": 1})));
        assert!(!validator.is_valid(&json!({"b": 2})));
    }

    #[test]
    fn dynamic_ref_cycle_via_all_of_does_not_overflow() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            "$dynamicAnchor": "node",
            "type": "object",
            "allOf": [{ "$dynamicRef": "#node" }],
            "unevaluatedProperties": false
        });

        let validator = crate::options().build(&schema).expect("schema compiles");

        assert!(validator.is_valid(&json!({})));
    }

    #[test]
    fn recursive_ref_preserves_unevaluated_properties() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$id": "https://example.com/root",
            "$recursiveAnchor": true,
            "type": "object",
            "properties": {
                "child": {
                    "type": "object",
                    "properties": {
                        "child": { "$recursiveRef": "#" }
                    },
                    "unevaluatedProperties": false
                }
            },
            "unevaluatedProperties": false
        });

        let validator = crate::options().build(&schema).expect("schema compiles");

        let valid = json!({"child": {"child": {}}});
        assert!(
            validator.is_valid(&valid),
            "expected recursive schema without extras to be valid"
        );

        let invalid = json!({"child": {"child": {"unexpected": 1}}});
        assert!(
            !validator.is_valid(&invalid),
            "unexpected properties should be rejected"
        );

        let errors: Vec<_> = validator.iter_errors(&invalid).collect();
        assert!(
            errors.iter().any(|err| matches!(
                err.kind(),
                ValidationErrorKind::UnevaluatedProperties { .. }
            )),
            "expected unevaluatedProperties error, got {errors:?}"
        );
    }

    #[test_case(&json!({"allOf": [{"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}]}); "allOf")]
    #[test_case(&json!({"anyOf": [{"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}]}); "anyOf")]
    #[test_case(&json!({"oneOf": [{"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}]}); "oneOf")]
    #[test_case(&json!({"if": {"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}}); "if branch")]
    #[test_case(&json!({"if": {}, "then": {"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}}); "then branch")]
    #[test_case(&json!({"if": {"not": {}}, "else": {"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}}); "else branch")]
    #[test_case(&json!({"dependentSchemas": {"a": {"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}}}); "dependentSchemas")]
    fn subresource_id_resolves_relative_reference_against_its_own_base(applicator: &Value) {
        let mut schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root.json",
            "$defs": {
                "reachable_through_the_branch_id": {
                    "$id": "https://example.com/nested/target.json",
                    "properties": {"a": {"type": "string"}}
                },
                "reachable_through_the_root_id": {
                    "$id": "https://example.com/target.json",
                    "properties": {"b": {"type": "integer"}}
                }
            },
            "unevaluatedProperties": false
        });
        schema
            .as_object_mut()
            .expect("object schema")
            .extend(applicator.as_object().expect("object applicator").clone());

        let validator = crate::validator_for(&schema).expect("schema compiles");

        assert!(validator.is_valid(&json!({"a": "x"})));
        assert!(!validator.is_valid(&json!({"b": 1})));
    }

    #[test_case(&json!({"allOf": [{"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}]}); "allOf")]
    #[test_case(&json!({"anyOf": [{"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}]}); "anyOf")]
    #[test_case(&json!({"oneOf": [{"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}]}); "oneOf")]
    #[test_case(&json!({"if": {"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}}); "if branch")]
    #[test_case(&json!({"if": {}, "then": {"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}}); "then branch")]
    #[test_case(&json!({"if": {"not": {}}, "else": {"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}}); "else branch")]
    #[test_case(&json!({"dependentSchemas": {"a": {"$id": "https://example.com/nested/branch.json", "$ref": "target.json"}}}); "dependentSchemas")]
    fn subresource_id_keeps_the_schema_compilable(applicator: &Value) {
        let mut schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root.json",
            "$defs": {
                "target": {
                    "$id": "https://example.com/nested/target.json",
                    "properties": {"a": {"type": "string"}}
                }
            },
            "unevaluatedProperties": false
        });
        schema
            .as_object_mut()
            .expect("object schema")
            .extend(applicator.as_object().expect("object applicator").clone());

        crate::validator_for(&schema).expect("schema compiles");
    }

    fn messages(validator: &crate::Validator, instance: &Value) -> Vec<String> {
        validator
            .iter_errors(instance)
            .map(|error| error.to_string())
            .collect()
    }

    fn beside_unevaluated(wrapping: &str, pattern_properties: &Value) -> Value {
        let inner = json!({"patternProperties": pattern_properties});
        match wrapping {
            "direct" => {
                json!({"patternProperties": pattern_properties, "unevaluatedProperties": false})
            }
            "allOf" => json!({"allOf": [inner], "unevaluatedProperties": false}),
            "$ref" => {
                json!({"$defs": {"t": inner}, "$ref": "#/$defs/t", "unevaluatedProperties": false})
            }
            "then" => json!({"if": {}, "then": inner, "unevaluatedProperties": false}),
            _ => unreachable!("unknown wrapping"),
        }
    }

    // Exceeds the engines' default size limit
    const LARGE_PATTERN: &str = r"^x?\p{L}{300}$";

    #[test_case(true, "direct")]
    #[test_case(true, "allOf")]
    #[test_case(true, "$ref")]
    #[test_case(true, "then")]
    #[test_case(false, "direct")]
    #[test_case(false, "allOf")]
    #[test_case(false, "$ref")]
    #[test_case(false, "then")]
    fn pattern_properties_use_the_configured_size_limit(fancy: bool, wrapping: &str) {
        let schema = beside_unevaluated(wrapping, &json!({LARGE_PATTERN: {"type": "integer"}}));
        let options = if fancy {
            crate::options()
                .with_pattern_options(crate::PatternOptions::fancy_regex().size_limit(1 << 30))
        } else {
            crate::options()
                .with_pattern_options(crate::PatternOptions::regex().size_limit(1 << 30))
        };
        let validator = options.build(&schema).expect("schema compiles");

        let matched = json!({"a".repeat(300): 1});
        let unmatched = json!({"b": 1});
        assert_eq!(
            (
                validator.is_valid(&matched),
                messages(&validator, &matched),
                validator.is_valid(&unmatched),
                messages(&validator, &unmatched),
            ),
            (
                true,
                Vec::<String>::new(),
                false,
                vec!["Unevaluated properties are not allowed ('b' was unexpected)".to_owned()],
            )
        );
    }

    // Whether the key matches decides the error, except in a subschema that fails, which
    // evaluates nothing either way
    #[test_case(
        "direct",
        "Error executing regex: Max limit for backtracking count exceeded"
    )]
    #[test_case(
        "allOf",
        "Unevaluated properties are not allowed ('abc' was unexpected)"
    )]
    #[test_case(
        "$ref",
        "Unevaluated properties are not allowed ('abc' was unexpected)"
    )]
    #[test_case(
        "then",
        "Unevaluated properties are not allowed ('abc' was unexpected)"
    )]
    fn pattern_properties_use_the_configured_backtrack_limit(wrapping: &str, expected: &str) {
        let schema = beside_unevaluated(wrapping, &json!({"(?<=ab)c": {"type": "integer"}}));
        let validator = crate::options()
            .with_pattern_options(crate::PatternOptions::fancy_regex().backtrack_limit(1))
            .build(&schema)
            .expect("schema compiles");

        let instance = json!({"abc": "x"});
        assert_eq!(
            (
                validator.is_valid(&instance),
                messages(&validator, &instance)
            ),
            (false, vec![expected.to_owned()])
        );
    }

    #[test]
    fn malformed() {
        crate::tests_util::assert_compile_error(
            &json!({"unevaluatedProperties": 5}),
            "5 is not of types \"boolean\", \"object\"",
            "/unevaluatedProperties",
        );
    }

    // A cycle back to the root through a nested resource validates as it does without that resource
    #[test_case("$ref", &json!({}), true; "ref empty")]
    #[test_case("$ref", &json!({"x": 1}), true; "ref integer property")]
    #[test_case("$ref", &json!({"x": "a"}), false; "ref string property")]
    #[test_case("$dynamicRef", &json!({}), true; "dynamic ref empty")]
    #[test_case("$dynamicRef", &json!({"x": 1}), true; "dynamic ref integer property")]
    #[test_case("$dynamicRef", &json!({"x": "a"}), false; "dynamic ref string property")]
    fn ref_cycle_across_resources(reference: &str, instance: &Value, expected: bool) {
        let schema = |branch_id: Option<&str>| {
            let mut branch = json!({reference: "https://a.com", "unevaluatedProperties": false});
            if let Some(id) = branch_id {
                branch["$id"] = json!(id);
            }
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "https://a.com",
                "anyOf": [branch],
                "unevaluatedProperties": {"type": "integer"}
            })
        };
        let without_resource = crate::validator_for(&schema(None)).expect("schema compiles");

        let validator =
            crate::validator_for(&schema(Some("https://b.com"))).expect("schema compiles");

        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
        assert_eq!(without_resource.is_valid(instance), expected);
    }

    // The root refers into a pattern of `Tree`, which refers back to the root
    #[test]
    fn reference_to_a_pattern_of_a_recursive_schema() {
        let schema = json!({
            "$defs": {"Tree": {"patternProperties": {"a": {
                "$dynamicRef": "#",
                "$ref": "#/$defs/Tree",
                "unevaluatedProperties": {"type": "integer"}
            }}}},
            "$ref": "#/$defs/Tree/patternProperties/a"
        });
        tests_util::is_valid(&schema, &json!({"a": {"b": 1}, "b": 1}));
        tests_util::assert_schema_location(
            &schema,
            &json!({"b": "x"}),
            "/$defs/Tree/patternProperties/a/unevaluatedProperties",
        );
    }

    fn sharing_targets(applicator: &str, reference: &str) -> Value {
        let levels = 32;
        let mut definitions = Map::new();
        for level in 0..levels {
            let next = format!("#/$defs/d{}", level + 1);
            definitions.insert(
                format!("d{level}"),
                json!({applicator: [{reference: next}, {reference: next}], "properties": {"p": {}}}),
            );
        }
        definitions.insert(format!("d{levels}"), json!({"required": ["p"]}));
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": definitions,
            reference: "#/$defs/d0",
            "unevaluatedProperties": false
        })
    }

    // Each definition applies the next one twice, so a schema handled once per path never finishes
    #[test_case("$ref")]
    #[test_case("$dynamicRef")]
    fn shared_reference_targets(reference: &str) {
        assert!(crate::validator_for(&sharing_targets("allOf", reference)).is_ok());
    }

    // `anyOf` stops at the first valid branch, so validation stays within one path per level
    #[test_case(&json!({"p": 1}), true; "evaluated")]
    #[test_case(&json!({"p": 1, "q": 2}), false; "unevaluated")]
    fn shared_reference_targets_in_any_of(instance: &Value, expected: bool) {
        let validator =
            crate::validator_for(&sharing_targets("anyOf", "$ref")).expect("schema compiles");
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
    }

    fn chain(definition: fn(&str) -> Value) -> Value {
        chain_to(definition, json!({"required": ["p"]}))
    }

    fn chain_to(definition: fn(&str) -> Value, last: Value) -> Value {
        chain_of(32, definition, last)
    }

    fn chain_of(levels: usize, definition: fn(&str) -> Value, last: Value) -> Value {
        let mut definitions = Map::new();
        for level in 0..levels {
            definitions.insert(
                format!("d{level}"),
                definition(&format!("#/$defs/d{}", level + 1)),
            );
        }
        definitions.insert(format!("d{levels}"), last);
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": definitions,
            "$ref": "#/$defs/d0",
            "unevaluatedProperties": false
        })
    }

    // Both `allOf` branches bring the conditional parts of the next definition, so keeping each
    // copy doubles them at every level
    #[test]
    fn shared_reference_targets_with_conditional_parts() {
        let validator = crate::validator_for(&chain(|next| {
            json!({
                "allOf": [{"$ref": next}, {"$ref": next}],
                "if": {"required": ["x"]},
                "then": {"properties": {"y": {}}},
                "properties": {"p": {}}
            })
        }))
        .expect("schema compiles");
        assert!(!validator.is_valid(&json!({"p": 1, "q": 2})));
    }

    // `then` and `else` bring the parts of the next definition under other conditions each, so
    // they double at every level while validation follows one path
    #[test_case(&json!({"p": 1, "x": 1, "t": 2}), true; "evaluated")]
    #[test_case(&json!({"p": 1, "t": 2}), false; "unevaluated")]
    fn shared_reference_targets_in_then_and_else(instance: &Value, expected: bool) {
        let validator = crate::validator_for(&chain(|next| {
            json!({
                "if": {"required": ["x"]},
                "then": {"$ref": next, "properties": {"t": {}}},
                "else": {"$ref": next},
                "properties": {"p": {}, "x": {}}
            })
        }))
        .expect("schema compiles");
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
    }

    // Every `anyOf` branch validates, so each path to a definition reaches it, and validation walks
    // the conditional in the last one
    #[test_case(&json!({"p": 1}), true; "evaluated")]
    #[test_case(&json!({"p": 1, "q": 2}), false; "unevaluated")]
    fn shared_reference_targets_in_any_of_with_conditional(instance: &Value, expected: bool) {
        let validator = crate::validator_for(&chain_to(
            |next| json!({"anyOf": [{"$ref": next}, {"$ref": next}], "properties": {"p": {}}}),
            json!({"required": ["p"], "if": {"required": ["x"]}, "then": {"properties": {"r": {}}}}),
        ))
        .expect("schema compiles");
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
    }

    // Every `anyOf` branch validates, so each path to a definition reaches it, and the last one
    // returns to the first for `c`
    #[test_case(&json!({"p": 1}), true; "evaluated")]
    #[test_case(&json!({"p": 1, "q": 2}), false; "unevaluated")]
    #[test_case(&json!({"p": 1, "c": {"p": 1, "q": 2}}), false; "unevaluated below")]
    fn shared_reference_targets_in_any_of_with_cycle(instance: &Value, expected: bool) {
        let validator = crate::validator_for(&chain_to(
            |next| json!({"anyOf": [{"$ref": next}, {"$ref": next}], "properties": {"p": {}}}),
            json!({
                "required": ["p"],
                "properties": {"c": {"$ref": "#/$defs/d0", "unevaluatedProperties": false}}
            }),
        ))
        .expect("schema compiles");
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
    }

    // Far more definitions than nested calls fit on the stack
    #[test]
    fn long_reference_chain() {
        let schema = chain_of(
            5000,
            |next| json!({"$ref": next}),
            json!({"properties": {"p": {}}}),
        );
        assert!(crate::validator_for(&schema).is_ok());
    }

    // Longer than the build compiles on the call stack, so later definitions compile after
    // their referrers
    #[test_case(&json!({"p": 1}), true; "evaluated")]
    #[test_case(&json!({"p": 1, "q": 2}), false; "unevaluated")]
    fn deferred_reference_chain(instance: &Value, expected: bool) {
        let validator = crate::validator_for(&chain_of(
            64,
            |next| json!({"$ref": next}),
            json!({"properties": {"p": {}}}),
        ))
        .expect("schema compiles");
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
    }

    #[test]
    fn broken_pointer_in_deferred_reference_chain() {
        let schema = chain_to(|next| json!({"$ref": next}), json!({"$ref": "#/absent"}));
        let error = crate::validator_for(&schema).expect_err("the pointer must resolve");
        assert!(matches!(
            error.kind(),
            ValidationErrorKind::Referencing(referencing::Error::PointerToNowhere { .. })
        ));
    }

    // The target's draft does not read the keyword that would evaluate `x`
    #[test_case("http://json-schema.org/draft-07/schema#", &json!({"$ref": "#/$defs/any", "properties": {"x": true}}); "properties beside ref in draft 7")]
    #[test_case("http://json-schema.org/draft-07/schema#", &json!({"$ref": "#/$defs/any", "allOf": [{"properties": {"x": true}}]}); "allOf beside ref in draft 7")]
    #[test_case("http://json-schema.org/draft-06/schema#", &json!({"if": {"properties": {"x": true}}}); "if in draft 6")]
    #[test_case("http://json-schema.org/draft-07/schema#", &json!({"dependentSchemas": {"x": {"properties": {"x": true}}}}); "dependentSchemas in draft 7")]
    #[test_case("http://json-schema.org/draft-07/schema#", &json!({"unevaluatedProperties": true}); "unevaluatedProperties in draft 7")]
    #[test_case("https://json-schema.org/draft/2019-09/schema", &json!({"$dynamicRef": "#/$defs/x"}); "dynamicRef in draft 2019-09")]
    fn keywords_the_draft_does_not_read_evaluate_nothing(dialect: &str, target: &Value) {
        let mut target = target.clone();
        target["$schema"] = json!(dialect);
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "#/$defs/target",
            "$defs": {"target": target, "any": {}, "x": {"properties": {"x": true}}},
            "unevaluatedProperties": false
        });
        tests_util::is_valid(&schema, &json!({}));
        tests_util::is_not_valid(&schema, &json!({"x": 1}));
    }

    #[test]
    fn recursive_ref_evaluates_nothing_in_draft_2020_12() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {"a": true, "b": {"$recursiveRef": "#", "unevaluatedProperties": false}}
        });
        tests_util::is_valid(&schema, &json!({"b": {}}));
        tests_util::is_not_valid(&schema, &json!({"b": {"a": 1}}));
    }

    // Annotated with the names the keyword applies to; the subschema `true` evaluates as `{}`.
    #[test_case(
        &json!({"unevaluatedProperties": {"type": "integer"}}),
        &json!({"a": 1}),
        &[
            " @ ok",
            "  /unevaluatedProperties @ ok ann=[\"a\"]",
            "    /unevaluatedProperties @/a ok",
            "      /unevaluatedProperties/type @/a ok",
        ] ; "schema"
    )]
    #[test_case(
        &json!({"unevaluatedProperties": {"type": "integer"}}),
        &json!({"a": 1, "b": "x"}),
        &[
            " @ FAIL",
            "  /unevaluatedProperties @ FAIL dropped=[\"a\",\"b\"] err=unevaluatedProperties",
            "    /unevaluatedProperties @/a ok",
            "      /unevaluatedProperties/type @/a ok",
            "    /unevaluatedProperties @/b FAIL",
            "      /unevaluatedProperties/type @/b FAIL err=type",
        ] ; "rejected name"
    )]
    #[test_case(
        &json!({"properties": {"a": {}}, "unevaluatedProperties": true}),
        &json!({"a": 1, "b": 2, "c": 3}),
        &[
            " @ ok",
            "  /properties @ ok ann=[\"a\"]",
            "    /properties/a @/a ok",
            "  /unevaluatedProperties @ ok ann=[\"b\",\"c\"]",
            "    /unevaluatedProperties @/b ok",
            "    /unevaluatedProperties @/c ok",
        ] ; "true beside properties"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "patternProperties": {"^a": {}}, "unevaluatedProperties": true}),
        &json!({"a": 1, "b": 2}),
        &[
            " @ ok",
            "  /patternProperties @ ok ann=[\"a\"]",
            "    /patternProperties/^a @/a ok",
            "  /unevaluatedProperties @ ok ann=[\"b\"]",
            "    /unevaluatedProperties @/b ok",
        ] ; "true in 2019-09"
    )]
    #[test_case(
        &json!({"additionalProperties": {}, "unevaluatedProperties": true}),
        &json!({"a": 1}),
        &[
            " @ ok",
            "  /additionalProperties @ ok ann=[\"a\"]",
            "    /additionalProperties @/a ok",
            "  /unevaluatedProperties @ ok ann=[]",
        ] ; "no name left"
    )]
    #[test_case(
        &json!({"properties": {"a": {}}, "unevaluatedProperties": false}),
        &json!({"a": 1}),
        &[
            " @ ok",
            "  /properties @ ok ann=[\"a\"]",
            "    /properties/a @/a ok",
            "  /unevaluatedProperties @ ok",
        ] ; "false"
    )]
    #[test_case(
        &json!({"unevaluatedProperties": false}),
        &json!({"a": 1}),
        &[
            " @ FAIL",
            "  /unevaluatedProperties @ FAIL err=unevaluatedProperties",
            "    /unevaluatedProperties @/a FAIL err=falseSchema",
        ] ; "false with a name left"
    )]
    #[test_case(
        &json!({"allOf": [{"unevaluatedProperties": true}], "unevaluatedProperties": {}}),
        &json!({"a": 1}),
        &[
            " @ ok",
            "  /allOf @ ok",
            "    /allOf/0 @ ok",
            "      /allOf/0/unevaluatedProperties @ ok ann=[\"a\"]",
            "        /allOf/0/unevaluatedProperties @/a ok",
            "  /unevaluatedProperties @ ok ann=[]",
        ] ; "evaluated by an inner keyword"
    )]
    #[test_case(
        &json!({"anyOf": [{"unevaluatedProperties": true, "required": ["b"]}, {}], "unevaluatedProperties": true}),
        &json!({"a": 1}),
        &[
            " @ ok",
            "  /anyOf @ ok",
            "    /anyOf/1 @ ok",
            "  /unevaluatedProperties @ ok ann=[\"a\"]",
            "    /unevaluatedProperties @/a ok",
        ] ; "inner keyword in a failing branch"
    )]
    #[test_case(
        &json!({"$ref": "#/$defs/a", "type": "object", "unevaluatedProperties": true, "unevaluatedItems": {}, "$defs": {"a": {"properties": {"a": {}}}}}),
        &json!({"a": 1, "b": 2}),
        &[
            " @ ok",
            "  /type @ ok",
            "  /unevaluatedProperties @ ok ann=[\"b\"]",
            "    /unevaluatedProperties @/b ok",
            "  /unevaluatedItems @ ok",
            "  /$ref @ ok",
            "    /$ref/properties @ ok ann=[\"a\"]",
            "      /$ref/properties/a @/a ok",
        ] ; "true among other keywords"
    )]
    #[test_case(
        &json!({"type": "array", "minItems": 1, "items": {"type": "integer"}, "unevaluatedProperties": true}),
        &json!([1]),
        &[
            " @ ok",
            "  /type @ ok",
            "  /minItems @ ok",
            "  /items @ ok ann=true",
            "    /items @/0 ok",
            "      /items/type @/0 ok",
            "  /unevaluatedProperties @ ok",
        ] ; "true and an array"
    )]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-07/schema#", "unevaluatedProperties": true}),
        &json!({"a": 1}),
        &[" @ ok ann={\"unevaluatedProperties\":true}"] ; "unknown in Draft 7"
    )]
    #[test_case(
        &json!({"$ref": "#/$defs/a", "$defs": {"a": {"unevaluatedProperties": true}}}),
        &json!({"x": 1}),
        &[
            " @ ok",
            "  /$ref @ ok",
            "    /$ref/unevaluatedProperties @ ok ann=[\"x\"]",
            "      /$ref/unevaluatedProperties @/x ok",
        ] ; "true behind a reference"
    )]
    #[test_case(
        &json!({"$dynamicRef": "#a", "$defs": {"a": {"$dynamicAnchor": "a", "unevaluatedProperties": true}}}),
        &json!({"x": 1}),
        &[
            " @ ok",
            "  /$dynamicRef @ ok",
            "    /$dynamicRef/unevaluatedProperties @ ok ann=[\"x\"]",
            "      /$dynamicRef/unevaluatedProperties @/x ok",
        ] ; "true behind a dynamic reference"
    )]
    fn evaluate_units(schema: &Value, instance: &Value, expected: &[&str]) {
        assert_eq!(tests_util::evaluation_outline(schema, instance), expected);
    }

    fn nested_in_every_applicator(level: usize, inner: &Value) -> Value {
        match level % 5 {
            0 => json!({"allOf": [inner], "unevaluatedProperties": false}),
            1 => json!({"anyOf": [inner], "unevaluatedProperties": false}),
            2 => json!({"oneOf": [inner], "unevaluatedProperties": false}),
            3 => json!({"if": inner, "else": false, "unevaluatedProperties": false}),
            _ => json!({"dependentSchemas": {"a": inner}, "unevaluatedProperties": false}),
        }
    }

    fn nested_in_all_of(_: usize, inner: &Value) -> Value {
        json!({"allOf": [{"allOf": [inner]}], "unevaluatedProperties": false})
    }

    fn nested_in_lone_condition(_: usize, inner: &Value) -> Value {
        json!({"if": inner, "unevaluatedProperties": false})
    }

    fn nested_in_negated_condition(_: usize, inner: &Value) -> Value {
        json!({"if": {"not": inner}, "then": false, "else": {"properties": {"a": {}}}, "unevaluatedProperties": false})
    }

    // Every keyword validates the subschema below it and also checks what that one evaluates, so
    // validating it each time never finishes
    #[test_matrix(
        [nested_in_every_applicator, nested_in_all_of, nested_in_lone_condition, nested_in_negated_condition],
        [(json!({"a": 1}), true), (json!({"a": "x"}), false), (json!({"a": 1, "b": 1}), false)]
    )]
    fn nested(level: fn(usize, &Value) -> Value, (instance, expected): (Value, bool)) {
        let schema = (0..45).fold(
            json!({"properties": {"a": {"type": "integer"}}}),
            |inner, depth| level(depth, &inner),
        );
        let validator = crate::validator_for(&schema).expect("schema compiles");
        assert_eq!(validator.is_valid(&instance), expected);
        assert_eq!(validator.validate(&instance).is_ok(), expected);
        assert_eq!(validator.iter_errors(&instance).next().is_none(), expected);
        assert_eq!(validator.evaluate(&instance).flag().valid, expected);
    }

    fn nested_in_properties_of_a_branch(inner: &Value) -> Value {
        json!({"anyOf": [{"properties": {"a": inner}}], "unevaluatedProperties": false})
    }

    fn nested_in_properties_of_a_condition(inner: &Value) -> Value {
        json!({"if": {"patternProperties": {"^a": inner}}, "else": false, "unevaluatedProperties": false})
    }

    // The same, where each level validates a property of the level above
    #[test_matrix(
        [nested_in_properties_of_a_branch, nested_in_properties_of_a_condition],
        [(json!(1), true), (json!("x"), false)]
    )]
    fn nested_in_properties(level: fn(&Value) -> Value, (instance, expected): (Value, bool)) {
        let schema = (0..45).fold(json!({"type": "integer"}), |inner, _| level(&inner));
        let instance = (0..45).fold(instance, |inner, _| json!({"a": inner}));
        let validator = crate::validator_for(&schema).expect("schema compiles");
        assert_eq!(validator.is_valid(&instance), expected);
        assert_eq!(validator.validate(&instance).is_ok(), expected);
        assert_eq!(validator.iter_errors(&instance).next().is_none(), expected);
        assert_eq!(validator.evaluate(&instance).flag().valid, expected);
    }

    // The `$ref` comes back to the schema around the keyword, which evaluates nothing of its own
    #[test]
    fn nested_beside_a_reference_to_the_root() {
        let schema =
            json!({"dependentSchemas": {"a": {"$ref": "#", "unevaluatedProperties": false}}});
        tests_util::is_not_valid(&schema, &json!({"a": 1}));
    }

    // `b` comes back to the root on the same object, so what it accepts depends on where validation
    // entered the cycle
    #[test]
    fn nested_in_a_cycle() {
        let schema = json!({
            "$defs": {
                "a": {
                    "dependentSchemas": {
                        "p": {"oneOf": [{"$ref": "#/$defs/b"}], "unevaluatedProperties": false}
                    },
                    "unevaluatedProperties": false
                },
                "b": {
                    "if": {"$ref": "#/$defs/c"},
                    "then": {"additionalProperties": {}},
                    "unevaluatedProperties": false
                },
                "c": {"$ref": "#"}
            },
            "$ref": "#/$defs/a"
        });
        tests_util::is_not_valid(&schema, &json!({"p": 0}));
    }
}
