//! The division behind `multipleOf`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::float_cmp
)]

use serde_json::Number;

use crate::{decimal::Decimal, num_cmp::TWO_POW_64, numeric::MAX_SAFE_INTEGER, JsonNumber};

const TWO_POW_53: f64 = MAX_SAFE_INTEGER as f64;

/// A positive `multipleOf` divisor.
#[derive(Clone, Debug, PartialEq)]
pub struct Divisor {
    digits: Digits,
    /// The decimal a float divisor prints as, when it holds another number.
    printed: Option<Box<Digits>>,
    /// The divisor as a float, when it is held as one.
    float: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
enum Digits {
    /// `mantissa * 10^exponent`. An integer that fits has no exponent, any other number has a
    /// mantissa that does not end in a zero.
    Short { mantissa: u64, exponent: i64 },
    /// More digits than fit above, or an exponent that a value can be past `i64` away from.
    Long(Box<LongDigits>),
}

#[derive(Clone, Debug, PartialEq)]
struct LongDigits {
    text: Box<str>,
    modulus: Modulus,
}

impl Divisor {
    /// `None` when `divisor` is not above zero.
    #[must_use]
    pub fn new(divisor: &Number) -> Option<Self> {
        if let Some(divisor) = divisor.as_u64() {
            Self::of_integer(divisor)
        } else if let Some(text) = divisor.written_digits() {
            Self::of_text(&text)
        } else {
            Self::of_float(divisor.as_f64()?)
        }
    }

    #[inline]
    pub(crate) fn of_integer(divisor: u64) -> Option<Self> {
        (divisor > 0).then_some(Self {
            digits: Digits::Short {
                mantissa: divisor,
                exponent: 0,
            },
            printed: None,
            float: None,
        })
    }

    pub(crate) fn of_text(text: &str) -> Option<Self> {
        Some(Self {
            digits: Digits::parse(text)?,
            printed: None,
            float: None,
        })
    }

    pub(crate) fn of_float(divisor: f64) -> Option<Self> {
        if divisor > 0.0 && divisor < TWO_POW_53 {
            let digits = match short_decimal(divisor) {
                Some((mantissa, places)) => Digits::Short {
                    mantissa,
                    exponent: -places,
                },
                None => Digits::parse(zmij::Buffer::new().format(divisor))?,
            };
            return Some(Self {
                digits,
                printed: None,
                float: Some(divisor),
            });
        }
        let printed = Digits::parse(zmij::Buffer::new().format(divisor))?;
        let digits = Digits::parse(&format!("{divisor:.0}"))?;
        let printed = (printed != digits).then(|| Box::new(printed));
        Some(Self {
            digits,
            printed,
            float: Some(divisor),
        })
    }

    /// Whether `value` is a multiple.
    #[inline]
    pub fn divides<N: JsonNumber>(&self, value: &N) -> bool {
        if let Some(value) = value.as_u64() {
            self.divides_integer(value)
        } else if let Some(value) = value.as_i64() {
            self.divides_integer(value.unsigned_abs())
        } else {
            self.divides_not_integer(value)
        }
    }

    /// Whether `value`, held neither as `u64` nor as `i64`, is a multiple.
    fn divides_not_integer<N: JsonNumber>(&self, value: &N) -> bool {
        if let Some(text) = value.written_digits() {
            self.divides_text(&text) || self.divides_rounded(value)
        } else {
            value
                .as_f64()
                .is_some_and(|value| self.divides_float(value))
        }
    }

    #[inline]
    fn divides_integer(&self, value: u64) -> bool {
        match self.digits {
            Digits::Short {
                mantissa,
                exponent: 0,
            } => value % mantissa == 0,
            Digits::Short { mantissa, exponent } if exponent < 0 => {
                short_divides(mantissa, value % mantissa, exponent.unsigned_abs())
            }
            _ => value == 0 || self.divides_text(&value.to_string()),
        }
    }

    /// Whether `value` rounded to `f64` is a multiple of a divisor below 2^53 that is rounded too. A
    /// number is then a multiple of itself.
    fn divides_rounded<N: JsonNumber>(&self, value: &N) -> bool {
        self.float.is_some_and(|divisor| divisor < TWO_POW_53)
            && value.as_f64().is_some_and(|value| {
                // A number too small for `f64` rounds to zero without being a multiple.
                value != 0.0 && value.abs() < TWO_POW_53 && self.divides_float(value)
            })
    }

