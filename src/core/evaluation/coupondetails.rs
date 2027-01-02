//! Contractual terms, implied rates and reconstruction of reported coupons.

use serde::{Deserialize, Serialize};

use crate::{
    indices::marketindex::MarketIndex,
    instruments::{
        cashflows::{
            cashflowtype::CashflowType, fixedratecoupon::FixedRateCoupon,
            floatingratecoupon::FloatingRateCoupon, optionembeddedcoupon::OptionEmbeddedCoupon,
            payoffops::PayoffOps,
        },
        rates::oisconventions::OvernightCouponConventions,
    },
    rates::{
        compounding::Compounding,
        interestrate::{InterestRate, RateDefinition},
    },
    time::{date::Date, daycounter::DayCounter, enums::Frequency},
    utils::errors::{QSError, Result},
};

/// Contractual terms of a coupon. Used for reporting purposes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CouponDetails {
    /// Contractual accrual start date.
    accrual_start: Date,
    /// Contractual accrual end date.
    accrual_end: Date,
    #[serde(default)]
    fixing_date: Option<Date>,
    /// Effective floating index; absent for fixed coupons.
    market_index: Option<MarketIndex>,
    /// Signed contractual principal, including the position/leg direction.
    notional: f64,
    /// Annual decimal fixed coupon rate, when fixed.
    rate: Option<f64>,
    /// Annual decimal spread over the floating index, when floating.
    spread: Option<f64>,
    /// Contractual accrual day count.
    day_counter: DayCounter,
    /// Overnight observation, averaging and spread-compounding rules.
    overnight_conventions: Option<OvernightCouponConventions>,
    /// Original option payoff; distinct payoffs remain separate.
    payoff: Option<PayoffOps>,
}

impl CouponDetails {
    /// Starts contractual metadata for one accrual period and signed principal.
    #[must_use]
    pub const fn new(
        accrual_start: Date,
        accrual_end: Date,
        notional: f64,
        day_counter: DayCounter,
    ) -> Self {
        Self {
            accrual_start,
            accrual_end,
            fixing_date: None,
            market_index: None,
            notional,
            rate: None,
            spread: None,
            day_counter,
            overnight_conventions: None,
            payoff: None,
        }
    }

    /// Records the contractual fixing date of a term-rate coupon.
    #[must_use]
    pub const fn with_fixing_date(mut self, date: Option<Date>) -> Self {
        self.fixing_date = date;
        self
    }

    /// Returns the contractual fixing date, absent for fixed and overnight coupons.
    #[must_use]
    pub const fn fixing_date(&self) -> Option<Date> {
        self.fixing_date
    }

    /// Sets the annual decimal fixed coupon quote.
    #[must_use]
    pub const fn with_fixed_rate(mut self, rate: f64) -> Self {
        self.rate = Some(rate);
        self
    }

    /// Sets the contractual floating index and spread.
    #[must_use]
    pub fn with_floating_rate(mut self, index: MarketIndex, spread: f64) -> Self {
        self.market_index = Some(index);
        self.spread = Some(spread);
        self
    }

    /// Sets the optional overnight observation and spread conventions.
    #[must_use]
    pub const fn with_overnight_conventions(
        mut self,
        conventions: Option<OvernightCouponConventions>,
    ) -> Self {
        self.overnight_conventions = conventions;
        self
    }

    /// Sets an option payoff on the floating index.
    #[must_use]
    pub fn with_payoff(mut self, payoff: PayoffOps) -> Self {
        self.payoff = Some(payoff);
        self
    }

