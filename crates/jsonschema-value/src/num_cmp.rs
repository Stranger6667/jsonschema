//! Exact comparisons between `u64`, `i64` and `f64`.

use std::cmp::Ordering;

/// Comparison of `Self` against `Other` by exact mathematical value.
///
/// `NaN` is neither equal to nor ordered with anything.
pub trait NumCmp<Other>: Copy {
    /// Whether `Other` is a float, which holds some numbers rounded.
    const OTHER_IS_FLOAT: bool;

    /// `self == other`.
    fn num_eq(self, other: Other) -> bool;
    /// `self < other`.
    fn num_lt(self, other: Other) -> bool;
    /// `self <= other`.
    fn num_le(self, other: Other) -> bool;
    /// `self > other`.
    fn num_gt(self, other: Other) -> bool;
    /// `self >= other`.
    fn num_ge(self, other: Other) -> bool;
}

macro_rules! impl_through {
    ($($left:ty, $right:ty => $common:ty, $right_is_float:literal;)*) => {
        $(
            impl NumCmp<$right> for $left {
                const OTHER_IS_FLOAT: bool = $right_is_float;

                #[inline]
                fn num_eq(self, other: $right) -> bool {
                    <$common>::from(self) == <$common>::from(other)
                }
                #[inline]
                fn num_lt(self, other: $right) -> bool {
                    <$common>::from(self) < <$common>::from(other)
                }
                #[inline]
                fn num_le(self, other: $right) -> bool {
                    <$common>::from(self) <= <$common>::from(other)
                }
                #[inline]
                fn num_gt(self, other: $right) -> bool {
                    <$common>::from(self) > <$common>::from(other)
                }
                #[inline]
                fn num_ge(self, other: $right) -> bool {
                    <$common>::from(self) >= <$common>::from(other)
                }
            }
        )*
    };
}

impl_through!(
    u64, u64 => u64, false;
    i64, i64 => i64, false;
    f64, f64 => f64, true;
    u64, i64 => i128, false;
    i64, u64 => i128, false;
);

pub(crate) const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
pub(crate) const TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;
const EXACT_IN_F64: u64 = 1 << 53;

// Integers up to 2^53 in magnitude convert to `f64` exactly, so the float comparison is exact.
// Past that, rounding to `f64` is monotonic: an integer whose rounded value differs from a float
// is ordered against that float like its rounded value. On a tie the float is an integer at most
// one past the integer type's range and converts back exactly.

#[inline]
fn u64_converts_exactly(int: u64) -> bool {
    int <= EXACT_IN_F64
}

#[inline]
fn i64_converts_exactly(int: i64) -> bool {
    int.unsigned_abs() <= EXACT_IN_F64
}

#[inline]
fn u64_against_rounded(int: u64, rounded: f64) -> Ordering {
    if rounded == TWO_POW_64 {
        Ordering::Less
    } else {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        int.cmp(&(rounded as u64))
    }
}

#[inline]
fn i64_against_rounded(int: i64, rounded: f64) -> Ordering {
    if rounded == TWO_POW_63 {
        Ordering::Less
    } else {
        #[allow(clippy::cast_possible_truncation)]
        int.cmp(&(rounded as i64))
    }
}

