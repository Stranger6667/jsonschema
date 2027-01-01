//! What the in-place applicators beside an `unevaluated*` keyword evaluate.
use std::{collections::BTreeSet, rc::Rc};

use ahash::AHashMap;
use referencing::Draft;
use serde_json::{Map, Value};

use super::{address, has_conditional, has_unresolved_applicator, Scope};
use crate::canonical::{keywords, CanonicalizationError};

/// What the keywords of one schema evaluate, without its in-place applicators.
pub(super) enum Reach {
    /// The instance decides it.
    Undecided,
    /// The applicators cannot change it.
    Complete,
    /// The applicators add to it.
    Open,
}

/// The properties or the items evaluated in one place.
pub(super) trait Evaluated<'v>: Clone + Default + PartialEq {
    /// What is collected where no conditional may be read past, and where it may.
    const COLLECTED: [Collects; 2];

    fn read(&mut self, map: &'v Map<String, Value>, draft: Draft) -> Reach;
    fn merge(&mut self, other: Self);
    fn is_everything(&self) -> bool;
    fn everything() -> Self;
}

/// The keys an in-place applicator evaluates beside an `unevaluatedProperties`.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct EvaluatedProperties<'v> {
    /// Every key is evaluated, leaving the `unevaluatedProperties` inert. None is named then.
    pub(super) everything: bool,
    pub(super) keys: BTreeSet<&'v str>,
    pub(super) patterns: BTreeSet<&'v str>,
}

impl<'v> EvaluatedProperties<'v> {
    /// Add the `properties` and `patternProperties` of `map`.
    pub(super) fn add_named(&mut self, map: &'v Map<String, Value>) {
        if self.everything {
            return;
        }
        for (keyword, names) in [
            ("properties", &mut self.keys),
            ("patternProperties", &mut self.patterns),
        ] {
            if let Some(Value::Object(entries)) = map.get(keyword) {
                names.extend(entries.keys().map(String::as_str));
            }
        }
    }
}

impl<'v> Evaluated<'v> for EvaluatedProperties<'v> {
    const COLLECTED: [Collects; 2] = [Collects::Properties, Collects::PropertiesPastConditionals];

    fn read(&mut self, map: &'v Map<String, Value>, _: Draft) -> Reach {
        // `additionalProperties` is never rewritten, so its presence is a stable "everything".
        if map.contains_key("additionalProperties") {
            *self = Self::everything();
            return Reach::Complete;
        }
        // Not yet rewritten itself, so a loop through it has to be found first.
        if map.contains_key("unevaluatedProperties") {
            *self = Self::everything();
        }
        self.add_named(map);
        Reach::Open
    }

    fn merge(&mut self, other: Self) {
        if other.everything {
            *self = Self::everything();
        }
        if !self.everything {
            self.keys.extend(other.keys);
            self.patterns.extend(other.patterns);
        }
    }

    fn is_everything(&self) -> bool {
        self.everything
    }

    fn everything() -> Self {
        Self {
            everything: true,
            ..Self::default()
        }
    }
}

/// The indexes an in-place applicator evaluates beside an `unevaluatedItems`.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct EvaluatedItems {
    /// Every index is evaluated, leaving the `unevaluatedItems` inert. The prefix is empty then.
    pub(super) everything: bool,
    /// The longest tuple prefix evaluated.
    pub(super) prefix: usize,
}

impl EvaluatedItems {
    fn add_prefix(&mut self, length: usize) {
        if !self.everything {
            self.prefix = self.prefix.max(length);
        }
    }
}

