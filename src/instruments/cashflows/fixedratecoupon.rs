//! Contractual fixed rates and simple interest on dated principal.

use serde::{Deserialize, Serialize};

use crate::{
    ad::{scalar::Scalar, Recorded},
    instruments::cashflows::{cashflow::Cashflow, coupons::LinearCoupon},
    rates::{compounding::Compounding, interestrate::InterestRate},
    time::{date::Date, daycounter::DayCounter},
    utils::errors::Result,
};

/// A [`FixedRateCoupon`] represents a cash flow from a fixed-rate bond or loan.
///
/// Amount is `notional * rate * year_fraction`. The rate's day counter
/// determines accrual. Coupon interest is simple for every quote convention.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixedRateCoupon<T: Scalar> {
    notional: f64,
    rate: Box<InterestRate<T>>,
    accrual_start_date: Date,
    accrual_end_date: Date,
    payment_date: Date,
}

impl<T: Scalar> FixedRateCoupon<T> {
    /// Creates a new [`FixedRateCoupon`].
    #[must_use]
    pub const fn new(
        notional: f64,
        rate: Box<InterestRate<T>>,
        accrual_start_date: Date,
        accrual_end_date: Date,
        payment_date: Date,
    ) -> Self {
        Self {
            notional,
            rate,
            accrual_start_date,
            accrual_end_date,
            payment_date,
        }
    }

    /// Returns the interest rate associated with this coupon.
    #[must_use]
    pub fn rate(&self) -> &InterestRate<T> {
        &self.rate
    }

    /// Returns the accrual start date.
    #[must_use]
    pub const fn accrual_start_date(&self) -> Date {
        self.accrual_start_date
    }

    /// Returns the accrual end date.
    #[must_use]
    pub const fn accrual_end_date(&self) -> Date {
        self.accrual_end_date
    }

    /// Returns the notional amount.
    #[must_use]
    pub const fn notional(&self) -> f64 {
        self.notional
    }

    /// Contractual payment date, independent of the rate scalar type.
    #[must_use]
    pub const fn payment_date(&self) -> Date {
        self.payment_date
    }
}

impl<T: Scalar> Cashflow<T> for FixedRateCoupon<T> {
    /// Pays interest for the full contractual accrual interval, excluding any payment lag.
    fn amount(&self) -> Result<T> {
        self.accrued_amount(self.accrual_start_date, self.accrual_end_date)
    }

    fn payment_date(&self) -> Date {
        self.payment_date
    }
}

impl<T: Scalar> LinearCoupon<T> for FixedRateCoupon<T> {
    fn day_counter(&self) -> DayCounter {
        self.rate.day_counter()
    }

    fn compounding(&self) -> Compounding {
        self.rate.compounding()
    }

    fn fixed_rate_or_spread(&self) -> T {
        self.rate.rate()
    }

    fn accrual_start_date(&self) -> Date {
        self.accrual_start_date
    }

    fn accrual_end_date(&self) -> Date {
        self.accrual_end_date
    }

    fn notional(&self) -> f64 {
        self.notional
    }
}

impl From<FixedRateCoupon<f64>> for FixedRateCoupon<Recorded> {
    /// Records the annual coupon rate in decimal units, so `0.05` means 5%.
    /// The notional, rate conventions, accrual dates and payment date stay fixed.
    fn from(value: FixedRateCoupon<f64>) -> Self {
        Self::new(
            value.notional,
            Box::new((*value.rate).into()),
            value.accrual_start_date,
            value.accrual_end_date,
            value.payment_date,
        )
    }
}

impl From<FixedRateCoupon<Recorded>> for FixedRateCoupon<f64> {
    /// Extracts the current annual coupon rate without its derivatives.
    /// The notional, day count, compounding, frequency, accrual dates and
    /// payment date are unchanged.
    fn from(value: FixedRateCoupon<Recorded>) -> Self {
        Self::new(
            value.notional,
            Box::new((*value.rate).into()),
            value.accrual_start_date,
            value.accrual_end_date,
            value.payment_date,
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        ad::{Recorded, Recording, RecordingScope},
        instruments::cashflows::{cashflow::Cashflow, coupons::LinearCoupon},
        rates::{compounding::Compounding, interestrate::InterestRate},
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::Result,
    };

    use super::FixedRateCoupon;

    #[test]
    fn reporting_intervals_reconcile_to_the_full_coupon_and_exclude_payment_lag() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let start = Date::new(2026, 1, 15);
        let end = start + 90;
        let rate = Recorded::new(0.048);
        let terms = InterestRate::new(
            rate,
            Compounding::Simple,
            Frequency::Quarterly,
            DayCounter::Actual360,
        );
        let coupon = FixedRateCoupon::new(100_000.0, Box::new(terms), start, end, end + 2);
        let accrued = coupon.accrued_amount(start - 2, start + 30)?
            + coupon.accrued_amount(start + 30, end + 2)?;
        assert_eq!(coupon.payment_date(), end + 2);
        assert_eq!(coupon.accrued_amount(end, end + 2)?.value(), 0.0);
        assert!((accrued.value() - 1_200.0).abs() < 1e-10);
        let payment = coupon.amount()?;
        assert!((accrued.value() - payment.value()).abs() < 1e-10);
        payment.differentiate()?;
        assert!((rate.derivative()?.value() - 25_000.0).abs() < 1e-10);
        assert!(coupon.accrued_amount(end, start).is_err());
        Ok(())
    }
}
