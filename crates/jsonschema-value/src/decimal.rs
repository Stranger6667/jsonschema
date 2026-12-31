//! JSON numbers read from their digits, exactly at any magnitude.

#![allow(clippy::cast_possible_wrap)]

use std::{
    cmp::Ordering,
    hash::{Hash, Hasher},
};

/// Far past the length of any text, so adding digit positions to it never changes its sign.
const FAR_APART: i128 = 10_i128.pow(30);

/// The digits of a JSON number in place, as `digits * 10^exponent`.
pub(crate) struct Decimal<'a> {
    negative: bool,
    /// From the first digit that is not zero to the last one, the decimal point included when it
    /// is between them. Empty for zero.
    digits: &'a [u8],
    count: usize,
    /// The power of ten of the last digit, before the written exponent.
    position: i64,
    exponent: &'a [u8],
    exponent_negative: bool,
}

impl<'a> Decimal<'a> {
    /// The number written in `text`, a JSON number literal.
    #[inline]
    pub(crate) fn parse(text: &'a str) -> Self {
        let (negative, text) = strip_sign(text.as_bytes());
        let (mut first, mut last) = (None, 0);
        let (mut point, mut end) = (None, text.len());
        for (index, byte) in text.iter().enumerate() {
            match byte {
                b'0' => {}
                b'1'..=b'9' => {
                    first.get_or_insert(index);
                    last = index;
                }
                b'.' => point = Some(index),
                _ => {
                    end = index;
                    break;
                }
            }
        }
        let Some(first) = first else {
            return Decimal {
                negative: false,
                digits: &[],
                count: 0,
                position: 0,
                exponent: &[],
                exponent_negative: false,
            };
        };
        let point = point.unwrap_or(end);
        let (exponent_negative, exponent) = strip_sign(text.get(end + 1..).unwrap_or_default());
        let digits = &text[first..=last];
        Decimal {
            negative,
            digits,
            count: digits.len() - usize::from(first < point && point < last),
            position: if last < point {
                (point - last - 1) as i64
            } else {
                -((last - point) as i64)
            },
            exponent,
            exponent_negative,
        }
    }

    pub(crate) fn is_integer(&self) -> bool {
        self.exponent() >= 0
    }

    /// The number without its sign and fraction, or `None` past `u64`.
    pub(crate) fn integer_part(&self) -> Option<u64> {
        if self.is_zero() {
            return Some(0);
        }
        let length = self.exponent().saturating_add(self.count as i64);
        // The first digit is not zero, so more digits than `u64` has end the loop early.
        (0..length)
            .zip(self.digits().chain(std::iter::repeat(0)))
            .try_fold(0_u64, |integer, (_, digit)| {
                integer.checked_mul(10)?.checked_add(u64::from(digit))
            })
    }

    /// The digits as an integer.
    pub(crate) fn mantissa(&self) -> Option<u64> {
        if self.count < 20 {
            return Some(
                self.digits()
                    .fold(0, |mantissa, digit| mantissa * 10 + u64::from(digit)),
            );
        }
        self.chunks().try_fold(0_u64, |mantissa, (scale, chunk)| {
            mantissa.checked_mul(scale)?.checked_add(chunk)
        })
    }

    /// The power of ten of the last digit, or the closest one `i64` holds.
    pub(crate) fn exponent(&self) -> i64 {
        let written = self.exponent.iter().fold(0_i64, |exponent, byte| {
            exponent
                .saturating_mul(10)
                .saturating_add(i64::from(byte - b'0'))
        });
        let written = if self.exponent_negative {
            -written
        } else {
            written
        };
        written.saturating_add(self.position)
    }

    pub(crate) fn is_zero(&self) -> bool {
        self.count == 0
    }

    pub(crate) fn is_positive(&self) -> bool {
        self.sign() > 0
    }

    pub(crate) fn is_negative(&self) -> bool {
        self.sign() < 0
    }

    /// How many digits the number has, without leading and trailing zeros.
    pub(crate) fn count(&self) -> usize {
        self.count
    }