macro_rules! impl_int_float {
    ($($int:ty => $converts_exactly:ident, $against_rounded:ident;)*) => {
        $(
            #[allow(clippy::cast_precision_loss, clippy::float_cmp)]
            impl NumCmp<f64> for $int {
                const OTHER_IS_FLOAT: bool = true;

                #[inline]
                fn num_eq(self, other: f64) -> bool {
                    self as f64 == other
                        && ($converts_exactly(self) || $against_rounded(self, other).is_eq())
                }
                #[inline]
                fn num_lt(self, other: f64) -> bool {
                    let rounded = self as f64;
                    if !$converts_exactly(self) && rounded == other {
                        $against_rounded(self, other).is_lt()
                    } else {
                        rounded < other
                    }
                }
                #[inline]
                fn num_le(self, other: f64) -> bool {
                    let rounded = self as f64;
                    if !$converts_exactly(self) && rounded == other {
                        $against_rounded(self, other).is_le()
                    } else {
                        rounded <= other
                    }
                }
                #[inline]
                fn num_gt(self, other: f64) -> bool {
                    let rounded = self as f64;
                    if !$converts_exactly(self) && rounded == other {
                        $against_rounded(self, other).is_gt()
                    } else {
                        rounded > other
                    }
                }
                #[inline]
                fn num_ge(self, other: f64) -> bool {
                    let rounded = self as f64;
                    if !$converts_exactly(self) && rounded == other {
                        $against_rounded(self, other).is_ge()
                    } else {
                        rounded >= other
                    }
                }
            }

            impl NumCmp<$int> for f64 {
                const OTHER_IS_FLOAT: bool = false;

                #[inline]
                fn num_eq(self, other: $int) -> bool {
                    other.num_eq(self)
                }
                #[inline]
                fn num_lt(self, other: $int) -> bool {
                    other.num_gt(self)
                }
                #[inline]
                fn num_le(self, other: $int) -> bool {
                    other.num_ge(self)
                }
                #[inline]
                fn num_gt(self, other: $int) -> bool {
                    other.num_lt(self)
                }
                #[inline]
                fn num_ge(self, other: $int) -> bool {
                    other.num_le(self)
                }
            }
        )*
    };
}

impl_int_float!(
    u64 => u64_converts_exactly, u64_against_rounded;
    i64 => i64_converts_exactly, i64_against_rounded;
);

#[cfg(test)]
#[allow(clippy::cast_precision_loss)]
mod tests {
    use super::NumCmp;
    use std::{
        cmp::Ordering::{self, Equal, Greater, Less},
        fmt::Debug,
    };
    use test_case::test_case;

    const TWO_POW_53: u64 = 1 << 53;
    const TWO_POW_63: u64 = 1 << 63;

    fn assert_ordering<L, R>(left: L, right: R, expected: Option<Ordering>)
    where
        L: NumCmp<R> + Debug,
        R: NumCmp<L> + Debug,
    {
        assert_eq!(
            [
                left.num_eq(right),
                left.num_lt(right),
                left.num_le(right),
                left.num_gt(right),
                left.num_ge(right),
            ],
            predicates(expected),
            "{left:?} vs {right:?}"
        );
        assert_eq!(
            [
                right.num_eq(left),
                right.num_lt(left),
                right.num_le(left),
                right.num_gt(left),
                right.num_ge(left),
            ],
            predicates(expected.map(Ordering::reverse)),
            "{right:?} vs {left:?}"
        );
    }

    // `==`, `<`, `<=`, `>`, `>=` for an ordering, all false when unordered.
    fn predicates(ordering: Option<Ordering>) -> [bool; 5] {
        [
            ordering == Some(Equal),
            ordering == Some(Less),
            matches!(ordering, Some(Less | Equal)),
            ordering == Some(Greater),
            matches!(ordering, Some(Greater | Equal)),
        ]
    }

    #[test_case(TWO_POW_53, TWO_POW_53 as f64, Some(Equal); "2^53 exact")]
    #[test_case(TWO_POW_53 + 1, TWO_POW_53 as f64, Some(Greater); "2^53 + 1 rounds down to 2^53")]
    #[test_case(TWO_POW_53 - 1, TWO_POW_53 as f64, Some(Less); "2^53 - 1")]
    #[test_case(TWO_POW_63, 9_223_372_036_854_775_808.0, Some(Equal); "2^63 exact")]
    #[test_case(TWO_POW_63 - 1, 9_223_372_036_854_775_808.0, Some(Less); "i64::MAX below 2^63")]
    #[test_case(u64::MAX, u64::MAX as f64, Some(Less); "u64::MAX below 2^64")]
    #[test_case(u64::MAX, 18_446_744_073_709_549_568.0, Some(Greater); "u64::MAX above largest f64 below 2^64")]
    #[test_case(u64::MAX, 1e300, Some(Less); "far above")]
    #[test_case(0, -0.0, Some(Equal); "zero equals negative zero")]
    #[test_case(0, 0.5, Some(Less); "fraction above")]
    #[test_case(1, 0.5, Some(Greater); "fraction below")]
    #[test_case(3, 3.5, Some(Less); "fraction above integral part")]
    #[test_case(4, 3.5, Some(Greater); "fraction below next integer")]
    #[test_case(0, -1e300, Some(Greater); "far below")]
    #[test_case(0, f64::NAN, None; "nan")]
    #[test_case(u64::MAX, f64::NAN, None; "nan against u64::MAX")]
    #[test_case(u64::MAX, f64::INFINITY, Some(Less); "positive infinity")]
    #[test_case(0, f64::NEG_INFINITY, Some(Greater); "negative infinity")]
    #[test_case(0, f64::MIN_POSITIVE, Some(Less); "smallest positive normal")]
    fn u64_against_f64(int: u64, float: f64, expected: Option<Ordering>) {
        assert_ordering(int, float, expected);
    }

