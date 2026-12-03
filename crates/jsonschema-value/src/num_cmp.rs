//! Exact comparisons between primitive numbers of different types.
//!
//! `u64::MAX as f64` rounds up to 2^64, so comparing through `as f64` is wrong for large
//! integers. Here every integer widens to `i128` and every float to `f64`, both losslessly, and
//! an integer meets a float through its integral and fractional parts.

use std::cmp::Ordering;

/// Comparison of `Self` against `Other` by exact mathematical value.
///
/// `NaN` is unordered with everything, `-0.0` equals `0`, and infinities lie past every integer.
pub trait NumCmp<Other: Copy>: Copy {
    /// Ordering of `self` against `other`, or `None` when either is `NaN`.
    fn num_cmp(self, other: Other) -> Option<Ordering>;

    /// `self == other`.
    #[inline]
    fn num_eq(self, other: Other) -> bool {
        self.num_cmp(other) == Some(Ordering::Equal)
    }

    /// `self != other`.
    #[inline]
    fn num_ne(self, other: Other) -> bool {
        !self.num_eq(other)
    }

    /// `self < other`.
    #[inline]
    fn num_lt(self, other: Other) -> bool {
        self.num_cmp(other) == Some(Ordering::Less)
    }

    /// `self > other`.
    #[inline]
    fn num_gt(self, other: Other) -> bool {
        self.num_cmp(other) == Some(Ordering::Greater)
    }

    /// `self <= other`.
    #[inline]
    fn num_le(self, other: Other) -> bool {
        matches!(self.num_cmp(other), Some(Ordering::Less | Ordering::Equal))
    }

    /// `self >= other`.
    #[inline]
    fn num_ge(self, other: Other) -> bool {
        matches!(
            self.num_cmp(other),
            Some(Ordering::Greater | Ordering::Equal)
        )
    }
}

#[derive(Clone, Copy)]
enum Num {
    Int(i128),
    Float(f64),
}

trait IntoNum: Copy {
    fn into_num(self) -> Num;
}

macro_rules! impl_into_num {
    (int: $($int:ty),*; float: $($float:ty),*) => {
        $(
            impl IntoNum for $int {
                #[inline]
                fn into_num(self) -> Num {
                    Num::Int(i128::from(self))
                }
            }
        )*
        $(
            impl IntoNum for $float {
                #[inline]
                fn into_num(self) -> Num {
                    Num::Float(f64::from(self))
                }
            }
        )*
    };
}

impl_into_num!(int: i8, i16, i32, i64, u8, u16, u32, u64; float: f32, f64);

// `usize` and `isize` are at most 64 bits on every supported target.
#[allow(clippy::cast_possible_truncation, clippy::cast_lossless)]
impl IntoNum for usize {
    #[inline]
    fn into_num(self) -> Num {
        Num::Int(self as u64 as i128)
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_lossless)]
impl IntoNum for isize {
    #[inline]
    fn into_num(self) -> Num {
        Num::Int(self as i64 as i128)
    }
}

/// 2^64. Every integer here lies in `[-2^63, 2^64)`.
const TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;

#[inline]
fn int_cmp_float(int: i128, float: f64) -> Option<Ordering> {
    if float.is_nan() {
        return None;
    }
    if float >= TWO_POW_64 {
        return Some(Ordering::Less);
    }
    if float < -TWO_POW_64 {
        return Some(Ordering::Greater);
    }
    // `float` is in `[-2^64, 2^64)`, so its integral part converts to `i128` exactly.
    let integral = float.trunc();
    #[allow(clippy::cast_possible_truncation)]
    let ordering = int.cmp(&(integral as i128));
    if ordering != Ordering::Equal {
        return Some(ordering);
    }
    // Same integral part: the fractional part, exact in `f64`, decides.
    (0.0).partial_cmp(&(float - integral))
}

#[inline]
fn compare(left: Num, right: Num) -> Option<Ordering> {
    match (left, right) {
        (Num::Int(a), Num::Int(b)) => Some(a.cmp(&b)),
        (Num::Float(a), Num::Float(b)) => a.partial_cmp(&b),
        (Num::Int(a), Num::Float(b)) => int_cmp_float(a, b),
        (Num::Float(a), Num::Int(b)) => int_cmp_float(b, a).map(Ordering::reverse),
    }
}

macro_rules! impl_num_cmp {
    ($($left:ty),*) => {
        $(
            impl_num_cmp!(@rhs $left; i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64);
        )*
    };
    (@rhs $left:ty; $($right:ty),*) => {
        $(
            impl NumCmp<$right> for $left {
                #[inline]
                fn num_cmp(self, other: $right) -> Option<Ordering> {
                    compare(self.into_num(), other.into_num())
                }
            }
        )*
    };
}

impl_num_cmp!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64);

#[cfg(test)]
#[allow(clippy::cast_precision_loss)]
mod tests {
    use super::NumCmp;
    use std::cmp::Ordering::{Equal, Greater, Less};
    use test_case::test_case;

    const TWO_POW_53: u64 = 1 << 53;
    const TWO_POW_63: u64 = 1 << 63;