impl Evaluated<'_> for EvaluatedItems {
    const COLLECTED: [Collects; 2] = [Collects::Items, Collects::ItemsPastConditionals];

    fn read(&mut self, map: &Map<String, Value>, draft: Draft) -> Reach {
        // `contains` marks the indexes it matches, which no prefix length expresses.
        if keywords::contains_evaluates_items(draft) && map.contains_key("contains") {
            return Reach::Undecided;
        }
        if map.contains_key("unevaluatedItems") {
            *self = Self::everything();
        }
        let tuple_is_prefix_items = keywords::tuple_is_prefix_items(draft);
        match map.get("items") {
            // Schema-form `items` reaches every index past the tuple.
            Some(Value::Object(_) | Value::Bool(_)) => {
                *self = Self::everything();
                return Reach::Complete;
            }
            Some(Value::Array(items)) if !tuple_is_prefix_items => {
                self.add_prefix(items.len());
                if map.contains_key("additionalItems") {
                    *self = Self::everything();
                    return Reach::Complete;
                }
            }
            // An array `items` is not a tuple in 2020-12, where the parse loop keeps it raw.
            Some(Value::Array(_) | Value::Null | Value::Number(_) | Value::String(_)) | None => {}
        }
        if tuple_is_prefix_items {
            if let Some(Value::Array(prefix)) = map.get("prefixItems") {
                self.add_prefix(prefix.len());
            }
        }
        Reach::Open
    }

    fn merge(&mut self, other: Self) {
        if other.everything {
            *self = Self::everything();
        }
        self.add_prefix(other.prefix);
    }

    fn is_everything(&self) -> bool {
        self.everything
    }

    fn everything() -> Self {
        Self {
            everything: true,
            prefix: 0,
        }
    }
}

/// What a walk over definitions collects.
#[derive(Clone, Copy)]
pub(super) enum Collects {
    Properties,
    PropertiesPastConditionals,
    Items,
    ItemsPastConditionals,
    Conditionals,
}

/// What a definition read to its end adds to a walk that reaches it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Adds {
    Nothing,
    /// Every property or every item.
    Everything,
    /// Something that only reading it again tells.
    Something,
}

/// The definitions of one document read to their end, by address. Such a definition leads neither
/// back to itself nor to a schema that cannot be read, so this holds wherever it is reached from.
#[derive(Default)]
pub(super) struct KnownDefinitions(AHashMap<usize, [Option<Adds>; 5]>);

/// Reference reads one `unevaluated*` computation may still perform before the document is left
/// `Raw`. A definition known to add nothing new needs none.
pub(super) struct ReferenceReads<'k> {
    /// `None` once a read was refused.
    left: Option<u32>,
    known: &'k mut KnownDefinitions,
}

impl<'k> ReferenceReads<'k> {
    pub(super) fn new(known: &'k mut KnownDefinitions) -> Self {
        Self {
            left: Some(10_000),
            known,
        }
    }

    fn take(&mut self) -> bool {
        self.left = self.left.and_then(|left| left.checked_sub(1));
        self.left.is_some()
    }

    pub(super) fn known(&self, target: &Value, collects: Collects) -> Option<Adds> {
        self.known.0.get(&address(target))?[collects as usize]
    }

    pub(super) fn learn(&mut self, target: &Value, collects: Collects, adds: Adds) {
        self.known.0.entry(address(target)).or_default()[collects as usize] = Some(adds);
    }
}

/// Where a `$ref` leads.
pub(super) enum Target<'a> {
    /// A boolean schema: no keywords, so nothing is evaluated.
    Boolean,
    Keywords(&'a Value, &'a Map<String, Value>, Scope<'a>),
    /// Another draft, or not a schema.
    Unreadable,
}

pub(super) fn target_of<'a>(
    reference: &str,
    scope: &Scope<'a>,
) -> Result<Target<'a>, CanonicalizationError> {
    let (target, resolver, draft) = scope.lookup(reference)?.into_inner();
    if draft != scope.draft() {
        return Ok(Target::Unreadable);
    }
    Ok(match target {
        Value::Bool(_) => Target::Boolean,
        Value::Object(map) => Target::Keywords(target, map, scope.at(resolver, draft)),
        Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_) => Target::Unreadable,
    })
}

