//! Strike coordinates and quoting conventions shared by volatility surfaces and cubes.

use std::{cmp::Ordering, hash::Hash};

use serde::{Deserialize, Serialize};

use crate::utils::errors::QSError;

/// Strike of an option or coordinate of a volatility quote.
///
/// [`Strike::resolve`] adds a relative offset to the supplied forward. For a
/// 4% forward, `Relative(0.01)` adds 100 basis points and gives a 5% strike.
///
/// The Black and Hull-White caplet and floorlet pricers interpret the same
/// `0.01` as 1% of the projected rate or observed fixing. They set the
/// strike to `rate * (1 + 0.01)`, giving 4.04% when the rate is 4%. Caps and
/// floors apply this convention to each coupon.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Strike {
    /// A fixed absolute strike rate or price.
    Absolute(f64),
    /// At the money, with strike equal to the reference rate or price.
    #[serde(rename = "Atm", alias = "ATM")]
    ATM,
    /// Additive offset for [`Strike::resolve`], or a proportional change
    /// for the rate-option pricers described above.
    Relative(f64),
}

impl Strike {
    /// Adds relative offsets in the same units as the forward rate or price.
    ///
    /// For example, a 25 bp rate offset is `0.0025` in decimal units.
    ///
    /// ```
    /// use quantsupport::prelude::*;
    ///
    /// let forward = 0.04;
    /// assert_eq!(Strike::Absolute(0.03).resolve(forward), 0.03);
    /// assert_eq!(Strike::ATM.resolve(forward), forward);
    /// assert!((Strike::Relative(0.0025).resolve(forward) - 0.0425).abs() < 1e-12);
    /// ```
    #[must_use]
    pub fn resolve(self, forward_rate: f64) -> f64 {
        match self {
            Self::Absolute(k) => k,
            Self::ATM => forward_rate,
            Self::Relative(spread) => forward_rate + spread,
        }
    }
}

impl std::str::FromStr for Strike {
    type Err = QSError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "absolute" => Ok(Self::Absolute(0.0)),
            "atm" => Ok(Self::ATM),
            "relative" => Ok(Self::Relative(0.0)),
            _ => Err(QSError::InvalidValueErr(format!(
                "Unknown strike type: {s}"
            ))),
        }
    }
}

/// Quoting convention for annualized implied volatility.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolatilityType {
    /// Annualized decimal lognormal volatility, e.g. `0.20` for 20%.
    Black,
    /// Absolute rate or price units per square-root year, e.g. `0.01` for 100 bp/√year.
    Normal,
}

impl std::str::FromStr for VolatilityType {
    type Err = QSError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "black" => Ok(Self::Black),
            "normal" => Ok(Self::Normal),
            _ => Err(QSError::InvalidValueErr(format!(
                "Unknown volatility type: {s}"
            ))),
        }
    }
}

/// Smile axis used in volatility surfaces/cubes.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmileType {
    /// Strike axis point.
    Strike,
    /// Delta axis point.
    Delta,
    /// Log-moneyness axis point.
    LogMoneyness,
}

/// Key wrapper around `f64` for map/set usage with total ordering.
#[derive(Clone, Debug, PartialEq)]
pub struct F64Key(f64);

impl F64Key {
    /// Creates a new floating key.
    #[must_use]
    pub const fn new(value: f64) -> Self {
        Self(value)
    }

    /// Returns the wrapped value.
    #[must_use]
    pub const fn value(&self) -> f64 {
        self.0
    }

    /// Returns the bit representation used for hashing.
    #[must_use]
    pub const fn to_key(&self) -> u64 {
        self.0.to_bits()
    }
}

impl Eq for F64Key {}

impl PartialOrd for F64Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for F64Key {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl Hash for F64Key {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.to_key().hash(state);
    }
}
