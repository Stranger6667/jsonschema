//! A positive `multipleOf` divisor over the `number` domain.
use std::cmp::Ordering;

use jsonschema_value::numeric_check::{divisor_kind, satisfies_multiple_of, DivisorKind};
use num_bigint::{BigInt, BigUint, Sign};
use num_integer::Integer;
use num_traits::{FromPrimitive, One, Signed, Zero};
use serde_json::Number;

use super::{normalized_number, BoundInteger};

/// A divisor kept in the text the validator will read, so membership matches it exactly. The
/// exact rational alongside it is what that text denotes, and is absent when no rational this
/// build can hold round-trips to that text - membership stands either way, only arithmetic needs
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct BoundRational {
    limit: Number,
    value: Option<Rational>,
}

/// An exact rational in lowest terms, with the sign on the numerator.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Rational {
    numerator: BigInt,
    denominator: BigUint,
}

impl Rational {
    fn new(numerator: BigInt, denominator: BigUint) -> Self {
        let common = numerator.magnitude().gcd(&denominator);
        if common.is_one() {
            return Self {
                numerator,
                denominator,
            };
        }
        Self {
            numerator: numerator / BigInt::from(common.clone()),
            denominator: denominator / common,
        }
    }

    fn whole(numerator: BigInt) -> Self {
        Self {
            numerator,
            denominator: BigUint::one(),
        }
    }

    /// The number a JSON number literal writes, `None` for anything else.
    fn parse_decimal(text: &str) -> Option<Self> {
        let (mantissa, exponent) = match text.find(['e', 'E']) {
            Some(position) => (&text[..position], text[position + 1..].parse::<i32>().ok()?),
            None => (text, 0),
        };
        let (negative, mantissa) = match mantissa.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, mantissa),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits = BigUint::parse_bytes(format!("{whole}{fraction}").as_bytes(), 10)?;
        let exponent = exponent.checked_sub(i32::try_from(fraction.len()).ok()?)?;
        let ten = BigUint::from(10_u8);
        let (numerator, denominator) = if exponent >= 0 {
            (digits * ten.pow(exponent.unsigned_abs()), BigUint::one())
        } else {
            (digits, ten.pow(exponent.unsigned_abs()))
        };
        let sign = if negative { Sign::Minus } else { Sign::Plus };
        Some(Self::new(
            BigInt::from_biguint(sign, numerator),
            denominator,
        ))
    }

    #[cfg(feature = "arbitrary-precision")]
    fn of_fraction(value: &fraction::BigFraction) -> Option<Self> {
        let sign = if value.is_sign_negative() {
            Sign::Minus
        } else {
            Sign::Plus
        };
        let numerator = BigInt::from_biguint(sign, value.numer()?.clone());
        Some(Self::new(numerator, value.denom()?.clone()))
    }

    fn is_one(&self) -> bool {
        self.numerator.is_one() && self.denominator.is_one()
    }

    fn is_negative(&self) -> bool {
        self.numerator.is_negative()
    }
}

impl PartialOrd for Rational {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Rational {
    fn cmp(&self, other: &Self) -> Ordering {
        // Denominators are positive, so cross-multiplying keeps the order.
        (&self.numerator * BigInt::from(other.denominator.clone()))
            .cmp(&(&other.numerator * BigInt::from(self.denominator.clone())))
    }
}

/// What a divisor becomes over the integers.
enum IntegerDivisor {
    /// Every integer is a multiple, so the divisor constrains nothing.
    EveryInteger,
    Exact(BoundInteger),
    /// The integer form would take different arithmetic than the divisor as written.
    Unfaithful,
}

impl BoundRational {
    /// `None` only when the divisor has no `f64` at all, which is where the validator drops the
    /// keyword. The rational is kept when it round-trips to the divisor's text, which is what lets
    /// the exact arithmetic below stand in for the text.
    pub(crate) fn new(limit: &Number) -> Option<Self> {
        let limit = normalized_number(limit);
        limit.as_f64()?;
        let value = denoted(&limit);
        Some(Self { limit, value })
    }

    /// The rational the divisor denotes, when this build holds it.
    fn exact_value(&self) -> Option<&Rational> {
        self.value.as_ref()
    }

    pub(crate) fn to_number(&self) -> Number {
        self.limit.clone()
    }

    /// Whether every multiple of the divisor is whole, however the validator reads it.
    pub(crate) fn accepts_only_whole(&self) -> bool {
        matches!(self.kind(), DivisorKind::Whole | DivisorKind::WholeLossy)
    }

