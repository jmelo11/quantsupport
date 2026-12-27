//! The [currency pair](crate::indices::fxpair::FXPair) EUR/USD quotes US dollars per euro.
//!
//! EUR/USD and USD/EUR share a storage key, ordered alphabetically by ISO code.
//! [`FXPair::canonical`](crate::indices::fxpair::FXPair::canonical) also tells
//! the caller whether to invert the stored exchange rate.

use serde::{Deserialize, Serialize};
use std::fmt;

use crate::currencies::currency::Currency;
use crate::utils::errors::{QSError, Result};

/// A directed FX currency pair.
///
/// A numeric rate is quote-currency units per one base-currency unit:
/// EURUSD at `1.10` means 1 EUR = 1.10 USD. Pair orientation does not specify
/// whether a trade buys or sells either currency.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FXPair {
    base: Currency,
    quote: Currency,
}

impl FXPair {
    /// Creates a new [`FXPair`].
    ///
    /// # Errors
    /// Returns an error if `base` and `quote` are the same currency.
    pub fn new(base: Currency, quote: Currency) -> Result<Self> {
        if base == quote {
            return Err(QSError::InvalidValueErr(format!(
                "FxPair: base and quote must differ, got {base}/{quote}"
            )));
        }
        Ok(Self { base, quote })
    }

    /// Returns the base currency.
    #[must_use]
    pub const fn base(&self) -> Currency {
        self.base
    }

    /// Returns the quote currency.
    #[must_use]
    pub const fn quote(&self) -> Currency {
        self.quote
    }

    /// Returns the pair with base and quote swapped.
    #[must_use]
    pub const fn inverted(&self) -> Self {
        Self {
            base: self.quote,
            quote: self.base,
        }
    }

    /// Returns the canonical form of this pair and whether the original
    /// orientation is inverted with respect to it.
    ///
    /// Canonical ordering: the currency whose ISO code is lexicographically
    /// smaller becomes the base. If the pair is already in canonical order the
    /// second element is `false`; otherwise it is `true` (meaning the
    /// original pair is the inverse of the canonical pair).
    #[must_use]
    pub fn canonical(&self) -> (Self, bool) {
        if self.base.as_str() <= self.quote.as_str() {
            (*self, false)
        } else {
            (self.inverted(), true)
        }
    }

    /// Returns the canonical form of this pair, discarding the inversion flag.
    ///
    /// Useful as a parity-agnostic `HashMap` key: both EURUSD and USDEUR
    /// yield the same canonical key.
    #[must_use]
    pub fn canonical_key(&self) -> Self {
        self.canonical().0
    }
}

impl fmt::Display for FXPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.base, self.quote)
    }
}

impl std::str::FromStr for FXPair {
    type Err = QSError;

    /// Parses a 6-character ISO pair such as `"EURUSD"`.
    fn from_str(s: &str) -> Result<Self> {
        let s = s.trim();
        if s.len() != 6 {
            return Err(QSError::InvalidValueErr(format!(
                "FxPair: expected 6-character ISO pair, got \"{s}\""
            )));
        }
        let base: Currency = s[..3].parse()?;
        let quote: Currency = s[3..].parse()?;
        Self::new(base, quote)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_rejects_equal_currencies() {
        assert!(FXPair::new(Currency::EUR, Currency::EUR).is_err());
    }

    #[test]
    fn inverted_swaps_base_and_quote() -> crate::TestResult {
        let pair = FXPair::new(Currency::EUR, Currency::USD)?;
        let inv = pair.inverted();
        assert_eq!(inv.base(), Currency::USD);
        assert_eq!(inv.quote(), Currency::EUR);
        Ok(())
    }

    #[test]
    fn canonical_is_stable() -> crate::TestResult {
        let eurusd = FXPair::new(Currency::EUR, Currency::USD)?;
        let usdeur = FXPair::new(Currency::USD, Currency::EUR)?;

        let (c1, inv1) = eurusd.canonical();
        let (c2, inv2) = usdeur.canonical();

        assert_eq!(
            c1, c2,
            "canonical form must be the same for both orientations"
        );
        assert!(!inv1, "EURUSD should already be canonical (EUR < USD)");
        assert!(inv2, "USDEUR should be flagged as inverted");
        Ok(())
    }

    #[test]
    fn canonical_key_matches_for_both_orientations() -> crate::TestResult {
        let eurusd = FXPair::new(Currency::EUR, Currency::USD)?;
        let usdeur = eurusd.inverted();
        assert_eq!(eurusd.canonical_key(), usdeur.canonical_key());
        Ok(())
    }

    #[test]
    fn display_and_from_str_round_trip() -> crate::TestResult {
        let pair = FXPair::new(Currency::EUR, Currency::USD)?;
        let s = pair.to_string();
        assert_eq!(s, "EURUSD");
        let parsed: FXPair = s.parse()?;
        assert_eq!(parsed, pair);
        Ok(())
    }

    #[test]
    fn from_str_rejects_wrong_length() {
        assert!("EUR".parse::<FXPair>().is_err());
        assert!("EURUSDJPY".parse::<FXPair>().is_err());
    }
}
