//! Queries for volatility by option expiry, underlying tenor and smile coordinate.

use crate::{
    ad::scalar::Scalar,
    indices::marketindex::MarketIndex,
    time::{date::Date, enums::TimeUnit, period::Period},
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::{SmileType, VolatilityType},
};

/// Trait for volatility cubes parameterized by numeric type.
pub trait VolatilityCube<T: Scalar> {
    /// Returns volatility for an expiry date, underlying tenor and smile coordinate.
    ///
    /// ## Errors
    /// Returns an error if the volatility cannot be computed for the given period and key.
    fn volatility_from_date(&self, expiry: Date, maturity: Period, key: f64) -> Result<T> {
        let today = self.reference_date();
        let days = expiry - today;
        let period = Period::new(
            i32::try_from(days).map_err(|_| {
                QSError::InvalidValueErr("Unable to transform days into i32.".into())
            })?,
            TimeUnit::Days,
        );
        self.volatility_from_period(period, maturity, key)
    }

    /// Returns volatility for a time to expiry, underlying tenor and smile coordinate.
    ///
    /// ## Errors
    /// Returns an error if the volatility cannot be computed for the given period and key.
    fn volatility_from_period(&self, expiry: Period, maturity: Period, key: f64) -> Result<T>;

    /// Returns the volatility type (e.g., Black, Normal).
    #[must_use]
    fn volatility_type(&self) -> VolatilityType;

    /// Returns the market index associated with the volatility cube.
    #[must_use]
    fn market_index(&self) -> &MarketIndex;

    /// Returns the reference date of the volatility cube.
    #[must_use]
    fn reference_date(&self) -> Date;

    /// Returns the smile axis convention used by the cube.
    #[must_use]
    fn smile_type(&self) -> SmileType;

    /// Returns the option-instrument identifiers available to model
    /// calibration, when present.
    ///
    /// [`ModelCalibrationConfiguration`](crate::volatility::calibration::modelcalibration::ModelCalibrationConfiguration)
    /// parses these identifiers to obtain expiry, tenor, and strike metadata
    /// for `calibration_basket` selection. [`Pillars`](crate::core::pillars::Pillars)
    /// exposes the differentiable values whose adjoints appear in sensitivity
    /// reports. An interpolated cube commonly uses source quote volatilities
    /// as its pillars. A parametrised cube can retain the source option
    /// identifiers here while exposing its fitted parameters through
    /// `Pillars`.
    #[must_use]
    fn calibration_instrument_ids(&self) -> Option<Vec<String>> {
        None
    }
}
