//! First-order sensitivities by market pillar and aggregation of repeated labels.

use std::collections::HashMap;

use crate::utils::errors::{QSError, Result};

/// Labelled first-order derivatives of the reported value with respect to pillars.
///
/// A label identifies the risk variable exposed by the corresponding market
/// object, not necessarily a rate or a quoted calibration instrument. Exposures
/// are raw derivatives per unit of that variable, in value units per pillar
/// unit; they are not automatically DV01 or one-percent vega.
/// For a decimal-rate pillar, `exposure * 1e-4` estimates the value change for
/// a positive one-basis-point move. Other quote types require their own scaling.
///
/// Supply one derivative per label in the same order. Equal and opposite
/// contributions cancel, leaving the label in the report with zero exposure.
///
/// ```
/// use quantsupport::prelude::*;
///
/// let portfolio = SensitivityMap::default()
///     .with_instrument_keys(&["SOFR_5Y".into(), "SOFR_5Y".into()])
///     .with_exposure(&[12_500.0, -12_500.0])
///     .aggregate()?;
/// assert_eq!(portfolio.instrument_keys(), &["SOFR_5Y"]);
/// assert_eq!(portfolio.exposure(), &[0.0]);
/// # Ok::<(), QSError>(())
/// ```
#[derive(Default, Debug)]
pub struct SensitivityMap {
    instrument_key: Vec<String>,
    exposure: Vec<f64>,
}

impl SensitivityMap {
    /// Returns instrument keys.
    #[must_use]
    pub fn instrument_keys(&self) -> &[String] {
        &self.instrument_key
    }

    /// Returns raw derivatives aligned with [`Self::instrument_keys`].
    #[must_use]
    pub fn exposure(&self) -> &[f64] {
        &self.exposure
    }

    /// Sets the instrument keys for this sensitivity map.
    #[must_use]
    pub fn with_instrument_keys(mut self, instrument_keys: &[String]) -> Self {
        instrument_keys.clone_into(&mut self.instrument_key);
        self
    }

    /// Sets the exposure values for this sensitivity map.
    #[must_use]
    pub fn with_exposure(mut self, exposure: &[f64]) -> Self {
        exposure.clone_into(&mut self.exposure);
        self
    }

    /// Aggregates duplicate keys by summing their exposures.
    ///
    /// A quote can affect value directly through the discount curve and
    /// indirectly through a forward curve calibrated using that discount
    /// curve. The result combines both contributions and keeps labels in
    /// the order in which they first appeared.
    ///
    /// # Errors
    /// Returns an error if the number of risk labels differs from the number of sensitivities.
    pub fn aggregate(self) -> Result<Self> {
        if self.instrument_key.len() != self.exposure.len() {
            return Err(QSError::InvalidValueErr(format!(
                "{} risk labels for {} exposures",
                self.instrument_key.len(),
                self.exposure.len()
            )));
        }
        let mut order: Vec<String> = Vec::new();
        let mut sums: HashMap<String, f64> = HashMap::new();

        for (key, exp) in self.instrument_key.iter().zip(self.exposure.iter()) {
            if !sums.contains_key(key) {
                order.push(key.clone());
            }
            *sums.entry(key.clone()).or_insert(0.0) += exp;
        }

        let exposure: Vec<f64> = order.iter().map(|k| sums[k]).collect();
        Ok(Self {
            instrument_key: order,
            exposure,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::SensitivityMap;
    use crate::utils::errors::Result;

    #[test]
    fn aggregation_rejects_mismatched_lengths_and_retains_zero_net_sensitivities() -> Result<()> {
        let map = |values: &[f64]| {
            SensitivityMap::default()
                .with_instrument_keys(&["B".into(), "A".into(), "B".into()])
                .with_exposure(values)
                .aggregate()
        };
        assert!(map(&[1.0, 2.0]).is_err());
        assert!(map(&[1.0, 2.0, 3.0, 4.0]).is_err());
        assert_eq!(
            SensitivityMap::default().aggregate()?.exposure(),
            [] as [f64; 0]
        );
        let risk = map(&[1.0, 2.0, -1.0])?;
        assert_eq!(risk.instrument_keys(), ["B", "A"]);
        assert_eq!(risk.exposure(), [0.0, 2.0]);
        Ok(())
    }
}
