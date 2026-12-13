//! Smile models selectable by volatility-surface and volatility-cube configurations.

use serde::{Deserialize, Serialize};

use crate::utils::errors::{QSError, Result};

/// How a configured volatility market turns its quotes into a smile.
///
/// In JSON, `"Interpolated"` (the default) or
/// `{"Sabr": {"beta": 0.5, "shift": 0.0}}`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum SmileModel {
    /// Interpolates quoted volatilities across expiry, tenor and strike.
    #[default]
    Interpolated,
    /// Evaluates a SABR smile at each node from an ATM volatility, `ρ` and `ν`.
    Sabr(SabrSmileConfiguration),
}

/// Fixed SABR inputs shared by every node of a volatility market.
///
/// `beta` is the CEV exponent in `[0, 1]`: `0` gives a normal backbone and
/// `1` a lognormal one. `shift` is added to forwards and strikes (shifted
/// SABR), in rate or price units, and defaults to zero.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SabrSmileConfiguration {
    beta: f64,
    #[serde(default)]
    shift: f64,
}

impl SabrSmileConfiguration {
    /// Creates an unshifted SABR configuration.
    ///
    /// # Errors
    /// Returns an error unless `beta` lies in `[0, 1]`.
    pub fn new(beta: f64) -> Result<Self> {
        let configuration = Self { beta, shift: 0.0 };
        configuration.validate()?;
        Ok(configuration)
    }

    /// Sets the displacement added to forwards and strikes.
    ///
    /// # Errors
    /// Returns an error when the shift is not finite.
    pub fn with_shift(mut self, shift: f64) -> Result<Self> {
        self.shift = shift;
        self.validate()?;
        Ok(self)
    }

    /// Returns the CEV exponent `β`.
    #[must_use]
    pub const fn beta(&self) -> f64 {
        self.beta
    }

    /// Returns the displacement added to forwards and strikes.
    #[must_use]
    pub const fn shift(&self) -> f64 {
        self.shift
    }

    /// Checks `β ∈ [0, 1]` and a finite shift.
    ///
    /// # Errors
    /// Returns an error describing the invalid input.
    pub fn validate(&self) -> Result<()> {
        if !self.beta.is_finite() || !(0.0..=1.0).contains(&self.beta) {
            return Err(QSError::InvalidValueErr(format!(
                "SABR beta must lie in [0, 1], got {}",
                self.beta
            )));
        }
        if !self.shift.is_finite() {
            return Err(QSError::InvalidValueErr(format!(
                "SABR shift must be finite, got {}",
                self.shift
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{SabrSmileConfiguration, SmileModel};

    #[test]
    fn json_forms_round_trip_with_default_shift() -> Result<(), serde_json::Error> {
        let interpolated: SmileModel = serde_json::from_str("\"Interpolated\"")?;
        assert_eq!(interpolated, SmileModel::Interpolated);
        let sabr: SmileModel = serde_json::from_str(r#"{"Sabr": {"beta": 0.5}}"#)?;
        let SmileModel::Sabr(configuration) = sabr else {
            panic!("expected a SABR smile model");
        };
        assert_eq!(configuration.beta(), 0.5);
        assert_eq!(configuration.shift(), 0.0);
        assert!(
            serde_json::from_str::<SmileModel>(r#"{"Sabr": {"beta": 0.5, "alpha": 1}}"#).is_err()
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_beta_and_shift() {
        assert!(SabrSmileConfiguration::new(1.1).is_err());
        assert!(SabrSmileConfiguration::new(f64::NAN).is_err());
        assert!(SabrSmileConfiguration::new(0.5)
            .and_then(|configuration| configuration.with_shift(f64::INFINITY))
            .is_err());
    }
}
