#![allow(
    clippy::cast_precision_loss,
    clippy::missing_panics_doc,
    clippy::must_use_candidate
)]

use serde_json::Number;

pub use crate::numeric::BoundOp;
use crate::{
    decimal::Decimal,
    numeric::{Divisor, Limit, WrittenLimit, MAX_SAFE_INTEGER},
    JsonNumber,
};

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledBound {
    op: BoundOp,
    limit: CompiledLimit,
}

#[derive(Clone, Debug, PartialEq)]
enum CompiledLimit {
    U64(u64),
    I64(i64),
    F64(f64),
    Written(WrittenLimit),
}

pub fn compile_bound(op: BoundOp, limit: &Number) -> CompiledBound {
    let limit = if let Some(limit) = limit.as_u64() {
        CompiledLimit::U64(limit)
    } else if let Some(limit) = limit.as_i64() {
        CompiledLimit::I64(limit)
    } else if let Some(limit) = WrittenLimit::new(limit) {
        CompiledLimit::Written(limit)
    } else {
        CompiledLimit::F64(
            limit
                .as_f64()
                .expect("a number without text is held as a float"),
        )
    };
    CompiledBound { op, limit }
}

pub fn check_bound(compiled: &CompiledBound, value: &Number) -> bool {
    let op = compiled.op;
    match &compiled.limit {
        CompiledLimit::U64(limit) => limit.accepts(op, value),
        CompiledLimit::I64(limit) => limit.accepts(op, value),
        CompiledLimit::F64(limit) => limit.accepts(op, value),
        CompiledLimit::Written(limit) => limit.accepts(op, value),
    }
}

/// How exactly a `multipleOf` divisor is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DivisorKind {
    /// An integer held exactly.
    Whole,
    /// An integer past `2^53` held as a float, which its neighbours can round to.
    WholeLossy,
    /// A fraction.
    Fractional,
}

/// How exactly `divisor` is held.
pub fn divisor_kind(divisor: &Number) -> DivisorKind {
    if let Some(text) = divisor.written_digits() {
        return if Decimal::parse(&text).is_integer() {
            DivisorKind::Whole
        } else {
            DivisorKind::Fractional
        };
    }
    match divisor.as_f64() {
        Some(value) if value.fract() != 0. => DivisorKind::Fractional,
        Some(value) if value.abs() <= MAX_SAFE_INTEGER as f64 => DivisorKind::Whole,
        _ => DivisorKind::WholeLossy,
    }
}

/// Whether `value` satisfies `multipleOf: divisor`.
pub fn satisfies_multiple_of(divisor: &Number, value: &Number) -> bool {
    Divisor::new(divisor).is_none_or(|divisor| divisor.divides(value))
}