    /// A float below 2^53 is the decimal it prints as. From there up it is the integer it holds, or
    /// the decimal for a fractional divisor.
    fn divides_float(&self, value: f64) -> bool {
        let magnitude = value.abs();
        if let Digits::Short {
            mantissa,
            exponent: 0,
        } = self.digits
        {
            return whole_divides_float(mantissa, magnitude);
        }
        if let Some(divisor) = self.float {
            if divisor >= TWO_POW_53 {
                return magnitude % divisor == 0.0;
            }
            if magnitude != 0.0 && magnitude < divisor {
                return false;
            }
        }
        if magnitude < TWO_POW_53 {
            if let (Digits::Short { mantissa, exponent }, Some((digits, places))) =
                (&self.digits, short_decimal(magnitude))
            {
                return digits == 0
                    || u64::try_from(-places - exponent)
                        .is_ok_and(|shift| short_divides(*mantissa, digits % mantissa, shift));
            }
        }
        if magnitude < TWO_POW_53 || matches!(self.digits, Digits::Short { exponent: ..0, .. }) {
            let mut buffer = zmij::Buffer::new();
            self.digits
                .divide(&Decimal::parse(buffer.format(magnitude)))
        } else {
            self.digits
                .divide(&Decimal::parse(&format!("{magnitude:.0}")))
        }
    }

    pub(crate) fn divides_text(&self, text: &str) -> bool {
        let value = Decimal::parse(text);
        self.digits.divide(&value)
            || self
                .printed
                .as_ref()
                .is_some_and(|printed| printed.divide(&value))
    }
}

impl Digits {
    /// `None` when the number written in `text` is not above zero.
    fn parse(text: &str) -> Option<Self> {
        let decimal = Decimal::parse(text);
        if !decimal.is_positive() {
            return None;
        }
        let exponent = decimal.exponent();
        let mantissa = decimal
            .mantissa()
            .filter(|_| i32::try_from(exponent).is_ok());
        let Some(mantissa) = mantissa else {
            return Some(Self::Long(Box::new(LongDigits {
                text: text.into(),
                modulus: Modulus::new(&decimal),
            })));
        };
        let integer = u32::try_from(exponent)
            .ok()
            .and_then(|exponent| 10_u64.checked_pow(exponent))
            .and_then(|scale| mantissa.checked_mul(scale));
        Some(match integer {
            Some(mantissa) => Self::Short {
                mantissa,
                exponent: 0,
            },
            None => Self::Short { mantissa, exponent },
        })
    }

    /// Whether `value` is a multiple.
    ///
    /// `value / divisor` is `digits * 10^shift / mantissa`. The digits of `value` do not end in a
    /// zero, so a negative shift, which asks them to divide by ten, leaves a fraction.
    fn divide(&self, value: &Decimal<'_>) -> bool {
        if value.is_zero() {
            return true;
        }
        match self {
            Self::Short { mantissa, exponent } => {
                u64::try_from(value.exponent().saturating_sub(*exponent)).is_ok_and(|shift| {
                    let remainder = if let Some(value) = value.mantissa() {
                        value % mantissa
                    } else {
                        let modulus = u128::from(*mantissa);
                        value.chunks().fold(0, |remainder, (scale, chunk)| {
                            let value =
                                u128::from(remainder) * u128::from(scale) + u128::from(chunk);
                            (value % modulus) as u64
                        })
                    };
                    short_divides(*mantissa, remainder, shift)
                })
            }
            Self::Long(long) => u128::try_from(value.exponent_minus(&Decimal::parse(&long.text)))
                .is_ok_and(|shift| long.modulus.divides(value, shift)),
        }
    }
}

/// Whether the integer that `magnitude` holds is a multiple of `divisor`, which is not zero.
#[inline]
pub(crate) fn whole_divides_float(divisor: u64, magnitude: f64) -> bool {
    if magnitude < TWO_POW_64 {
        let integer = magnitude as u64;
        integer as f64 == magnitude && integer % divisor == 0
    } else if divisor <= MAX_SAFE_INTEGER {
        // The remainder of two floats is exact.
        magnitude % divisor as f64 == 0.0
    } else {
        whole_float_remainder(magnitude, divisor) == 0
    }
}

/// The remainder of the integer that `magnitude`, a finite float from 2^53 up, holds.
fn whole_float_remainder(magnitude: f64, divisor: u64) -> u64 {
    const FRACTION_BITS: u32 = f64::MANTISSA_DIGITS - 1;
    // The exponent of two that a float with the lowest bit worth one has.
    const WHOLE: u64 = 1023 + FRACTION_BITS as u64;

    let bits = magnitude.to_bits();
    let digits = bits & ((1 << FRACTION_BITS) - 1) | 1 << FRACTION_BITS;
    let doublings = (bits >> FRACTION_BITS) - WHOLE;
    times_power(digits % divisor, 2, doublings, divisor)
}

/// The decimal that `magnitude`, a float below 2^53, prints as: digits and how many of them are
/// after the point. `None` for more than 15 digits or six places.
#[inline]
fn short_decimal(magnitude: f64) -> Option<(u64, i64)> {
    let mut power = 1.0;
    for places in 0..=6 {
        let digits = (magnitude * power + 0.5) as i64;
        if digits >= 1_000_000_000_000_000 {
            return None;
        }
        // The division rounds correctly, and no two decimals of up to 15 digits have one `f64`.
        if digits as f64 / power == magnitude {
            return Some((digits.unsigned_abs(), places));
        }
        power *= 10.0;
    }
    None
}

/// Whether `remainder * 10^shift` is a multiple of `mantissa`, for a `remainder` below it.
///
/// Once the shift covers the factors of two and five in the mantissa, the answer does not depend on
/// it, so a saturated shift gives the exact answer.
fn short_divides(mantissa: u64, remainder: u64, shift: u64) -> bool {
    times_power(remainder, 10, shift, mantissa) == 0
}

/// The remainder of `remainder * base^exponent`, for a `remainder` below `modulus`.
#[inline]
fn times_power(remainder: u64, base: u64, mut exponent: u64, modulus: u64) -> u64 {
    let modulus = u128::from(modulus);
    let mut remainder = u128::from(remainder);
    let mut base = u128::from(base);
    while exponent > 0 && remainder != 0 {
        if exponent & 1 == 1 {
            remainder = remainder * base % modulus;
        }
        base = base * base % modulus;
        exponent >>= 1;
    }
    remainder as u64
}

/// The digits of a decimal as an integer of any length to divide by.
#[derive(Clone, Debug, PartialEq)]
struct Modulus {
    /// Lowest first, shifted left by `shift` bits to have the highest bit set.
    limbs: Box<[u64]>,
    shift: u32,
    /// A power of ten with every factor of two and five that the integer has.
    tens: u128,
}

impl Modulus {
    fn new(decimal: &Decimal<'_>) -> Self {
        let mut limbs = Vec::new();
        for (scale, chunk) in decimal.chunks() {
            let carry = multiply_add(&mut limbs, scale, chunk);
            if carry > 0 {
                limbs.push(carry);
            }
        }
        let shift = limbs.last().map_or(0, |limb| limb.leading_zeros());
        multiply_add(&mut limbs, 1 << shift, 0);
        Self {
            limbs: limbs.into(),
            shift,
            // Each digit holds less than four factors of two and less than two of five.
            tens: decimal.count() as u128 * 4,
        }
    }

