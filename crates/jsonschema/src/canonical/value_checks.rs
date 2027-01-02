//! The values a run has checked, for when it checks an equal value against the same schema again.
use std::{
    cell::OnceCell,
    hash::{Hash, Hasher},
    sync::Arc,
};

use ahash::AHasher;
use serde_json::Value;

use crate::canonical::{
    ir::{hash_value, CanonicalJson, NumberForm, Schema, SchemaKind, UncheckableKeyword, Verdict},
    recent_results::RecentResults,
};

/// What remembering a check costs beside its schema and value.
const CHECK_OVERHEAD: usize = 4;

/// A value being checked, with what its checks share: each part is made when first needed.
pub(crate) struct CheckedValue<'v> {
    value: &'v Value,
    hash: OnceCell<u64>,
    copy: OnceCell<Arc<Value>>,
    node: OnceCell<Schema>,
}

impl<'v> CheckedValue<'v> {
    pub(crate) fn new(value: &'v Value) -> Self {
        Self {
            value,
            hash: OnceCell::new(),
            copy: OnceCell::new(),
            node: OnceCell::new(),
        }
    }

    pub(crate) fn value(&self) -> &'v Value {
        self.value
    }

    /// The value as a `const` node.
    pub(crate) fn node(&self) -> &Schema {
        self.node
            .get_or_init(|| Schema::new(SchemaKind::Const(CanonicalJson::from_value(self.value))))
    }

    fn hash(&self) -> u64 {
        *self.hash.get_or_init(|| {
            let mut hasher = AHasher::default();
            hash_value(self.value, &mut hasher);
            hasher.finish()
        })
    }

    fn copy(&self) -> Arc<Value> {
        Arc::clone(self.copy.get_or_init(|| Arc::new(self.value.clone())))
    }
}

/// A question whether `schema` accepts a value.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct ValueCheck {
    schema: Schema,
    value_hash: u64,
    uncheckable: UncheckableKeyword,
    form: NumberForm,
}

impl ValueCheck {
    pub(super) fn of(
        schema: &Schema,
        value: &CheckedValue<'_>,
        uncheckable: UncheckableKeyword,
        form: NumberForm,
    ) -> Self {
        Self {
            schema: schema.clone(),
            value_hash: value.hash(),
            uncheckable,
            form,
        }
    }
}

/// What a check of `value` gave, beside whether that rests on a keyword no checker covers.
#[derive(Clone)]
struct CheckedVerdict {
    value: Arc<Value>,
    verdict: Verdict,
    unchecked: bool,
}

/// What is known about a check.
pub(super) enum PastCheck {
    /// Nobody asked lately.
    New,
    /// Asked before, with the outcome not kept.
    Repeated,
    Decided {
        verdict: Verdict,
        unchecked: bool,
    },
}

/// The values checked lately. Most checks are made once, so an outcome is kept, with a copy of the
/// value, from the second time on.
#[derive(Default)]
pub(super) struct ValueChecks(RecentResults<ValueCheck, Option<CheckedVerdict>>);

impl ValueChecks {
    pub(super) fn recall(&mut self, check: &ValueCheck, value: &CheckedValue<'_>) -> PastCheck {
        let size = |check: &ValueCheck, checked: &Option<CheckedVerdict>| {
            size_of_check(check, checked.as_ref())
        };
        match self.0.recall(check.clone(), size) {
            // Different values may share a hash.
            Some(Some(known)) if *known.value == *value.value => PastCheck::Decided {
                verdict: known.verdict,
                unchecked: known.unchecked,
            },
            Some(_) => PastCheck::Repeated,
            None => {
                self.0
                    .insert(check.clone(), None, size_of_check(check, None));
                PastCheck::New
            }
        }
    }

    pub(super) fn remember(
        &mut self,
        check: ValueCheck,
        value: &CheckedValue<'_>,
        verdict: Verdict,
        unchecked: bool,
    ) {
        let checked = CheckedVerdict {
            value: value.copy(),
            verdict,
            unchecked,
        };
        let size = size_of_check(&check, Some(&checked));
        self.0.insert(check, Some(checked), size);
    }
}

fn size_of_check(check: &ValueCheck, checked: Option<&CheckedVerdict>) -> usize {
    CHECK_OVERHEAD
        + check.schema.kind().own_entries()
        + checked.map_or(0, |checked| size_of_value(&checked.value))
}

fn size_of_value(value: &Value) -> usize {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => 1,
        Value::Array(items) => 1 + items.iter().map(size_of_value).sum::<usize>(),
        Value::Object(map) => 1 + map.values().map(size_of_value).sum::<usize>(),
    }
}