    #[test_case(i64::MIN, -9_223_372_036_854_775_808.0, Some(Equal); "i64::MIN is -2^63")]
    #[test_case(i64::MIN + 1, -9_223_372_036_854_775_808.0, Some(Greater); "i64::MIN + 1 rounds to -2^63")]
    #[test_case(i64::MAX, i64::MAX as f64, Some(Less); "i64::MAX rounds up to 2^63")]
    #[test_case(-(1 << 53) - 1, -(TWO_POW_53 as f64), Some(Less); "-2^53 - 1 rounds to -2^53")]
    #[test_case(-1, -0.5, Some(Less); "negative fraction above")]
    #[test_case(0, -0.5, Some(Greater); "negative fraction below")]
    #[test_case(-1, -1.0, Some(Equal); "negative exact")]
    #[test_case(i64::MIN, -1e300, Some(Greater); "far below")]
    #[test_case(i64::MAX, 1e300, Some(Less); "far above")]
    #[test_case(i64::MIN, f64::NEG_INFINITY, Some(Greater); "negative infinity")]
    #[test_case(i64::MAX, f64::INFINITY, Some(Less); "positive infinity")]
    #[test_case(-1, f64::NAN, None; "nan")]
    #[test_case(0, -0.0, Some(Equal); "zero equals negative zero")]
    #[test_case(0, -f64::MIN_POSITIVE, Some(Greater); "negative smallest normal")]
    #[test_case(0, 4.9e-324, Some(Less); "smallest subnormal")]
    #[test_case(i64::MAX, 9_223_372_036_854_774_784.0, Some(Greater); "i64::MAX above largest f64 below 2^63")]
    #[test_case(1 << 53, TWO_POW_53 as f64, Some(Equal); "2^53 exact")]
    #[test_case((1 << 53) + 1, TWO_POW_53 as f64, Some(Greater); "2^53 + 1 rounds down to 2^53")]
    fn i64_against_f64(int: i64, float: f64, expected: Option<Ordering>) {
        assert_ordering(int, float, expected);
    }

    #[test_case(0, -1, Some(Greater); "negative below zero")]
    #[test_case(u64::MAX, i64::MAX, Some(Greater); "u64::MAX above i64::MAX")]
    #[test_case(TWO_POW_63, i64::MAX, Some(Greater); "2^63 above i64::MAX")]
    #[test_case(TWO_POW_63 - 1, i64::MAX, Some(Equal); "i64::MAX as u64")]
    #[test_case(0, i64::MIN, Some(Greater); "i64::MIN")]
    #[test_case(5, 5, Some(Equal); "small equal")]
    fn u64_against_i64(unsigned: u64, signed: i64, expected: Option<Ordering>) {
        assert_ordering(unsigned, signed, expected);
    }

    #[test_case(0.0, -0.0, Some(Equal); "zero equals negative zero")]
    #[test_case(0.1, 0.2, Some(Less); "ordered")]
    #[test_case(f64::NAN, f64::NAN, None; "nan")]
    #[test_case(f64::NEG_INFINITY, f64::MIN, Some(Less); "negative infinity")]
    fn f64_against_f64(left: f64, right: f64, expected: Option<Ordering>) {
        assert_ordering(left, right, expected);
    }
}