    #[test_case(TWO_POW_53, TWO_POW_53 as f64, Some(Equal); "2^53 exact")]
    #[test_case(TWO_POW_53 + 1, TWO_POW_53 as f64, Some(Greater); "2^53 + 1 rounds down to 2^53")]
    #[test_case(TWO_POW_53 - 1, TWO_POW_53 as f64, Some(Less); "2^53 - 1")]
    #[test_case(TWO_POW_63, 9_223_372_036_854_775_808.0, Some(Equal); "2^63 exact")]
    #[test_case(TWO_POW_63 - 1, 9_223_372_036_854_775_808.0, Some(Less); "i64::MAX below 2^63")]
    #[test_case(u64::MAX, u64::MAX as f64, Some(Less); "u64::MAX below 2^64")]
    #[test_case(u64::MAX, 18_446_744_073_709_549_568.0, Some(Greater); "u64::MAX above largest f64 below 2^64")]
    #[test_case(0, -0.0, Some(Equal); "zero equals negative zero")]
    #[test_case(0, 0.5, Some(Less); "fraction above")]
    #[test_case(1, 0.5, Some(Greater); "fraction below")]
    #[test_case(0, f64::NAN, None; "nan")]
    #[test_case(u64::MAX, f64::INFINITY, Some(Less); "positive infinity")]
    #[test_case(0, f64::NEG_INFINITY, Some(Greater); "negative infinity")]
    #[test_case(0, f64::MIN_POSITIVE, Some(Less); "smallest positive normal")]
    fn u64_vs_f64(int: u64, float: f64, expected: Option<std::cmp::Ordering>) {
        assert_eq!(int.num_cmp(float), expected);
        assert_eq!(
            float.num_cmp(int),
            expected.map(std::cmp::Ordering::reverse)
        );
    }

    #[test_case(i64::MIN, -9_223_372_036_854_775_808.0, Some(Equal); "i64::MIN is -2^63")]
    #[test_case(i64::MIN + 1, -9_223_372_036_854_775_808.0, Some(Greater); "i64::MIN + 1")]
    #[test_case(i64::MAX, i64::MAX as f64, Some(Less); "i64::MAX rounds up to 2^63")]
    #[test_case(-(1 << 53) - 1, -(TWO_POW_53 as f64), Some(Less); "-2^53 - 1")]
    #[test_case(-1, -0.5, Some(Less); "negative fraction above")]
    #[test_case(0, -0.5, Some(Greater); "negative fraction below")]
    #[test_case(-1, -1.0, Some(Equal); "negative exact")]
    #[test_case(i64::MIN, -1e300, Some(Greater); "far below")]
    #[test_case(i64::MIN, f64::NEG_INFINITY, Some(Greater); "negative infinity")]
    #[test_case(i64::MAX, f64::INFINITY, Some(Less); "positive infinity")]
    #[test_case(-1, f64::NAN, None; "nan")]
    fn i64_vs_f64(int: i64, float: f64, expected: Option<std::cmp::Ordering>) {
        assert_eq!(int.num_cmp(float), expected);
        assert_eq!(
            float.num_cmp(int),
            expected.map(std::cmp::Ordering::reverse)
        );
    }

    #[test]
    fn signed_vs_unsigned() {
        assert!((-1i64).num_lt(0u64));
        assert!(u64::MAX.num_gt(i64::MAX));
        assert!(TWO_POW_63.num_gt(i64::MAX));
        assert!((i64::MAX as u64).num_eq(i64::MAX));
        assert!(i64::MIN.num_lt(u64::MIN));
        assert!(5u8.num_eq(5i32));
        assert!(usize::MAX.num_ge(u64::from(u32::MAX)));
        assert!(isize::MIN.num_lt(0usize));
    }

    #[test]
    fn floats() {
        assert!(0.0f64.num_eq(-0.0f64));
        assert!(0.1f32.num_ne(0.1f64));
        assert!(0.5f32.num_eq(0.5f64));
        assert_eq!(f64::NAN.num_cmp(f64::NAN), None);
        assert!(f64::NAN.num_ne(f64::NAN));
        assert!(f32::NEG_INFINITY.num_lt(f64::MIN));
        assert!(f64::INFINITY.num_gt(u64::MAX));
    }

    #[test]
    fn nan_fails_every_ordering() {
        let nan = f64::NAN;
        for int in [0u64, 1, u64::MAX] {
            assert!(!int.num_eq(nan));
            assert!(int.num_ne(nan));
            assert!(!int.num_lt(nan));
            assert!(!int.num_le(nan));
            assert!(!int.num_gt(nan));
            assert!(!int.num_ge(nan));
        }
    }

    #[test]
    fn derived_operators() {
        assert!(3u64.num_le(3.0f64));
        assert!(3u64.num_ge(3.0f64));
        assert!(3u64.num_le(3.5f64));
        assert!(!3u64.num_ge(3.5f64));
        assert!(4i64.num_gt(3.5f64));
        assert!(!4i64.num_le(3.5f64));
    }
}
