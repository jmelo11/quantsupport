//! Coupon accruals over contractual dates and reporting intervals.

use std::ops::Range;

use crate::{
    ad::scalar::Scalar,
    indices::marketindex::MarketIndex,
    instruments::{
        cashflows::{cashflow::Cashflow, payoffops::PayoffOps},
        rates::oisconventions::OvernightCouponConventions,
    },
    rates::compounding::Compounding,
    time::{date::Date, daycounter::DayCounter},
    utils::errors::{QSError, Result},
};

/// Interest on principal at a fixed rate or at a floating index plus a spread.
///
/// The coupon owns its dates, day count, notional and rate terms. An instrument
/// can give several coupons the same index observation even when they have
/// different accrual periods. A projection supplies the unobserved rate and
/// tracks its own outstanding balance without rewriting the signed cashflows.
pub trait LinearCoupon<T>: Cashflow<T>
where
    T: Scalar,
{
    /// Returns earned interest in the overlap of `[start_date, end_date)` and
    /// the contractual coupon period. Empty overlaps return zero.
    ///
    /// Accrual is the difference of cumulative amounts measured from the coupon
    /// start, so adjacent windows reconcile even for non-additive day counts.
    /// Floating observations must be resolved for nonzero accrual.
    ///
    /// # Errors
    /// A term coupon needs its index fixing. A partial overnight coupon
    /// needs daily observations, since the compounded rate for the full
    /// accrual period cannot determine interest earned through an earlier date.
    fn accrued_amount(&self, start_date: Date, end_date: Date) -> Result<T> {
        let accrual_start = self.accrual_start_date();
        let accrual_end = self.accrual_end_date();
        accrued_interest(
            T::scalar(self.notional()),
            self.day_counter(),
            accrual_start..accrual_end,
            start_date..end_date,
            || {
                if self.overnight_conventions().is_some()
                    && (start_date > accrual_start || end_date < accrual_end)
                {
                    return Err(QSError::InvalidValueErr(
                        "Partial overnight accrual requires daily observation amounts".into(),
                    ));
                }
                self.coupon_rate()
            },
        )
    }

    /// Returns the accrual start date.
    fn accrual_start_date(&self) -> Date;

    /// Returns the accrual end date.
    fn accrual_end_date(&self) -> Date;

    /// Principal on which the contract accrues interest, before any projected runoff.
    fn notional(&self) -> f64;

    /// Day-count convention used to turn accrual dates into years.
    fn day_counter(&self) -> DayCounter;

    /// Fraction of a year covered by the full contractual interest period.
    fn accrual_year_fraction(&self) -> f64 {
        self.day_counter()
            .year_fraction(self.accrual_start_date(), self.accrual_end_date())
    }

    /// Part of the coupon year fraction earned during a reporting interval.
    ///
    /// Both endpoints are measured from the contractual start. February and
    /// month-end adjustments therefore reconcile when a report splits a coupon.
    ///
    /// # Errors
    /// Rejects reversed dates and invalid day-count increments.
    fn accrual_fraction_between(&self, period_start: Date, period_end: Date) -> Result<f64> {
        accrual_fraction(
            self.day_counter(),
            self.accrual_start_date(),
            self.accrual_end_date(),
            period_start,
            period_end,
        )
    }

    /// Annual rate on a fixed coupon or the contractual spread over a floating index.
    /// Both are decimal rates. A spread of `0.0025` adds 25 basis points.
    fn fixed_rate_or_spread(&self) -> T;

    /// Quotation convention of the agreed rate. Term index coupons accrue
    /// simple interest on the observed rate plus the contractual spread.
    fn compounding(&self) -> Compounding {
        Compounding::Simple
    }

    /// Daily observation and averaging rules for an overnight index.
    /// Fixed and term-index coupons need no daily observations.
    fn overnight_conventions(&self) -> Option<&OvernightCouponConventions> {
        None
    }

    /// Index and fixing date for a floating coupon. A fixed coupon has no reset.
    fn index_reset(&self) -> Option<(&MarketIndex, Date)> {
        None
    }

    /// Index fixing already supplied on the contract, before adding the spread.
    /// An unresolved floating coupon and a fixed coupon both return `None`.
    fn index_fixing(&self) -> Option<T> {
        None
    }

    /// Annual interest rate including any spread, using only observations on the contract.
    ///
    /// # Errors
    /// A floating coupon needs a fixing. To supply it from a market scenario
    /// without modifying the coupon, use [`resolve_coupon_rate`].
    fn coupon_rate(&self) -> Result<T> {
        resolve_coupon_rate(self, || {
            Err(QSError::ValueNotSetErr("Coupon fixing".into()))
        })
    }
}

