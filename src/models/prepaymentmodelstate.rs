use super::prepaymentmodel::PrepaymentModel;
use crate::{
    ad::scalar::Scalar,
    time::{date::Date, enums::TimeUnit},
    utils::errors::{QSError, Result},
};

/// Loan and market observations available to a conditional prepayment model.
#[derive(Clone, Copy, Debug)]
pub struct PrepaymentModelState<T: Scalar> {
    interval_start_date: Date,
    interval_end_date: Date,
    interval_year_fraction: f64,
    outstanding_principal: T,
    contractual_coupon_rate: T,
    refinancing_benchmark_rate: T,
}

impl<T: Scalar> PrepaymentModelState<T> {
    /// Creates a state after scheduled principal has been paid.
    ///
    /// `interval_start_date`/`interval_end_date` bound the remaining prepayment
    /// interval, which may begin at the evaluation date for a partially elapsed
    /// coupon. `interval_year_fraction` is its CPR conversion fraction.
    /// `outstanding_principal` includes prior projected
    /// prepayment reductions. Both rates are annual decimal observations.
    /// This constructor stores inputs without validation. The model checks them.
    #[must_use]
    pub const fn new(
        interval_start_date: Date,
        interval_end_date: Date,
        interval_year_fraction: f64,
        outstanding_principal: T,
        contractual_coupon_rate: T,
        refinancing_benchmark_rate: T,
    ) -> Self {
        Self {
            interval_start_date,
            interval_end_date,
            interval_year_fraction,
            outstanding_principal,
            contractual_coupon_rate,
            refinancing_benchmark_rate,
        }
    }

    /// Align ordinary monthly CPR conversion in valuation and portfolio runoff.
    ///
    /// # Errors
    /// Returns an error when the monthly anniversary falls outside the date range.
    pub fn coupon_fraction(
        interval_start: Date,
        interval_end: Date,
        accrual_fraction: f64,
    ) -> Result<f64> {
        Ok(
            if interval_start.advance(1, TimeUnit::Months)? == interval_end {
                1.0 / 12.0
            } else {
                accrual_fraction
            },
        )
    }

    /// Evaluate a model against the surviving principal and reject invalid output.
    ///
    /// # Errors
    /// Propagates model errors and rejects probabilities outside the unit interval.
    pub fn prepayment_probability(&self, model: &dyn PrepaymentModel<T>) -> Result<T> {
        let probability = model.conditional_prepayment_probability(self)?;
        if !(0.0..=1.0).contains(&probability.value()) {
            return Err(QSError::InvalidValueErr(format!(
                "Loan prepayment function returned {probability} outside [0, 1] on {}",
                self.interval_end_date
            )));
        }
        Ok(probability)
    }

    /// Interval start date.
    #[must_use]
    pub const fn interval_start_date(&self) -> Date {
        self.interval_start_date
    }

    /// Interval end date.
    #[must_use]
    pub const fn interval_end_date(&self) -> Date {
        self.interval_end_date
    }

    /// Interval length in years for annual CPR conversion.
    #[must_use]
    pub const fn interval_year_fraction(&self) -> f64 {
        self.interval_year_fraction
    }

    /// Balance remaining after scheduled principal.
    #[must_use]
    pub const fn outstanding_principal(&self) -> T {
        self.outstanding_principal
    }

    /// Applicable contractual coupon.
    #[must_use]
    pub const fn contractual_coupon_rate(&self) -> T {
        self.contractual_coupon_rate
    }

    /// Observed index benchmark used by the refinancing-incentive model.
    ///
    /// Excludes replacement-loan credit spreads, fees, and transaction costs.
    #[must_use]
    pub const fn refinancing_benchmark_rate(&self) -> T {
        self.refinancing_benchmark_rate
    }
}