    /// Computes an annual rate from reported interest and a supplied convention.
    ///
    /// The compound factor is `1 + interest / notional`. The convention's day
    /// counter measures this coupon's accrual dates. Contractual quotes are unchanged.
    ///
    /// # Errors
    /// Rejects zero/nonfinite principal, invalid dates, nonpositive growth,
    /// nonfinite interest or an invalid compounding frequency.
    pub fn implied_rate(
        &self,
        interest: f64,
        convention: RateDefinition,
    ) -> Result<InterestRate<f64>> {
        let time = convention
            .day_counter()
            .year_fraction(self.accrual_start, self.accrual_end);
        let compound = 1.0 + interest / self.notional;
        let uses_frequency = matches!(
            convention.compounding(),
            Compounding::Compounded
                | Compounding::SimpleThenCompounded
                | Compounding::CompoundedThenSimple
        );
        if !self.notional.is_finite()
            || self.notional == 0.0
            || !interest.is_finite()
            || !time.is_finite()
            || time <= 0.0
            || !compound.is_finite()
            || compound <= 0.0
            || (uses_frequency
                && matches!(
                    convention.frequency(),
                    Frequency::NoFrequency | Frequency::Once | Frequency::OtherFrequency
                ))
        {
            return Err(QSError::InvalidValueErr(
                "Invalid implied coupon rate inputs".into(),
            ));
        }
        let rate = InterestRate::<f64>::implied_rate(
            compound,
            convention.day_counter(),
            convention.compounding(),
            convention.frequency(),
            time,
        )?;
        if !rate.rate().is_finite() {
            return Err(QSError::InvalidValueErr(
                "Nonfinite implied coupon rate".into(),
            ));
        }
        Ok(rate)
    }

    /// Returns the contractual accrual start.
    #[must_use]
    pub const fn accrual_start(&self) -> Date {
        self.accrual_start
    }

    /// Returns the contractual accrual end.
    #[must_use]
    pub const fn accrual_end(&self) -> Date {
        self.accrual_end
    }

    /// Returns the signed contractual principal.
    #[must_use]
    pub const fn notional(&self) -> f64 {
        self.notional
    }

    /// Returns the fixed coupon quote.
    #[must_use]
    pub const fn rate(&self) -> Option<f64> {
        self.rate
    }

    /// Returns the floating coupon spread.
    #[must_use]
    pub const fn spread(&self) -> Option<f64> {
        self.spread
    }

    /// Returns the contractual day count.
    #[must_use]
    pub const fn day_counter(&self) -> DayCounter {
        self.day_counter
    }

    /// Returns the contractual floating index, when present.
    #[must_use]
    pub const fn market_index(&self) -> Option<&MarketIndex> {
        self.market_index.as_ref()
    }

    /// Returns the overnight observation conventions, when present.
    #[must_use]
    pub const fn overnight_conventions(&self) -> Option<&OvernightCouponConventions> {
        self.overnight_conventions.as_ref()
    }

    /// Returns the option payoff, when present.
    #[must_use]
    pub const fn payoff(&self) -> Option<&PayoffOps> {
        self.payoff.as_ref()
    }

