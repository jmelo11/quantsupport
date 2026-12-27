//! Common discount and forward calculations for yield curves.

use std::{cell::RefCell, rc::Rc};

use crate::{
    ad::scalar::Scalar,
    rates::{compounding::Compounding, interestrate::RateDefinition},
    time::{date::Date, daycounter::DayCounter, enums::Frequency},
    utils::errors::{QSError, Result},
};

use super::numerical_local_forward;

/// Discounts future cashflows to a common valuation date and infers forward
/// rates from the discount factors at the start and end of an accrual period.
///
/// Date-based calculations use the curve's day-count convention. For time-based
/// calculations, supply year fractions measured from its reference date.
pub trait InterestRatesTermStructure<T>
where
    T: Scalar,
{
    /// Returns the reference date for the given curve.
    fn reference_date(&self) -> Date;
    /// Calculates the discount factor for the given date.
    ///
    /// # Errors
    /// Returns an error if the discount factor cannot be computed for the date.
    fn discount_factor(&self, date: Date) -> Result<T>;
    /// Returns the annualized forward rate for the period using this curve's
    /// day-count convention and the requested compounding and frequency.
    ///
    /// An index or contract may use a different day-count convention.
    /// In that case, convert the ratio of the two discount factors using
    /// the year fraction specified by the index or contract.
    ///
    /// # Errors
    /// The default calculation requires a curve day count, valid discount
    /// factors at both dates and a valid compounding convention.
    fn forward_rate(
        &self,
        start_date: Date,
        end_date: Date,
        comp: Compounding,
        freq: Frequency,
    ) -> Result<T> {
        let factor = self
            .discount_factor(start_date)?
            .div_val(self.discount_factor(end_date)?);
        let day_counter = self
            .day_counter()
            .ok_or_else(|| QSError::ValueNotSetErr("Day count for forward rate".into()))?;
        let years = day_counter.year_fraction(start_date, end_date);
        RateDefinition::new(day_counter, comp, freq).rate_from_factor(factor, years)
    }

    /// Returns the nodes of the term structure, if available.
    fn nodes(&self) -> Option<Vec<(Date, T)>>;

    /// Returns the day count convention used by the term structure, if available.
    fn day_counter(&self) -> Option<DayCounter>;

    /// Calculates the discount factor for a given year fraction from the reference date.
    ///
    /// Times must use the curve's day-count convention.
    ///
    /// # Errors
    /// Returns an error if the discount factor cannot be computed for the given time.
    fn discount_factor_from_time(&self, t: f64) -> Result<T>;

    /// Returns the instantaneous forward, the negative maturity derivative
    /// of the log discount factor. At knots use the right derivative and at
    /// the last supported maturity use the left derivative.
    ///
    /// The default uses a one-sided second-order difference. Interpolated
    /// curves can provide an exact derivative for their own interpolation.
    ///
    /// # Errors
    /// Returns an error when the maturity or local discounts are invalid.
    fn instantaneous_forward_from_time(&self, maturity: f64) -> Result<T> {
        if !maturity.is_finite() || maturity < 0.0 {
            return Err(QSError::InvalidValueErr("Invalid forward maturity".into()));
        }
        numerical_local_forward(self, maturity)
    }

    /// Calculates the forward rate between two year fractions.
    ///
    /// Times use the curve's reference date and day count. The supplied curve
    /// implementations return the simple annualized rate
    /// `(DF(start) / DF(end) - 1) / (end - start)`, using a short finite
    /// interval when the endpoints coincide; no compounding convention is selected here.
    ///
    /// # Errors
    /// Returns an error if the forward rate cannot be computed for the given time interval.
    fn forward_rate_from_time(&self, start: f64, end: f64) -> Result<T>;
}

impl<T: Scalar, C: InterestRatesTermStructure<T> + ?Sized> InterestRatesTermStructure<T>
    for Rc<RefCell<C>>
{
    fn reference_date(&self) -> Date {
        self.borrow().reference_date()
    }
    fn discount_factor(&self, date: Date) -> Result<T> {
        self.borrow().discount_factor(date)
    }
    fn forward_rate(
        &self,
        start: Date,
        end: Date,
        comp: Compounding,
        freq: Frequency,
    ) -> Result<T> {
        self.borrow().forward_rate(start, end, comp, freq)
    }
    fn nodes(&self) -> Option<Vec<(Date, T)>> {
        self.borrow().nodes()
    }
    fn day_counter(&self) -> Option<DayCounter> {
        self.borrow().day_counter()
    }
    fn discount_factor_from_time(&self, time: f64) -> Result<T> {
        self.borrow().discount_factor_from_time(time)
    }
    fn instantaneous_forward_from_time(&self, maturity: f64) -> Result<T> {
        self.borrow().instantaneous_forward_from_time(maturity)
    }
    fn forward_rate_from_time(&self, start: f64, end: f64) -> Result<T> {
        self.borrow().forward_rate_from_time(start, end)
    }
}