    fn kind(&self) -> DivisorKind {
        divisor_kind(&self.limit)
    }

    /// Whether `value` is a multiple, as the validator decides it.
    pub(crate) fn divides(&self, value: &Number) -> bool {
        satisfies_multiple_of(&self.limit, value)
    }

    /// Whether every multiple of `other` is also a multiple of this divisor. Only meaningful for
    /// divisors taking the same arithmetic, which callers check.
    pub(crate) fn divides_divisor(&self, other: &Self) -> bool {
        // A divisor divides itself however the validator reads it, so equal texts need no
        // rational, which a divisor no `f64` round-trips to lacks.
        if self == other {
            return true;
        }
        let (Some(mine), Some(theirs)) = (self.exact_value(), other.exact_value()) else {
            return false;
        };
        // `theirs / mine` is whole when `mine`'s numerator times `theirs`' denominator divides
        // `theirs`' numerator times `mine`'s denominator.
        let dividend = theirs.numerator.magnitude() * &mine.denominator;
        let divisor = mine.numerator.magnitude() * &theirs.denominator;
        (dividend % divisor).is_zero()
    }

    /// Whether one divisor may stand in for the other. A whole divisor within `f64` keeps integer
    /// modulo in both builds while a fractional one goes through rational division, so unlike kinds
    /// disagree on instances past that precision even under arbitrary precision.
    #[cfg_attr(feature = "arbitrary-precision", allow(clippy::unused_self))]
    pub(crate) fn shares_arithmetic(&self, other: &Self) -> bool {
        #[cfg(feature = "arbitrary-precision")]
        {
            let _ = other;
            true
        }
        #[cfg(not(feature = "arbitrary-precision"))]
        {
            self.kind() == other.kind()
        }
    }

    /// The least common multiple of both divisors, or `None` when no divisor the validator reads
    /// the same way writes it.
    pub(crate) fn checked_lcm(&self, other: &Self) -> Option<Self> {
        // For reduced fractions `lcm(p/q, r/s)` is `lcm(p, r) / gcd(q, s)`.
        let (mine, theirs) = (self.exact_value()?, other.exact_value()?);
        let numerator = mine.numerator.lcm(&theirs.numerator);
        let denominator = mine.denominator.gcd(&theirs.denominator);
        let common = Rational::new(numerator, denominator);
        let combined = Self::new(&decimal(&common)?)?;
        // A text the validator reads as a different number cannot stand for the pair, and nor
        // can one it reads with different arithmetic.
        (combined.exact_value() == Some(&common)
            && combined.shares_arithmetic(self)
            && combined.shares_arithmetic(other))
        .then_some(combined)
    }

    /// Whether any multiple lies within the interval. An absent end always leaves room for one.
    pub(crate) fn accepts_between(
        &self,
        minimum: Option<&super::BoundNumber>,
        maximum: Option<&super::BoundNumber>,
    ) -> bool {
        let Some(step) = self.exact_value() else {
            return true;
        };
        // An end no rational this build round-trips to is not the end the validator compares
        // against, so the interval is left holding a multiple rather than called empty.
        let (Some(low), Some((maximum, high))) = (
            minimum.and_then(|bound| denoted(&bound.to_number())),
            maximum.and_then(|bound| Some((bound, denoted(&bound.to_number())?))),
        ) else {
            return true;
        };
        // The first multiple at or above the lower end. Snapping has already pulled an excluded
        // end onto the next multiple wherever it could, and where it could not this leaf is kept
        // rather than called empty.
        let Some(candidate) =
            step_index(&low, step, super::Round::Up).and_then(|index| grid_point(step, &index))
        else {
            return true;
        };
        if candidate > high {
            return false;
        }
        maximum.is_inclusive() || candidate < high
    }

    /// This divisor with the factors `other` already has removed, or `None` when nothing can go.
    /// Only factors `other` has at least as often may go, or the pair would constrain less.
    /// e.g.  6 beside 2^52  =>  3      (the twos are already there)
    ///       4 beside 6     =>  None   (6 has one two, 4 needs both)
    pub(crate) fn without_factors_of(&self, other: &Self) -> Option<Self> {
        let (mine, theirs) = (self.whole()?, other.whole()?);
        // The largest divisor of `mine` built only from primes `theirs` has.
        let (mut shared, mut rest) = (BigUint::one(), mine.clone());
        loop {
            let common = rest.gcd(theirs);
            if common.is_one() {
                break;
            }
            shared *= &common;
            rest /= &common;
        }
        if shared.is_one() || !(theirs % &shared).is_zero() {
            return None;
        }
        Self::new(&decimal(&Rational::whole(BigInt::from(rest)))?)
            .filter(|stripped| stripped.exact_value().is_some())
    }