    /// The digits in runs of up to 19, which `u64` holds, each with the power of ten that makes
    /// room for it.
    pub(crate) fn chunks(&self) -> impl Iterator<Item = (u64, u64)> + 'a {
        let mut digits = self.digits();
        let mut left = self.count;
        std::iter::from_fn(move || {
            let length = left.min(19);
            left -= length;
            (length > 0).then(|| {
                digits
                    .by_ref()
                    .take(length)
                    .fold((1, 0), |(scale, chunk), digit| {
                        (scale * 10, chunk * 10 + u64::from(digit))
                    })
            })
        })
    }

    /// The digits, when no decimal point is between them.
    fn integer_digits(&self) -> Option<&'a [u8]> {
        (self.count == self.digits.len()).then_some(self.digits)
    }

    fn digits(&self) -> impl Iterator<Item = u8> + 'a {
        self.digits
            .iter()
            .filter(|byte| **byte != b'.')
            .map(|byte| byte - b'0')
    }

    fn sign(&self) -> i8 {
        match (self.digits.is_empty(), self.negative) {
            (true, _) => 0,
            (false, true) => -1,
            (false, false) => 1,
        }
    }

    /// The digit of the written exponent at the power of ten `place`, with the exponent's sign.
    fn exponent_digit(&self, place: usize) -> i128 {
        let digit = self
            .exponent
            .len()
            .checked_sub(place + 1)
            .map_or(0, |index| i128::from(self.exponent[index] - b'0'));
        if self.exponent_negative {
            -digit
        } else {
            digit
        }
    }

    /// The exponent of `self` minus the exponent of `other`, or a number of the same sign past
    /// `FAR_APART` digits.
    pub(crate) fn exponent_minus(&self, other: &Decimal<'_>) -> i128 {
        let mut difference = 0;
        for place in (0..self.exponent.len().max(other.exponent.len())).rev() {
            difference = difference * 10 + self.exponent_digit(place) - other.exponent_digit(place);
            difference = difference.clamp(-FAR_APART, FAR_APART);
        }
        difference + i128::from(self.position) - i128::from(other.position)
    }
}

/// The order of the numbers that the JSON literals `left` and `right` write.
#[must_use]
pub fn compare(left: &str, right: &str) -> Ordering {
    let is_digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if is_digits(left) && is_digits(right) {
        // The longer integer is the larger one, because neither starts with a zero.
        return left.len().cmp(&right.len()).then_with(|| left.cmp(right));
    }
    Decimal::parse(left).compare(&Decimal::parse(right))
}

fn strip_sign(text: &[u8]) -> (bool, &[u8]) {
    match text {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, text),
    }
}

impl Hash for Decimal<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // `exponent` differs between equal numbers at the ends of `i64`.
        let exponent = i32::try_from(self.exponent()).unwrap_or(i32::MAX);
        if let Some(mantissa) = self.mantissa() {
            hash_short(mantissa, exponent, self.negative, state);
        } else {
            self.chunks().for_each(|(_, chunk)| state.write_u64(chunk));
            hash_short(0, exponent, self.negative, state);
        }
    }
}

/// The hash of a [`Decimal`] with digits that fit `u64`. `mantissa` does not end in a zero.
pub(crate) fn hash_short<H: Hasher>(mantissa: u64, exponent: i32, negative: bool, state: &mut H) {
    state.write_u64(mantissa);
    state.write_i64(i64::from(exponent) * 2 + i64::from(negative));
}

impl Decimal<'_> {
    fn compare(&self, other: &Self) -> Ordering {
        self.sign().cmp(&other.sign()).then_with(|| {
            // The first digit decides, unless both numbers have it at the same power of ten. There
            // the digits are in dictionary order, because neither number ends in a zero.
            let first_digit = self.exponent_minus(other) + self.count as i128 - other.count as i128;
            let magnitude = first_digit.cmp(&0).then_with(|| {
                match (self.integer_digits(), other.integer_digits()) {
                    (Some(left), Some(right)) => left.cmp(right),
                    _ => self.digits().cmp(other.digits()),
                }
            });
            if self.negative {
                magnitude.reverse()
            } else {
                magnitude
            }
        })
    }
}