/// How far a referenced definition was read.
enum Progress {
    Reading,
    Read,
}

/// The definitions read so far, by address.
#[derive(Default)]
pub(super) struct ReadTargets(AHashMap<usize, Progress>);

/// What to do with a definition a reference leads to.
pub(super) enum Arrival {
    Read,
    /// It was read before and has nothing to add.
    Skip,
    /// It leads back to itself, or too many were read.
    Stop,
}

impl ReadTargets {
    pub(super) fn arrive(&mut self, target: &Value, reads: &mut ReferenceReads<'_>) -> Arrival {
        match self.0.get(&address(target)) {
            Some(Progress::Reading) => return Arrival::Stop,
            Some(Progress::Read) => return Arrival::Skip,
            None => {}
        }
        if !reads.take() {
            return Arrival::Stop;
        }
        self.0.insert(address(target), Progress::Reading);
        Arrival::Read
    }

    pub(super) fn leave(&mut self, target: &Value) {
        self.0.insert(address(target), Progress::Read);
    }
}

/// What is still to be read, last first.
enum Step<'v, 'a> {
    Schema(&'v Value, Rc<Scope<'a>>),
    Reference(&'v str, Rc<Scope<'a>>),
    /// The branches of an `anyOf` or `oneOf`.
    Alternatives(&'v Value, Rc<Scope<'a>>),
    /// Everything below the definition was read.
    Leave {
        target: &'v Value,
        /// [`Collected::additions`] before the definition was read.
        additions: usize,
        /// Whether everything was evaluated without it.
        was_everything: bool,
    },
}

/// What was collected for one schema.
struct Collected<C> {
    evaluated: C,
    /// How many of the schemas read evaluate something, whether or not another one does as well.
    additions: usize,
    targets: ReadTargets,
    /// The conditionals were split into cases, so they are read past. So are the alternatives whose
    /// branches disagree.
    is_split: bool,
}

impl<'v, C: Evaluated<'v>> Collected<C> {
    fn new(is_split: bool) -> Self {
        Self {
            evaluated: C::default(),
            additions: 0,
            targets: ReadTargets::default(),
            is_split,
        }
    }

    fn collects(&self) -> Collects {
        C::COLLECTED[usize::from(self.is_split)]
    }

    fn add(&mut self, evaluated: C) {
        if evaluated == C::default() {
            return;
        }
        self.additions += 1;
        if self.evaluated == C::default() {
            self.evaluated = evaluated;
        } else {
            self.evaluated.merge(evaluated);
        }
    }

    /// Add what `target` is known to evaluate. `false` where it has to be read for that.
    fn add_known(&mut self, target: &Value, reads: &ReferenceReads<'_>) -> bool {
        match reads.known(target, self.collects()) {
            Some(Adds::Nothing) => true,
            Some(Adds::Everything) => {
                self.add(C::everything());
                true
            }
            Some(Adds::Something) if self.evaluated.is_everything() => {
                self.additions += 1;
                true
            }
            Some(Adds::Something) | None => false,
        }
    }
}

/// An `anyOf` or `oneOf` being read. Each branch is collected on its own, to be compared.
struct Alternatives<'v, 'a, C> {
    address: usize,
    remaining: std::slice::Iter<'v, Value>,
    scope: Rc<Scope<'a>>,
    /// What each branch read so far evaluates.
    agreed: Option<C>,
    outer: Collected<C>,
    /// The steps that were waiting when this one started.
    waiting: usize,
}

/// Collects what one schema evaluates. A definition is read once for all references to it, and
/// so are alternatives in it.
struct Walk<'v, 'a, C> {
    collected: Collected<C>,
    steps: Vec<Step<'v, 'a>>,
    /// The alternatives the current step is inside, outermost first.
    alternatives: Vec<Alternatives<'v, 'a, C>>,
    /// What the branches of alternatives evaluate, by address: `None` where they disagree, cannot
    /// be read or are being read.
    agreed: AHashMap<usize, Option<Rc<C>>>,
}