    /// The divisor as a whole number, when it is one.
    fn whole(&self) -> Option<&BigUint> {
        let value = self.exact_value()?;
        value
            .denominator
            .is_one()
            .then(|| value.numerator.magnitude())
    }

    /// The first multiple at or past `bound` in `direction`, as a bound including it. `None` when
    /// no decimal writes that multiple.
    pub(crate) fn multiple_beyond(
        &self,
        bound: &super::BoundNumber,
        direction: super::Round,
    ) -> Option<super::BoundNumber> {
        let step = self.exact_value()?;
        let limit = denoted(&bound.to_number())?;
        let mut index = step_index(&limit, step, direction)?;
        let mut candidate = grid_point(step, &index)?;
        // An end the interval excludes cannot keep a multiple sitting on it. One step along the grid
        // is one off the index, which keeps the move clear of rational addition.
        if !bound.is_inclusive() && candidate == limit {
            index = match direction {
                super::Round::Up => index + 1_u8,
                super::Round::Down => index - 1_u8,
            };
            candidate = grid_point(step, &index)?;
        }
        let snapped = decimal(&candidate)?;
        // A text the validator reads as a different number would move the end, not pin it.
        (exact(&snapped).as_ref() == Some(&candidate))
            .then(|| super::BoundNumber::new(&snapped, true))
    }

    /// Whether the divisor is `1`, which accepts exactly the integers.
    pub(crate) fn is_identity(&self) -> bool {
        self.exact_value().is_some_and(Rational::is_one)
    }

    /// Whether every whole value is a multiple, which leaves the divisor no work on the integers.
    pub(crate) fn divides_every_integer(&self) -> bool {
        matches!(self.integer_divisor(), IntegerDivisor::EveryInteger)
    }

    /// The divisor as exact integer arithmetic reads it, when that matches the validator.
    pub(crate) fn exact_integer(&self) -> Option<BoundInteger> {
        match self.integer_divisor() {
            IntegerDivisor::Exact(divisor) => Some(divisor),
            IntegerDivisor::EveryInteger | IntegerDivisor::Unfaithful => None,
        }
    }

