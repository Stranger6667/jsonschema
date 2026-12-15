//! A non-negative count bound on a string, array, or object size.
#[cfg(feature = "arbitrary-precision")]
use num_bigint::BigInt;

/// Counts that fit `u64` stay inline, so bounds stay small and copy without allocating.
#[cfg(feature = "arbitrary-precision")]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum InnerCardinality {
    // Declared first: every count here is below every `Large` one, which the derived order needs.
    Small(u64),
    /// Only counts past `u64::MAX`.
    Large(Box<BigInt>),
}

#[cfg(feature = "arbitrary-precision")]
impl Default for InnerCardinality {
    fn default() -> Self {
        Self::Small(0)
    }
}

#[cfg(feature = "arbitrary-precision")]
impl InnerCardinality {
    fn from_big(value: BigInt) -> Self {
        match num_traits::ToPrimitive::to_u64(&value) {
            Some(small) => Self::Small(small),
            None => Self::Large(Box::new(value)),
        }
    }

    fn to_big(&self) -> BigInt {
        match self {
            Self::Small(value) => BigInt::from(*value),
            Self::Large(value) => (**value).clone(),
        }
    }
}

#[cfg(not(feature = "arbitrary-precision"))]
type InnerCardinality = u64;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub(crate) struct BoundCardinality(InnerCardinality);

impl BoundCardinality {
    /// This count as an exact JSON number.
    pub(crate) fn to_number(&self) -> serde_json::Number {
        #[cfg(not(feature = "arbitrary-precision"))]
        {
            serde_json::Number::from(self.0)
        }
        #[cfg(feature = "arbitrary-precision")]
        {
            match &self.0 {
                InnerCardinality::Small(value) => serde_json::Number::from(*value),
                InnerCardinality::Large(value) => value
                    .to_string()
                    .parse()
                    .expect("an integer is a JSON number"),
            }
        }
    }

    /// This count as a length, or `None` past what a machine can hold.
    pub(crate) fn to_usize(&self) -> Option<usize> {
        usize::try_from(self.to_number().as_u64()?).ok()
    }

    /// A non-negative integer count from a JSON number; `None` past `u64` in the default build.
    pub(crate) fn from_number(number: &serde_json::Number) -> Option<Self> {
        #[cfg(not(feature = "arbitrary-precision"))]
        {
            number
                .as_u64()
                .or_else(|| crate::canonical::json::integer_valued_u64(number.as_f64()?))
                .map(Self)
        }
        #[cfg(feature = "arbitrary-precision")]
        {
            let text = number.as_str();
            let canonical = crate::canonical::json::canonical_number(text);
            let integer = canonical.as_deref().unwrap_or(text);
            if integer.bytes().all(|byte| byte.is_ascii_digit()) {
                integer
                    .parse::<BigInt>()
                    .ok()
                    .map(|value| Self(InnerCardinality::from_big(value)))
            } else {
                None
            }
        }
    }

    /// The count one below, when one exists.
    pub(crate) fn checked_decrement(self) -> Option<Self> {
        #[cfg(not(feature = "arbitrary-precision"))]
        {
            self.0.checked_sub(1).map(Self)
        }
        #[cfg(feature = "arbitrary-precision")]
        {
            match self.0 {
                InnerCardinality::Small(value) => value
                    .checked_sub(1)
                    .map(|value| Self(InnerCardinality::Small(value))),
                InnerCardinality::Large(value) => {
                    Some(Self(InnerCardinality::from_big(*value - 1)))
                }
            }
        }
    }

    /// The sum of two counts; `None` past the representable range in the default build.
    pub(crate) fn checked_add(self, other: &Self) -> Option<Self> {
        #[cfg(not(feature = "arbitrary-precision"))]
        {
            self.0.checked_add(other.0).map(Self)
        }
        #[cfg(feature = "arbitrary-precision")]
        {
            if let (InnerCardinality::Small(left), InnerCardinality::Small(right)) =
                (&self.0, &other.0)
            {
                if let Some(sum) = left.checked_add(*right) {
                    return Some(Self(InnerCardinality::Small(sum)));
                }
            }
            Some(Self(InnerCardinality::from_big(
                self.0.to_big() + other.0.to_big(),
            )))
        }
    }

    pub(crate) fn is_zero(&self) -> bool {
        #[cfg(not(feature = "arbitrary-precision"))]
        {
            self.0 == 0
        }
        #[cfg(feature = "arbitrary-precision")]
        {
            matches!(self.0, InnerCardinality::Small(0))
        }
    }
}

impl From<u64> for BoundCardinality {
    fn from(value: u64) -> Self {
        #[cfg(not(feature = "arbitrary-precision"))]
        {
            Self(value)
        }
        #[cfg(feature = "arbitrary-precision")]
        {
            Self(InnerCardinality::Small(value))
        }
    }
}

impl super::Discrete for BoundCardinality {
    fn checked_increment(self) -> Option<Self> {
        #[cfg(not(feature = "arbitrary-precision"))]
        {
            self.0.checked_add(1).map(Self)
        }
        #[cfg(feature = "arbitrary-precision")]
        {
            Some(Self(match self.0 {
                InnerCardinality::Small(value) => match value.checked_add(1) {
                    Some(next) => InnerCardinality::Small(next),
                    None => InnerCardinality::from_big(BigInt::from(value) + 1),
                },
                InnerCardinality::Large(value) => InnerCardinality::Large(Box::new(*value + 1)),
            }))
        }
    }
}
