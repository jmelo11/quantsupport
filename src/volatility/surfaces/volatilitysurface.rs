//! Volatility queries by expiry date or period and smile coordinate.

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
        let today = self.reference_date();
        let days = expiry - today;
        let period = Period::new(
            i32::try_from(days).map_err(|_| {
                QSError::InvalidValueErr("Unable to transform days into i32.".into())
            })?,
            TimeUnit::Days,
        );
        self.volatility_from_period(period, key)
    }

    /// Returns the volatility for a given time to expiry and key (e.g., strike, delta, log-moneyness).
    ///
    /// ## Errors
    /// Returns an error if the volatility cannot be computed for the given period and key.
    fn volatility_from_period(&self, expiry: Period, key: f64) -> Result<T>;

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
    /// [`ModelCalibrationConfiguration`](crate::volatility::calibration::modelcalibration::ModelCalibrationConfiguration)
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
