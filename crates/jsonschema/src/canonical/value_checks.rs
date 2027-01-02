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

/// How many checks are marked as asked before the older marks are forgotten.
const MARKS_CAPACITY: usize = 1 << 14;

/// How much the verdicts remembered since the last turnover may hold, in the entries of their
/// schemas and values.
const VERDICTS_CAPACITY: usize = 1 << 18;

/// What remembering a verdict costs beside its schema and value.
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

    fn hash(&self) -> u64 {
        let mut hasher = AHasher::default();
        Hash::hash(self, &mut hasher);
        hasher.finish()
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

/// The values checked lately. Many runs check none, so the first check makes the tables.
#[derive(Default)]
pub(super) struct ValueChecks(Option<Box<RecentChecks>>);

/// Most checks are made once, and a run makes many, so the first one leaves only a mark. An outcome
/// is kept, with the schema and the value, from the second one on.
#[derive(Default)]
struct RecentChecks {
    /// Hashes of the checks asked. Two checks that share one are both taken for repeated.
    marks: RecentResults<u64, (), MARKS_CAPACITY>,
    verdicts: RecentResults<ValueCheck, CheckedVerdict, VERDICTS_CAPACITY>,
}

impl ValueChecks {
    pub(super) fn recall(&mut self, check: &ValueCheck, value: &CheckedValue<'_>) -> PastCheck {
        let checks = self.0.get_or_insert_default();
        let mark = check.hash();
        if checks.marks.recall(mark, |_, ()| 1).is_none() {
            checks.marks.insert(mark, (), 1);
            return PastCheck::New;
        }
        match checks.verdicts.recall(check.clone(), size_of_check) {
            // Different values may share a hash.
            Some(known) if *known.value == *value.value => PastCheck::Decided {
                verdict: known.verdict,
                unchecked: known.unchecked,
            },
            Some(_) | None => PastCheck::Repeated,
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
        let size = size_of_check(&check, &checked);
        self.0
            .get_or_insert_default()
            .verdicts
            .insert(check, checked, size);
    }
}

fn size_of_check(check: &ValueCheck, checked: &CheckedVerdict) -> usize {
    CHECK_OVERHEAD + check.schema.kind().own_entries() + size_of_value(&checked.value)
}

fn size_of_value(value: &Value) -> usize {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => 1,
        Value::Array(items) => 1 + items.iter().map(size_of_value).sum::<usize>(),
        Value::Object(map) => 1 + map.values().map(size_of_value).sum::<usize>(),
    }
}