    /// What this divisor becomes over the integers. A whole divisor keeps its own arithmetic; a
    /// fractional one only simplifies when every integer already qualifies, since the numerator
    /// would otherwise move it onto integer modulo.
    fn integer_divisor(&self) -> IntegerDivisor {
        let Some(numerator) = self
            .exact_value()
            .and_then(|value| value.numerator.to_string().parse().ok())
            .and_then(|numerator: Number| BoundInteger::from_number(&numerator))
        else {
            return IntegerDivisor::Unfaithful;
        };
        if numerator.is_one() {
            return IntegerDivisor::EveryInteger;
        }
        // Integer progressions are reasoned about exactly, which past `f64` precision is not how
        // the validator reads the divisor.
        match self.kind() {
            DivisorKind::Whole if numerator.is_exact_in_f64() => IntegerDivisor::Exact(numerator),
            DivisorKind::Whole | DivisorKind::WholeLossy | DivisorKind::Fractional => {
                IntegerDivisor::Unfaithful
            }
        }
    }
}

impl PartialOrd for BoundRational {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BoundRational {
    fn cmp(&self, other: &Self) -> Ordering {
        // A divisor with no rational still needs a place in the order, and its text is all
        // there is to sort it by.
        self.value
            .cmp(&other.value)
            .then_with(|| self.limit.to_string().cmp(&other.limit.to_string()))
    }
}

/// How many whole steps of `divisor` reach `bound`, rounded as `direction` says. Rational division
/// would reduce the quotient before it is rounded away, and reduction walks the whole numerator.
fn step_index(bound: &Rational, divisor: &Rational, direction: super::Round) -> Option<BigInt> {
    let numerator = &bound.numerator * BigInt::from(divisor.denominator.clone());
    let denominator = BigInt::from(&bound.denominator * divisor.numerator.magnitude());
    Some(match direction {
        super::Round::Up => numerator.div_ceil(&denominator),
        super::Round::Down => numerator.div_floor(&denominator),
    })
}

/// `divisor * index`, already in lowest terms. A reduced divisor leaves the index as the only thing
/// its denominator can share a factor with, and taking the index modulo that denominator first keeps
/// the common factor off the numerator, which is the part that grows.
fn grid_point(divisor: &Rational, index: &BigInt) -> Option<Rational> {
    let (divisor_numerator, divisor_denominator) =
        (divisor.numerator.magnitude(), &divisor.denominator);
    let magnitude = index.magnitude();
    let common = (magnitude % divisor_denominator).gcd(divisor_denominator);
    let numerator = divisor_numerator * (magnitude / &common);
    let denominator = divisor_denominator / &common;
    debug_assert!(
        (&numerator % &denominator).gcd(&denominator).is_one(),
        "a reduced divisor times a whole step is already in lowest terms"
    );
    let sign = if index.is_negative() {
        Sign::Minus
    } else {
        Sign::Plus
    };
    Some(Rational {
        numerator: BigInt::from_biguint(sign, numerator),
        denominator,
    })
}

/// The rational a JSON number denotes, when this build reads one that round-trips to its text.
/// Exact arithmetic may only stand in for a text it reproduces: past `f64` precision `exact`
/// rounds, and the rounded value is not what the validator compares against.
fn denoted(number: &Number) -> Option<Rational> {
    exact(number).filter(|value| decimal(value).as_ref() == Some(number))
}

/// The rational this build reads a JSON number as, which past `f64` precision is a rounded one:
/// a whole `f64` is the integer it holds, and a fractional one the decimal it prints as.
fn exact(number: &Number) -> Option<Rational> {
    #[cfg(feature = "arbitrary-precision")]
    {
        if let Some(value) = jsonschema_value::numeric::bignum::try_parse_bigint(number) {
            return Some(Rational::whole(value));
        }
        if let Some(value) = jsonschema_value::numeric::bignum::try_parse_bigfraction(number) {
            return Rational::of_fraction(&value);
        }
    }
    let value = number.as_f64().filter(|value| value.is_finite())?;
    if value.fract() == 0.0 {
        return BigInt::from_f64(value).map(Rational::whole);
    }
    Rational::parse_decimal(&format!("{value:e}"))
}

/// `value` written as a decimal JSON number, or `None` when no finite decimal writes it.
fn decimal(value: &Rational) -> Option<Number> {
    let (numerator, denominator) = (value.numerator.magnitude(), &value.denominator);
    // Scaling by ten clears one factor of two and one of five, so a finite decimal exists exactly
    // when those are the denominator's only prime factors, and the wider power decides how many
    // places it takes.
    let (mut rest, mut twos, mut fives) = (denominator.clone(), 0_u32, 0_u32);
    let (two, five) = (BigUint::from(2_u8), BigUint::from(5_u8));
    while (&rest % &two).is_zero() {
        rest /= &two;
        twos += 1;
    }
    while (&rest % &five).is_zero() {
        rest /= &five;
        fives += 1;
    }
    if !rest.is_one() {
        return None;
    }
    let places = twos.max(fives);
    decimal_text(numerator, denominator, places, value.is_negative())
        .parse()
        .ok()
}

/// `numerator / denominator` written with `places` digits after the point, scaled to a whole
/// number so the digits come from one conversion.
fn decimal_text(numerator: &BigUint, denominator: &BigUint, places: u32, negative: bool) -> String {
    let scale = BigUint::from(10_u8).pow(places);
    debug_assert!(
        (&scale % denominator).is_zero(),
        "ten to the places is a multiple of the denominator"
    );
    let digits = (numerator * (scale / denominator)).to_string();
    let places = places as usize;
    let mut text = String::with_capacity(digits.len() + places + 3);
    if negative {
        text.push('-');
    }
    if places == 0 {
        text.push_str(&digits);
        return text;
    }
    if let Some(width) = digits.len().checked_sub(places).filter(|whole| *whole > 0) {
        let (whole, fraction) = digits.split_at(width);
        text.push_str(whole);
        text.push('.');
        text.push_str(fraction);
    } else {
        // Fewer digits than places, so there is no whole part and the rest pads the fraction out.
        text.push_str("0.");
        for _ in 0..places - digits.len() {
            text.push('0');
        }
        text.push_str(&digits);
    }
    text
}
