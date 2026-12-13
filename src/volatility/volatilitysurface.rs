use crate::{
    ad::scalar::Scalar,
    indices::marketindex::MarketIndex,
    time::{date::Date, enums::TimeUnit, period::Period},
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::{SmileType, VolatilityType},
};

/// Trait for volatility surfaces parameterized by numeric type.
pub trait VolatilitySurface<T: Scalar> {
    /// Returns the volatility for a given expiry and key (e.g., strike, delta, log-moneyness).
    ///
    /// ## Errors
    /// Returns an error if the volatility cannot be computed for the given period and key.
    fn volatility_from_date(&self, expiry: Date, key: f64) -> Result<T> {
        self.volatility_from_period(expiry_period(self.reference_date(), expiry)?, key)
    }

    /// Returns the volatility for a given time to expiry and key (e.g., strike, delta, log-moneyness).
    ///
    /// ## Errors
    /// Returns an error if the volatility cannot be computed for the given period and key.
    fn volatility_from_period(&self, expirty: Period, key: f64) -> Result<T>;

    /// Returns the volatility at an absolute strike for an underlying whose
    /// forward is `forward` at `expiry`.
    ///
    /// Model smiles such as SABR need the forward to evaluate a strike.
    /// Pricers call this method with the forward they compute, so the value
    /// keeps its forward dependence. The default ignores the forward and
    /// queries [`Self::volatility_from_date`] with `key`.
    ///
    /// ## Errors
    /// Returns an error if the volatility cannot be computed at the given point.
    fn volatility_with_forward(&self, expiry: Date, key: f64, forward: T) -> Result<T> {
        self.volatility_with_forward_from_period(
            expiry_period(self.reference_date(), expiry)?,
            key,
            forward,
        )
    }

    /// Period-based form of [`Self::volatility_with_forward`].
    ///
    /// ## Errors
    /// Returns an error if the volatility cannot be computed at the given point.
    fn volatility_with_forward_from_period(
        &self,
        expiry: Period,
        key: f64,
        forward: T,
    ) -> Result<T> {
        let _ = forward;
        self.volatility_from_period(expiry, key)
    }

    /// Returns the displacement that a Black volatility from this surface
    /// assumes on forwards and strikes; zero for an unshifted market.
    #[must_use]
    fn volatility_shift(&self) -> f64 {
        0.0
    }

    /// Returns the volatility type (e.g., Black, Normal).
    #[must_use]
    fn volatility_type(&self) -> VolatilityType;

    /// Returns the market index associated with the volatility surface.
    #[must_use]
    fn market_index(&self) -> &MarketIndex;

    /// Returns the reference date of the volatility surface.
    #[must_use]
    fn reference_date(&self) -> Date;

    /// Returns the smile axis convention used by the surface.
    #[must_use]
    fn smile_type(&self) -> SmileType;

    /// Returns the option-instrument identifiers available to model
    /// calibration, when present.
    ///
    /// [`ModelCalibrationConfiguration`](crate::volatility::modelcalibration::ModelCalibrationConfiguration)
    /// parses these identifiers to obtain expiry, tenor, and strike metadata
    /// for `calibration_basket` selection. [`Pillars`](crate::core::pillars::Pillars)
    /// exposes the differentiable values whose adjoints appear in sensitivity
    /// reports. An interpolated grid commonly uses source quote volatilities
    /// as its pillars. A custom implementation can retain source option
    /// identifiers here while exposing a different set of differentiable
    /// values through `Pillars`.
    #[must_use]
    fn calibration_instrument_ids(&self) -> Option<Vec<String>> {
        None
    }
}

/// Converts an expiry date into a period of calendar days from `reference_date`.
fn expiry_period(reference_date: Date, expiry: Date) -> Result<Period> {
    let days = i32::try_from(expiry - reference_date)
        .map_err(|_| QSError::InvalidValueErr("Unable to transform days into i32.".into()))?;
    Ok(Period::new(days, TimeUnit::Days))
}