/// Return the bank's contractual annual coupon rate for the current market path.
///
/// A fixed coupon needs no observation. A floating coupon uses its known
/// index fixing in preference to `observe_index`, then adds the agreed spread.
/// For example a 3% fixing plus 125 basis points pays 4.25%. The callback
/// runs only for an unresolved fixing. It may return a recorded rate even
/// when the shared contract stores plain numbers.
///
/// # Errors
/// Propagates an unavailable observation or a nonfinite all-in rate.
pub fn resolve_coupon_rate<P: Scalar, T: Scalar + From<P>>(
    coupon: &(impl LinearCoupon<P> + ?Sized),
    observe_index: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let contract_rate = T::from(coupon.fixed_rate_or_spread());
    let annual_rate = if coupon.index_reset().is_some() {
        let index_rate = match coupon.index_fixing() {
            Some(known_fixing) => T::from(known_fixing),
            None => observe_index()?,
        };
        index_rate.add_val(contract_rate)
    } else {
        contract_rate
    };
    if !annual_rate.value().is_finite() {
        return Err(QSError::InvalidValueErr("Nonfinite coupon rate".into()));
    }
    Ok(annual_rate)
}

/// A [`NonLinearCoupon`] is a coupon that contains some optionality.
pub trait NonLinearCoupon<T> {
    /// Returns the payoff computation tree.
    fn payoff_description(&self) -> PayoffOps;

    /// Returns earned interest in the overlap of `[start_date, end_date)` and
    /// the contractual coupon period. Empty overlaps return zero.
    ///
    /// Accrual is the difference of cumulative amounts measured from the coupon
    /// start, so adjacent windows reconcile even for non-additive day counts.
    /// Floating observations must be resolved for nonzero accrual.
    ///
    /// # Errors
    /// Returns an error if the accrued amount cannot be calculated.
    fn accrued_amount(&self, start_date: Date, end_date: Date) -> Result<T>;

    /// Returns the accrual start date.
    fn accrual_start_date(&self) -> Date;

    /// Returns the accrual end date.
    fn accrual_end_date(&self) -> Date;

    /// Returns the notional amount associated with this coupon.
    fn notional(&self) -> f64;

    /// Returns the payment date of the coupon.
    fn payment_date(&self) -> Date;
}

/// Returns the year fraction earned during the overlap of `[period_start, period_end)`
/// with the coupon period.
///
/// Measuring both cumulative fractions from `coupon_start` ensures adjacent
/// windows reconcile even for non-additive day counts.
///
/// # Errors
/// Rejects reversed request/contract dates and invalid day-count increments.
pub fn accrual_fraction(
    day_counter: DayCounter,
    coupon_start: Date,
    coupon_end: Date,
    period_start: Date,
    period_end: Date,
) -> Result<f64> {
    if period_end < period_start || coupon_end < coupon_start {
        return Err(QSError::InvalidValueErr(
            "Accrual end must not precede start".into(),
        ));
    }
    let overlap_start = period_start.max(coupon_start);
    let overlap_end = period_end.min(coupon_end);
    if overlap_end <= overlap_start {
        return Ok(0.0);
    }
    let accrued_years = day_counter.year_fraction(coupon_start, overlap_end)
        - day_counter.year_fraction(coupon_start, overlap_start);
    if !accrued_years.is_finite() || accrued_years < 0.0 {
        return Err(QSError::InvalidValueErr(
            "Invalid contractual accrual fraction".into(),
        ));
    }
    Ok(accrued_years)
}

/// Simple interest on the outstanding balance during a reporting interval.
///
/// Both date ranges are half-open. The balance is in currency units and can
/// differ from contractual principal after a redemption or prepayment. An
/// empty overlap earns zero without requesting the annual decimal rate.
/// For a floating coupon the rate includes the observed index and spread.
///
/// # Errors
/// Propagates invalid accrual periods, day-count errors and missing fixings.
pub fn accrued_interest<T: Scalar>(
    balance: T,
    day_counter: DayCounter,
    coupon: Range<Date>,
    interval: Range<Date>,
    annual_rate: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let fraction = accrual_fraction(
        day_counter,
        coupon.start,
        coupon.end,
        interval.start,
        interval.end,
    )?;
    if fraction == 0.0 {
        return Ok(T::zero());
    }
    Ok(annual_rate()?.mul_val(balance.mul_val(T::scalar(fraction))))
}

