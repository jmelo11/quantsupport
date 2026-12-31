use serde::{Deserialize, Serialize};

use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    instruments::cashflows::{
        cashflow::Cashflow,
        coupons::{accrual_fraction, LinearCoupon},
    },
    rates::interestrate::InterestRate,
    time::date::Date,
    utils::errors::Result,
};

/// A [`FixedRateCoupon`] represents a cash flow from a fixed-rate bond or loan.
///
/// Amount is `notional * rate * year_fraction`. The rate's day counter
/// determines accrual; its compounding and frequency do not compound coupon interest.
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

impl Cashflow<f64> for FixedRateCoupon<f64> {
    /// Calculates the contractual cashflow amount with its scalar dependencies.
    fn amount(&self) -> Result<f64> {
        let year_fraction = self
            .rate
            .day_counter()
            .year_fraction(self.accrual_start_date, self.accrual_end_date);
        Ok(self.rate.rate() * (year_fraction * self.notional))
    }

    fn payment_date(&self) -> Date {
        self.payment_date
    }
}

impl LinearCoupon<f64> for FixedRateCoupon<f64> {
    /// Calculates the coupon accrual at the requested date.
    fn accrued_amount(&self, start_date: Date, end_date: Date) -> Result<f64> {
        let year_fraction = accrual_fraction(
            self.rate.day_counter(),
            self.accrual_start_date,
            self.accrual_end_date,
            start_date,
            end_date,
        )?;
        Ok(self.rate.rate() * (year_fraction * self.notional))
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

impl Cashflow<Recorded> for FixedRateCoupon<Recorded> {
    /// Calculates the contractual cashflow amount with its scalar dependencies.
    fn amount(&self) -> Result<Recorded> {
        let year_fraction = self
            .rate
            .day_counter()
            .year_fraction(self.accrual_start_date, self.accrual_end_date);
        Ok(self.rate.rate() * Recorded::new(year_fraction * self.notional))
    }

    fn payment_date(&self) -> Date {
        self.payment_date
    }
}

impl LinearCoupon<Recorded> for FixedRateCoupon<Recorded> {
    /// Calculates the coupon accrual at the requested date.
    fn accrued_amount(&self, start_date: Date, end_date: Date) -> Result<Recorded> {
        let year_fraction = accrual_fraction(
            self.rate.day_counter(),
            self.accrual_start_date,
            self.accrual_end_date,
            start_date,
            end_date,
        )?;
        Ok(self.rate.rate() * Recorded::new(year_fraction * self.notional))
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