    /// Whether the digits of `value` times `10^shift` are a multiple.
    fn divides(&self, value: &Decimal<'_>, shift: u128) -> bool {
        let mut remainder = vec![0; self.limbs.len()];
        for (scale, chunk) in value.chunks() {
            self.push(&mut remainder, scale, chunk);
        }
        let mut shift = shift.min(self.tens) as u32;
        while shift > 0 {
            let step = shift.min(19);
            self.push(&mut remainder, 10_u64.pow(step), 0);
            shift -= step;
        }
        // The limbs hold the integer times `2^shift`, so the number they divide needs it too.
        self.push(&mut remainder, 1 << self.shift, 0);
        remainder.iter().all(|limb| *limb == 0)
    }

    /// Replaces `remainder` with the remainder of `remainder * scale + digits`, for `digits`
    /// below `scale`.
    fn push(&self, remainder: &mut [u64], scale: u64, digits: u64) {
        let mut carry = multiply_add(remainder, scale, digits);
        // The two highest limbs over the highest one of the divisor give the quotient, or up to
        // two more, because the divisor has its highest bit set.
        let last = self.limbs.len() - 1;
        let highest = u128::from(carry) << 64 | u128::from(remainder[last]);
        let quotient = highest / u128::from(self.limbs[last]);
        let mut product = 0;
        for (limb, divisor) in remainder.iter_mut().zip(&*self.limbs) {
            product += u128::from(*divisor) * quotient;
            let (difference, borrow) = limb.overflowing_sub(product as u64);
            *limb = difference;
            product = (product >> 64) + u128::from(borrow);
        }
        while carry != product as u64 {
            let mut sum = 0;
            for (limb, divisor) in remainder.iter_mut().zip(&*self.limbs) {
                sum += u128::from(*limb) + u128::from(*divisor);
                *limb = sum as u64;
                sum >>= 64;
            }
            carry += sum as u64;
        }
    }
}

/// Replaces `limbs` with `limbs * scale + digits` and returns the limb it carries over.
fn multiply_add(limbs: &mut [u64], scale: u64, digits: u64) -> u64 {
    let mut carry = u128::from(digits);
    for limb in limbs {
        carry += u128::from(*limb) * u128::from(scale);
        *limb = carry as u64;
        carry >>= 64;
    }
    carry as u64
}