#[cfg(test)]
mod tests {
    use crate::{
        ad::{Recorded, Recording, RecordingScope},
        indices::marketindex::MarketIndex,
        instruments::{
            cashflows::{
                cashflow::Cashflow, fixedratecoupon::FixedRateCoupon,
                floatingratecoupon::FloatingRateCoupon, optionembeddedcoupon::OptionEmbeddedCoupon,
                payoffops::PayoffOps,
            },
            rates::oisconventions::OvernightCouponConventions,
        },
        rates::{compounding::Compounding, interestrate::InterestRate},
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::Result,
    };

    use super::{accrued_interest, LinearCoupon, NonLinearCoupon};

    #[test]
    fn accrued_interest_retains_balance_and_rate_risk() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2027, 1, 1);
        let balance = Recorded::new(1_000.0);
        let rate = Recorded::new(0.06);
        let interest = accrued_interest(
            balance,
            DayCounter::Thirty360,
            start..end,
            start..Date::new(2026, 4, 1),
            || Ok(rate),
        )?;
        interest.differentiate()?;
        // Quarterly simple interest earns a quarter of the annual rate.
        assert!((interest.value() - 15.0).abs() < 1e-12);
        assert!((balance.derivative()?.value() - 0.015).abs() < 1e-12);
        assert!((rate.derivative()?.value() - 250.0).abs() < 1e-12);
        Ok(())
    }

    fn fixed_coupon_template(basis: DayCounter) -> FixedRateCoupon<f64> {
        FixedRateCoupon::new(
            1_000.0,
            Box::new(InterestRate::new(
                0.06,
                Compounding::Simple,
                Frequency::Annual,
                basis,
            )),
            Date::new(2026, 1, 31),
            Date::new(2026, 3, 31),
            Date::new(2026, 4, 5),
        )
    }

    #[test]
    fn native_coupon_resolves_only_unknown_fixings_and_keeps_market_risk() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let fixed_coupon = fixed_coupon_template(DayCounter::Thirty360);
        let rate: f64 = super::resolve_coupon_rate(&fixed_coupon, || {
            panic!("Fixed coupon requested an index")
        })?;
        assert_eq!(rate, 0.06);
        assert_eq!(fixed_coupon.accrual_year_fraction(), 60.0 / 360.0);
        let accrual_start = Date::new(2026, 1, 15);
        let accrual_end = Date::new(2026, 7, 15);
        let floating_coupon = FloatingRateCoupon::new(
            1_000.0,
            0.0125,
            MarketIndex::EURIBOR6m,
            accrual_start,
            accrual_end,
            accrual_end,
        )?;
        let market_fixing = Recorded::new(0.03);
        let floating_rate = super::resolve_coupon_rate(&floating_coupon, || Ok(market_fixing))?;
        floating_rate.differentiate()?;
        assert!((floating_rate.value() - 0.0425).abs() < 1e-14);
        assert_eq!(market_fixing.derivative()?.value(), 1.0);
        assert_eq!(floating_coupon.fixing(), None);
        assert!(floating_coupon.coupon_rate().is_err());
        floating_coupon.set_fixing(0.04);
        let known_rate: f64 =
            super::resolve_coupon_rate(&floating_coupon, || panic!("Known fixing observed twice"))?;
        assert!((known_rate - 0.0525).abs() < 1e-14);
        assert_eq!(floating_coupon.coupon_rate()?, known_rate);
        Ok(())
    }

    #[test]
    fn clips_range_and_rejects_reversed_dates() -> Result<()> {
        let coupon = fixed_coupon_template(DayCounter::Actual365);
        assert!(
            (coupon.accrued_amount(Date::new(2025, 1, 1), Date::new(2027, 1, 1))?
                - coupon.amount()?)
            .abs()
                < 1e-12
        );
        assert_eq!(
            coupon.accrued_amount(Date::new(2026, 1, 1), Date::new(2026, 1, 31))?,
            0.0
        );
        assert_eq!(
            coupon.accrued_amount(Date::new(2026, 3, 31), Date::new(2026, 5, 1))?,
            0.0
        );
        assert_eq!(
            coupon.accrued_amount(Date::new(2026, 2, 10), Date::new(2026, 2, 10))?,
            0.0
        );
        assert!(coupon
            .accrued_amount(Date::new(2026, 3, 1), Date::new(2026, 2, 1))
            .is_err());
        Ok(())
    }

    #[test]
    fn monthly_windows_reconcile_for_thirty_360_and_ad_values() -> Result<()> {
        let coupon = fixed_coupon_template(DayCounter::Thirty360);
        let split = [
            Date::new(2026, 1, 31),
            Date::new(2026, 2, 1),
            Date::new(2026, 3, 1),
            Date::new(2026, 3, 31),
        ];
        let mut sum = 0.0;
        let dual: FixedRateCoupon<Recorded> = coupon.clone().into();
        for dates in split.windows(2) {
            let value = coupon.accrued_amount(dates[0], dates[1])?;
            assert!((value - dual.accrued_amount(dates[0], dates[1])?.value()).abs() < 1e-12);
            sum += value;
        }
        assert!((sum - 10.0).abs() < 1e-12);
        assert!((sum - coupon.amount()?).abs() < 1e-12);
        // Direct day-count fractions for these subperiods would total 61/360, not 60/360.
        let direct: f64 = split
            .windows(2)
            .map(|d| DayCounter::Thirty360.year_fraction(d[0], d[1]))
            .sum();
        assert!((direct - 61.0 / 360.0).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn missing_fixing_is_needed_only_for_nonempty_floating_overlap() -> Result<()> {
        let coupon = FloatingRateCoupon::<f64>::new(
            1_000.0,
            0.01,
            MarketIndex::EURIBOR3m,
            Date::new(2026, 1, 1),
            Date::new(2026, 4, 1),
            Date::new(2026, 4, 1),
        )?;
        assert_eq!(
            coupon.accrued_amount(Date::new(2025, 1, 1), Date::new(2026, 1, 1))?,
            0.0
        );
        assert!(coupon
            .accrued_amount(Date::new(2026, 2, 1), Date::new(2026, 3, 1))
            .is_err());
        coupon.set_fixing(0.04);
        assert!(
            (coupon.accrued_amount(Date::new(2026, 2, 1), Date::new(2026, 3, 1))?
                - 1_000.0 * 0.05 * 28.0 / 360.0)
                .abs()
                < 1e-12
        );
        Ok(())
    }

    #[test]
    fn resolved_option_coupon_accrues_its_effective_payoff() -> Result<()> {
        let mut coupon = OptionEmbeddedCoupon::new(
            1_000.0,
            MarketIndex::EURIBOR3m,
            0.01,
            Date::new(2026, 1, 1),
            Date::new(2026, 4, 1),
            Date::new(2026, 4, 1),
            PayoffOps::Min(Box::new(PayoffOps::Index), Box::new(PayoffOps::Const(0.04))),
        );
        assert_eq!(
            coupon.accrued_amount(Date::new(2027, 1, 1), Date::new(2027, 2, 1))?,
            0.0
        );
        coupon.set_fixing(0.08);
        assert!(
            (coupon.accrued_amount(Date::new(2026, 2, 1), Date::new(2026, 3, 1))?
                - 1_000.0 * 0.05 * 28.0 / 360.0)
                .abs()
                < 1e-12
        );
        Ok(())
    }

    #[test]
    fn long_actual_actual_coupon_includes_every_calendar_year() -> Result<()> {
        let coupon = FixedRateCoupon::new(
            1_000.0,
            Box::new(InterestRate::new(
                0.06,
                Compounding::Simple,
                Frequency::Annual,
                DayCounter::ActualActual,
            )),
            Date::new(2023, 1, 1),
            Date::new(2026, 1, 1),
            Date::new(2026, 1, 1),
        );
        assert!((coupon.amount()? - 180.0).abs() < 1e-12);
        assert!(
            (coupon.accrued_amount(Date::new(2024, 1, 1), Date::new(2025, 1, 1))? - 60.0).abs()
                < 1e-12
        );
        assert!(
            (DayCounter::ActualActual.year_fraction(Date::new(2026, 1, 1), Date::new(2023, 1, 1))
                + 3.0)
                .abs()
                < 1e-12
        );
        Ok(())
    }
    #[test]
    fn partial_overnight_accrual_is_rejected_instead_of_linearized() -> Result<()> {
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 4, 1);
        let mut coupon =
            FloatingRateCoupon::<f64>::new(1_000.0, 0.0, MarketIndex::SOFR, start, end, end)?;
        coupon.set_overnight_conventions(OvernightCouponConventions::default())?;
        coupon.set_fixing(0.04);
        assert!(coupon.accrued_amount(start, Date::new(2026, 2, 1)).is_err());
        assert!((coupon.accrued_amount(start, end)? - coupon.amount()?).abs() < 1e-12);
        assert_eq!(coupon.accrued_amount(end, end)?, 0.0);
        Ok(())
    }
}