/// What `body` evaluates with nothing inside it split; `None` when the instance decides it.
pub(super) fn evaluated_by<'v, 'a: 'v, C: Evaluated<'v>>(
    body: &'v Value,
    scope: &Scope<'a>,
    reads: &mut ReferenceReads<'_>,
) -> Result<Option<C>, CanonicalizationError> {
    let mut walk = Walk::new(false);
    walk.steps.push(Step::Schema(body, Rc::new(scope.clone())));
    walk.run(reads)
}

/// What the in-place applicators of `map` evaluate. Every `allOf` branch and the target of a `$ref`
/// pass, so what they evaluate adds up. Alternatives add to it only when each branch evaluates the
/// same, since otherwise which branch matched decides what is left over.
pub(super) fn evaluated_beside<'v, 'a: 'v, C: Evaluated<'v>>(
    map: &'v Map<String, Value>,
    scope: &Scope<'a>,
    is_split: bool,
    reads: &mut ReferenceReads<'_>,
) -> Result<Option<C>, CanonicalizationError> {
    let mut walk = Walk::new(is_split);
    walk.read_applicators(map, &Rc::new(scope.clone()));
    walk.run(reads)
}

impl<'v, 'a: 'v, C: Evaluated<'v>> Walk<'v, 'a, C> {
    fn new(is_split: bool) -> Self {
        Self {
            collected: Collected::new(is_split),
            steps: Vec::new(),
            alternatives: Vec::new(),
            agreed: AHashMap::new(),
        }
    }

    fn run(mut self, reads: &mut ReferenceReads<'_>) -> Result<Option<C>, CanonicalizationError> {
        loop {
            let waiting = self.alternatives.last().map_or(0, |inside| inside.waiting);
            let is_readable = if self.steps.len() > waiting {
                let step = self.steps.pop().expect("a step is left");
                self.advance(step, reads)?
            } else if let Some(inside) = self.alternatives.pop() {
                self.finish_branch(inside)
            } else {
                return Ok(Some(self.collected.evaluated));
            };
            // Alternatives left for the lack of reads may evaluate something.
            if !is_readable && (reads.left.is_none() || !self.leave_alternatives()) {
                return Ok(None);
            }
        }
    }