    /// Reconstructs an equivalent numeric coupon from reported contractual terms.
    /// The supplied fixing may be replaced when repricing at another market date.
    ///
    /// # Errors
    /// Rejects incomplete terms, unavailable rate index conventions or invalid
    /// overnight conventions.
    pub fn to_coupon(&self, payment_date: Date, fixing: Option<f64>) -> Result<CashflowType<f64>> {
        if let Some(index) = &self.market_index {
            if let Some(payoff) = &self.payoff {
                let mut coupon = OptionEmbeddedCoupon::new(
                    self.notional,
                    index.clone(),
                    self.spread.unwrap_or(0.0),
                    self.accrual_start,
                    self.accrual_end,
                    payment_date,
                    payoff.clone(),
                )
                .with_day_counter(self.day_counter);
                if let Some(date) = self.fixing_date {
                    coupon.set_fixing_date(date);
                }
                if let Some(fixing) = fixing {
                    coupon.set_fixing(fixing);
                }
                return Ok(CashflowType::OptionEmbeddedCoupon(coupon));
            }
            let mut coupon = FloatingRateCoupon::new(
                self.notional,
                self.spread.unwrap_or(0.0),
                index.clone(),
                self.accrual_start,
                self.accrual_end,
                payment_date,
            )?
            .with_day_counter(self.day_counter);
            if let Some(date) = self.fixing_date {
                coupon.set_fixing_date(date);
            }
            if let Some(conventions) = &self.overnight_conventions {
                coupon.set_overnight_conventions(conventions.clone())?;
            }
            if let Some(fixing) = fixing {
                coupon.set_fixing(fixing);
            }
            Ok(CashflowType::FloatingRateCoupon(coupon))
        } else {
            let rate = self
                .rate
                .ok_or_else(|| QSError::ValueNotSetErr("Fixed coupon rate".into()))?;
            let coupon = FixedRateCoupon::new(
                self.notional,
                Box::new(InterestRate::new(
                    rate,
                    Compounding::Simple,
                    Frequency::Annual,
                    self.day_counter,
                )),
                self.accrual_start,
                self.accrual_end,
                payment_date,
            );
            Ok(CashflowType::FixedRateCoupon(coupon))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CouponDetails;
    use crate::{
        indices::marketindex::MarketIndex,
        instruments::cashflows::{
            cashflow::Cashflow, cashflowtype::CashflowType, payoffops::PayoffOps,
        },
        rates::{compounding::Compounding, interestrate::RateDefinition},
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::{QSError, Result},
    };

    #[test]
    fn implied_rates_use_actual_growth_accrual_dates_and_requested_conventions() -> Result<()> {
        let start = Date::new(2026, 1, 15);
        let end = Date::new(2027, 1, 15);
        let payment = Date::new(2027, 1, 17);
        let capped = CouponDetails::new(start, end, 100.0, DayCounter::Actual360)
            .with_floating_rate(MarketIndex::SOFR, 0.001)
            .with_payoff(PayoffOps::Min(
                Box::new(PayoffOps::Index),
                Box::new(PayoffOps::Const(0.04)),
            ));
        let fixed =
            CouponDetails::new(start, end, -200.0, DayCounter::Actual360).with_fixed_rate(-0.03);
        let CashflowType::OptionEmbeddedCoupon(option) = capped.to_coupon(payment, Some(0.10))?
        else {
            return Err(QSError::InvalidValueErr("Expected a capped coupon".into()));
        };
        let CashflowType::FixedRateCoupon(coupon) = fixed.to_coupon(payment, None)? else {
            return Err(QSError::InvalidValueErr("Expected a fixed coupon".into()));
        };
        let capped_interest = option.amount()?;
        for (details, interest) in [(&capped, capped_interest), (&fixed, coupon.amount()?)] {
            let growth = 1.0 + interest / details.notional();
            for day_counter in [DayCounter::Actual360, DayCounter::Actual365] {
                for compounding in [
                    Compounding::Simple,
                    Compounding::Compounded,
                    Compounding::Continuous,
                    Compounding::SimpleThenCompounded,
                    Compounding::CompoundedThenSimple,
                ] {
                    let convention =
                        RateDefinition::new(day_counter, compounding, Frequency::Semiannual);
                    let rate = details.implied_rate(interest, convention)?;
                    assert_eq!(rate.rate_definition(), convention);
                    assert!((rate.compound_factor(start, end) - growth).abs() < 1e-12);
                }
            }
        }
        let actual360 = capped.implied_rate(capped_interest, RateDefinition::default())?;
        let actual365 = capped.implied_rate(
            capped_interest,
            RateDefinition::new(
                DayCounter::Actual365,
                Compounding::Simple,
                Frequency::Annual,
            ),
        )?;
        assert!(actual365.rate() > actual360.rate());
        assert!((actual360.rate() - 0.041).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn invalid_implied_rate_inputs_are_rejected() {
        let convention = RateDefinition::default();
        let coupon = CouponDetails::new(
            Date::new(2026, 1, 15),
            Date::new(2027, 1, 15),
            100.0,
            DayCounter::Actual360,
        )
        .with_fixed_rate(0.04);
        for notional in [0.0, f64::NAN, f64::INFINITY] {
            let invalid = CouponDetails::new(
                coupon.accrual_start(),
                coupon.accrual_end(),
                notional,
                coupon.day_counter(),
            );
            assert!(invalid.implied_rate(1.0, convention).is_err());
        }
        for amount in [f64::NAN, f64::INFINITY, -100.0, -101.0] {
            assert!(coupon.implied_rate(amount, convention).is_err());
        }
        let mut invalid = coupon.clone();
        invalid.accrual_end = invalid.accrual_start;
        assert!(invalid.implied_rate(1.0, convention).is_err());
        for frequency in [
            Frequency::NoFrequency,
            Frequency::Once,
            Frequency::OtherFrequency,
        ] {
            assert!(coupon
                .implied_rate(
                    1.0,
                    RateDefinition::new(DayCounter::Actual360, Compounding::Compounded, frequency)
                )
                .is_err());
        }
    }
}