    /// `false` where the instance decides what is evaluated.
    fn advance(
        &mut self,
        step: Step<'v, 'a>,
        reads: &mut ReferenceReads<'_>,
    ) -> Result<bool, CanonicalizationError> {
        match step {
            Step::Schema(schema, scope) => match schema {
                Value::Bool(_) => Ok(true),
                // A branch may have its own `$id`, shifting the base for a `$ref` inside it.
                Value::Object(map) => Ok(match scope.in_subresource(schema)? {
                    Some(scope) => self.read(map, &Rc::new(scope)),
                    None => false,
                }),
                Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_) => Ok(false),
            },
            Step::Reference(reference, scope) => match target_of(reference, &scope)? {
                Target::Boolean => Ok(true),
                Target::Unreadable => Ok(false),
                Target::Keywords(target, map, scope) => {
                    if self.collected.add_known(target, reads) {
                        return Ok(true);
                    }
                    Ok(match self.collected.targets.arrive(target, reads) {
                        Arrival::Read => {
                            self.steps.push(Step::Leave {
                                target,
                                additions: self.collected.additions,
                                was_everything: self.collected.evaluated.is_everything(),
                            });
                            self.read(map, &Rc::new(scope))
                        }
                        Arrival::Skip => {
                            self.collected.additions += 1;
                            true
                        }
                        Arrival::Stop => false,
                    })
                }
            },
            Step::Alternatives(branches, scope) => Ok(self.enter_alternatives(branches, scope)),
            Step::Leave {
                target,
                additions,
                was_everything,
            } => {
                self.collected.targets.leave(target);
                let adds = if self.collected.additions == additions {
                    Adds::Nothing
                } else if !was_everything && self.collected.evaluated.is_everything() {
                    Adds::Everything
                } else {
                    Adds::Something
                };
                reads.learn(target, self.collected.collects(), adds);
                Ok(true)
            }
        }
    }

    fn read(&mut self, map: &'v Map<String, Value>, scope: &Rc<Scope<'a>>) -> bool {
        let draft = scope.draft();
        if has_unresolved_applicator(map, draft)
            || (!self.collected.is_split && has_conditional(map))
        {
            return false;
        }
        let mut evaluated = C::default();
        let reach = evaluated.read(map, draft);
        self.collected.add(evaluated);
        match reach {
            Reach::Undecided => false,
            Reach::Complete => true,
            Reach::Open => {
                self.read_applicators(map, scope);
                true
            }
        }
    }

    fn read_applicators(&mut self, map: &'v Map<String, Value>, scope: &Rc<Scope<'a>>) {
        for keyword in ["oneOf", "anyOf"] {
            if let Some(branches @ Value::Array(_)) = map.get(keyword) {
                self.steps
                    .push(Step::Alternatives(branches, Rc::clone(scope)));
            }
        }
        if let Some(Value::String(reference)) = map.get("$ref") {
            self.steps
                .push(Step::Reference(reference, Rc::clone(scope)));
        }
        if let Some(Value::Array(branches)) = map.get("allOf") {
            for branch in branches.iter().rev() {
                self.steps.push(Step::Schema(branch, Rc::clone(scope)));
            }
        }
    }

    fn enter_alternatives(&mut self, branches: &'v Value, scope: Rc<Scope<'a>>) -> bool {
        let address = address(branches);
        match self.agreed.get(&address) {
            Some(Some(agreed)) => {
                self.collected.add(C::clone(agreed));
                return true;
            }
            Some(None) => return self.collected.is_split,
            None => {}
        }
        self.agreed.insert(address, None);
        let remaining = branches.as_array().map(Vec::as_slice).unwrap_or_default();
        let entered = Alternatives {
            address,
            remaining: remaining.iter(),
            scope,
            agreed: None,
            // Nothing under a branch was split.
            outer: std::mem::replace(&mut self.collected, Collected::new(false)),
            waiting: self.steps.len(),
        };
        self.next_branch(entered);
        true
    }

    /// Start the next branch of `inside`, or leave it after the last one.
    fn next_branch(&mut self, mut inside: Alternatives<'v, 'a, C>) {
        if let Some(branch) = inside.remaining.next() {
            self.steps
                .push(Step::Schema(branch, Rc::clone(&inside.scope)));
            self.alternatives.push(inside);
        } else {
            self.collected = inside.outer;
            let agreed = inside.agreed.unwrap_or_default();
            self.collected.add(agreed.clone());
            self.agreed.insert(inside.address, Some(Rc::new(agreed)));
        }
    }

    /// `false` where the branch evaluates something else than the ones before it.
    fn finish_branch(&mut self, mut inside: Alternatives<'v, 'a, C>) -> bool {
        let evaluated = std::mem::replace(&mut self.collected, Collected::new(false)).evaluated;
        match &inside.agreed {
            Some(first) if *first != evaluated => {
                self.alternatives.push(inside);
                return false;
            }
            Some(_) => {}
            None => inside.agreed = Some(evaluated),
        }
        self.next_branch(inside);
        true
    }

    /// Give up on the alternatives being read, up to those that may stay undecided. `false` where
    /// there are none.
    fn leave_alternatives(&mut self) -> bool {
        while let Some(undecided) = self.alternatives.pop() {
            self.steps.truncate(undecided.waiting);
            self.collected = undecided.outer;
            if self.collected.is_split {
                return true;
            }
        }
        false
    }
}
