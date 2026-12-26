use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::{
    ad::{scalar::Scalar, Recorded},
    indices::marketindex::MarketIndex,
    instruments::{
        cashflows::{
            cashflow::Cashflow,
            coupons::{accrual_fraction, LinearCoupon},
        },
        rates::oisconventions::{OvernightAveraging, OvernightCouponConventions},
    },
    rates::interestrate::InterestRate,
    time::{
        calendars::traits::IsCalendar,
        date::Date,
        daycounter::DayCounter,
        enums::{BusinessDayConvention, TimeUnit},
        period::Period,
    },
    utils::errors::{QSError, Result},
};

/// A [`FloatingRateCoupon`] represents a cash flow from a floating-rate bond or loan,
/// where the interest rate is determined by a market index plus a spread.
///
/// Amount is `notional * (fixing + spread) * accrual_year_fraction`.
/// Construction leaves the fixing unset and does not install overnight
/// observation conventions. The default accrual day count comes from index
/// metadata, falling back to Actual360 when that metadata is unavailable.
/// `overnight_rate()` computes an equivalent fixing; callers must install it
/// before requesting the coupon amount.
#[derive(Debug, Serialize, Deserialize)]
pub struct FloatingRateCoupon<T: Scalar> {
    notional: f64,
    spread: T,
    #[serde(skip)]
    fixing: RwLock<Option<T>>,
    index: MarketIndex,
    start_date: Date,
    end_date: Date,
    payment_date: Date,
    day_counter: DayCounter,
    #[serde(default)]
    fixing_date: Option<Date>,
    #[serde(default)]
    overnight_conventions: Option<OvernightCouponConventions>,
}

#[allow(clippy::unwrap_used)]
impl<T> Clone for FloatingRateCoupon<T>
where
    T: Scalar,
{
    fn clone(&self) -> Self {
        let mut coupon = Self::new(
            self.notional,
            self.spread,
            self.index.clone(),
            self.start_date,
            self.end_date,
            self.payment_date,
        );
        coupon
            .overnight_conventions
            .clone_from(&self.overnight_conventions);
        coupon.day_counter = self.day_counter;
        coupon.fixing_date = self.fixing_date;
        let value = *self.fixing.read().unwrap();
        if let Some(fixing) = value {
            coupon.set_fixing(fixing);
        }
        coupon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coupon(start: Date, end: Date, spread: f64) -> FloatingRateCoupon<f64> {
        let mut coupon =
            FloatingRateCoupon::new(1.0, spread, MarketIndex::SOFR, start, end, end + 2);
        coupon
            .set_overnight_conventions(OvernightCouponConventions::default())
            .unwrap();
        coupon
    }

    #[test]
    fn cdi_historical_fixings_compound_effective_annual_rates() {
        let start = Date::new(2026, 1, 9);
        let end = Date::new(2026, 1, 13);
        let mut coupon = FloatingRateCoupon::new(1.0, 0.0, MarketIndex::CDI, start, end, end);
        coupon
            .set_overnight_conventions(OvernightCouponConventions::default())
            .unwrap();
        let rate = coupon
            .overnight_rate(end, |_| panic!("fully realized"), |_| Ok(Some(0.15)))
            .unwrap();
        coupon.set_fixing(rate);
        assert!((coupon.amount().unwrap() - (1.15_f64.powf(2.0 / 252.0) - 1.0)).abs() < 1e-14);
    }

    #[test]
    fn overnight_weekend_and_partial_realization() {
        let start = Date::new(2026, 1, 2);
        let monday = Date::new(2026, 1, 5);
        let end = Date::new(2026, 1, 6);
        let coupon = coupon(start, end, 0.001);
        let rate = coupon
            .overnight_rate(
                monday,
                |date| {
                    Ok(if date == monday {
                        1.0
                    } else if date == end {
                        0.9998
                    } else {
                        panic!("unexpected forecast date")
                    })
                },
                |date| Ok((date == start).then_some(0.04)),
            )
            .unwrap();
        coupon.set_fixing(rate);
        let expected = (1.0 + 0.04 * 3.0 / 360.0) / 0.9998 - 1.0 + 0.001 * 4.0 / 360.0;
        assert!((coupon.amount().unwrap() - expected).abs() < 1e-14);
    }

    #[test]
    fn overnight_holiday_uses_previous_business_day_fixing() {
        let start = Date::new(2026, 10, 9);
        let end = Date::new(2026, 10, 13);
        let coupon = coupon(start, end, 0.0);
        let rate = coupon
            .overnight_rate(
                end,
                |_| panic!("fully realized coupon"),
                |date| {
                    assert_eq!(date, start);
                    Ok(Some(0.04))
                },
            )
            .unwrap();
        assert!((rate - 0.04).abs() < 1e-12);
    }

    #[test]
    fn overnight_requires_all_historical_fixings() {
        let coupon = coupon(Date::new(2026, 1, 2), Date::new(2026, 1, 6), 0.0);
        assert!(coupon
            .overnight_rate(Date::new(2026, 1, 5), |_| Ok(1.0), |_| Ok(None))
            .is_err());
    }

    #[test]
    fn overnight_future_daily_product_matches_telescoping() {
        let start = Date::new(2026, 1, 2);
        let end = Date::new(2026, 2, 2);
        let mut coupon = coupon(start, end, 0.0);
        let discount = |date| Ok((-0.04 * DayCounter::Actual365.year_fraction(start, date)).exp());
        let rate = coupon
            .overnight_rate(start, discount, |_| Ok(None))
            .unwrap();
        coupon
            .set_overnight_conventions(
                OvernightCouponConventions::new().with_compound_spread_daily(true),
            )
            .unwrap();
        let daily = coupon
            .overnight_rate(start, discount, |_| Ok(None))
            .unwrap();
        assert!((rate - daily).abs() < 1e-12);
    }

    #[test]
    fn overnight_today_projects_even_when_a_fixing_is_available() {
        let start = Date::new(2026, 1, 2);
        let end = Date::new(2026, 1, 5);
        let coupon = coupon(start, end, 0.0);
        let projected = coupon
            .overnight_rate(
                start,
                |date| Ok((-0.04 * DayCounter::Actual360.year_fraction(start, date)).exp()),
                |_| Ok(Some(0.03)),
            )
            .unwrap();
        let tau = DayCounter::Actual360.year_fraction(start, end);
        assert!((projected - ((0.04 * tau).exp() - 1.0) / tau).abs() < 1e-12);
    }

    #[test]
    fn overnight_lookback_shift_and_lockout() {
        let start = Date::new(2026, 1, 5);
        let end = Date::new(2026, 1, 8);
        let mut coupon = coupon(start, end, 0.0);
        let fixings = |date| {
            Ok(Some(if date == Date::new(2026, 1, 2) {
                0.03
            } else {
                0.05
            }))
        };
        coupon
            .set_overnight_conventions(OvernightCouponConventions::new().with_lookback_days(1))
            .unwrap();
        let unshifted = coupon
            .overnight_rate(end, |_| panic!("realized"), fixings)
            .unwrap();
        let expected =
            ((1.0 + 0.03 / 360.0) * (1.0 + 0.05_f64 / 360.0).powi(2) - 1.0) / (3.0 / 360.0);
        assert!((unshifted - expected).abs() < 1e-12);
        coupon
            .set_overnight_conventions(
                OvernightCouponConventions::new()
                    .with_lookback_days(1)
                    .with_observation_shift(true),
            )
            .unwrap();
        let shifted = coupon
            .overnight_rate(end, |_| panic!("realized"), fixings)
            .unwrap();
        let expected_shifted =
            ((1.0 + 0.03 * 3.0 / 360.0) * (1.0 + 0.05_f64 / 360.0).powi(2) - 1.0) / (5.0 / 360.0);
        assert!((shifted - expected_shifted).abs() < 1e-12);
        coupon
            .set_overnight_conventions(
                OvernightCouponConventions::new()
                    .with_lookback_days(1)
                    .with_lockout_days(2),
            )
            .unwrap();
        let locked = coupon
            .overnight_rate(end, |_| panic!("realized"), fixings)
            .unwrap();
        assert!((locked - ((1.0 + 0.03_f64 / 360.0).powi(3) - 1.0) / (3.0 / 360.0)).abs() < 1e-12);
    }

    #[test]
    fn overnight_arithmetic_and_compounded_spread() {
        let start = Date::new(2026, 1, 5);
        let end = Date::new(2026, 1, 7);
        let mut coupon = coupon(start, end, 0.01);
        coupon
            .set_overnight_conventions(
                OvernightCouponConventions::new().with_averaging(OvernightAveraging::Simple),
            )
            .unwrap();
        let average = coupon
            .overnight_rate(
                end,
                |_| panic!("realized"),
                |date| Ok(Some(if date == start { 0.03 } else { 0.05 })),
            )
            .unwrap();
        assert!((average - 0.04).abs() < 1e-14);
        coupon
            .set_overnight_conventions(
                OvernightCouponConventions::new().with_compound_spread_daily(true),
            )
            .unwrap();
        let compounded = coupon
            .overnight_rate(end, |_| panic!("realized"), |_| Ok(Some(0.03)))
            .unwrap();
        coupon.set_fixing(compounded);
        assert!(
            (coupon.amount().unwrap() - ((1.0 + 0.04_f64 / 360.0).powi(2) - 1.0)).abs() < 1e-14
        );
        let converted: FloatingRateCoupon<Recorded> = coupon.clone().into();
        assert_eq!(
            converted.overnight_conventions(),
            coupon.overnight_conventions()
        );
    }
}

impl<T> FloatingRateCoupon<T>
where
    T: Scalar,
{
    /// Creates a new [`FloatingRateCoupon`].
    pub fn new(
        notional: f64,
        spread: T,
        index: MarketIndex,
        start_date: Date,
        end_date: Date,
        payment_date: Date,
    ) -> Self {
        let day_counter = index
            .rate_index_details()
            .map_or(DayCounter::Actual360, |details| {
                details.rate_definition().day_counter()
            });

        Self {
            notional,
            spread,
            fixing: RwLock::new(None),
            index,
            start_date,
            end_date,
            payment_date,
            day_counter,
            overnight_conventions: None,
            fixing_date: None,
        }
    }

    /// Sets the contractual term-rate reset date, independently of accrual dates.
    #[must_use]
    pub const fn with_fixing_date(mut self, date: Date) -> Self {
        self.fixing_date = Some(date);
        self
    }

    /// Installs the contractual reset date while resolving an existing coupon.
    pub const fn set_fixing_date(&mut self, date: Date) {
        self.fixing_date = Some(date);
    }

    /// Returns the contractual term-rate fixing date, defaulting to accrual start.
    #[must_use]
    pub fn fixing_date(&self) -> Date {
        self.fixing_date.unwrap_or(self.start_date)
    }

    /// Uses a contractual accrual day counter independently of the index quote.
    #[must_use]
    pub const fn with_day_counter(mut self, day_counter: DayCounter) -> Self {
        self.day_counter = day_counter;
        self
    }

    /// Sets contractual accrual without changing the index quoting convention.
    pub const fn set_day_counter(&mut self, day_counter: DayCounter) {
        self.day_counter = day_counter;
    }

    /// Installs explicit overnight observation conventions.
    ///
    /// # Errors
    /// Rejects negative observation lookbacks and term-rate indices.
    pub fn set_overnight_conventions(
        &mut self,
        conventions: OvernightCouponConventions,
    ) -> Result<()> {
        if conventions.lookback_days() < 0 || !self.index.rate_index_details()?.is_in_arrears() {
            return Err(QSError::InvalidValueErr(
                "Invalid overnight coupon conventions or index".into(),
            ));
        }
        self.overnight_conventions = Some(conventions);
        Ok(())
    }

    /// Returns overnight observation conventions, when this is an OIS coupon.
    pub const fn overnight_conventions(&self) -> Option<&OvernightCouponConventions> {
        self.overnight_conventions.as_ref()
    }

    /// Business-day observations required strictly before the valuation date.
    ///
    /// # Errors
    /// Rejects invalid overnight conventions or lockout lengths.
    pub fn overnight_fixing_dates(&self, evaluation_date: Date) -> Result<Vec<Date>> {
        let conventions = self
            .overnight_conventions
            .as_ref()
            .ok_or_else(|| QSError::InvalidValueErr("Not an overnight coupon".into()))?;
        if self.start_date > evaluation_date && conventions.lookback_days() == 0 {
            return Ok(Vec::new());
        }
        let periods = self.overnight_periods(conventions)?;
        let mut dates = Vec::new();
        for position in 0..periods.len() {
            let observation_position = if conventions.lockout_days() > 0
                && position >= periods.len() - conventions.lockout_days()
            {
                periods.len() - conventions.lockout_days() - 1
            } else {
                position
            };
            let date = periods[observation_position].0;
            if date < evaluation_date && dates.last() != Some(&date) {
                dates.push(date);
            }
        }
        Ok(dates)
    }

    /// Builds overnight observation periods using the index calendar and coupon conventions.
    fn overnight_periods(
        &self,
        conventions: &OvernightCouponConventions,
    ) -> Result<Vec<(Date, Date, f64)>> {
        let calendar = self.index.rate_index_details()?.calendar();
        let mut periods = Vec::new();
        let mut value_date =
            calendar.adjust(self.start_date, Some(BusinessDayConvention::Preceding));
        while value_date < self.end_date {
            let next = calendar.advance(value_date, Period::new(1, TimeUnit::Days), None, false)?;
            let observation = calendar.advance(
                value_date,
                Period::new(-conventions.lookback_days(), TimeUnit::Days),
                None,
                false,
            )?;
            let observation_end = calendar.advance(
                next,
                Period::new(-conventions.lookback_days(), TimeUnit::Days),
                None,
                false,
            )?;
            let weight = if conventions.observation_shift() {
                self.day_counter.year_fraction(observation, observation_end)
            } else {
                self.day_counter
                    .year_fraction(value_date.max(self.start_date), next.min(self.end_date))
            };
            periods.push((observation, observation_end, weight));
            value_date = next;
        }
        if periods.is_empty()
            || (conventions.lockout_days() >= periods.len() && conventions.lockout_days() != 0)
        {
            return Err(QSError::InvalidValueErr(
                "Overnight lockout must be shorter than the coupon".into(),
            ));
        }
        Ok(periods)
    }

    /// Resolves a daily overnight coupon to the equivalent fixing used by `amount`.
    /// Known fixings use business-day intervals; future standard coupons telescope.
    /// The fixing callback returns `None` only when a fixing is unavailable.
    ///
    /// # Errors
    /// Rejects missing historical observations and invalid accrual or lockout periods.
    pub fn overnight_rate(
        &self,
        evaluation_date: Date,
        discount_factor: impl FnMut(Date) -> Result<T>,
        fixing: impl FnMut(Date) -> Result<Option<f64>>,
    ) -> Result<T> {
        self.overnight_rate_with_fixing_policy(evaluation_date, true, discount_factor, fixing)
    }

    /// Resolves overnight accrual with an explicit historical fixing policy.
    /// False projects every observation, including historical periods.
    ///
    /// # Errors
    /// Rejects missing anchored observations and invalid overnight periods.
    pub fn overnight_rate_with_fixing_policy(
        &self,
        evaluation_date: Date,
        anchor_fixings: bool,
        mut discount_factor: impl FnMut(Date) -> Result<T>,
        mut fixing: impl FnMut(Date) -> Result<Option<f64>>,
    ) -> Result<T> {
        let conventions = self
            .overnight_conventions
            .as_ref()
            .ok_or_else(|| QSError::InvalidValueErr("Not an overnight coupon".into()))?;
        let calendar = self.index.rate_index_details()?.calendar();
        let tau = self
            .day_counter
            .year_fraction(self.start_date, self.end_date);
        if tau <= 0.0 || conventions.lookback_days() < 0 {
            return Err(QSError::InvalidValueErr(
                "Invalid overnight accrual period or lookback".into(),
            ));
        }
        if (self.start_date >= evaluation_date || !anchor_fixings)
            && conventions.lookback_days() == 0
            && conventions.lockout_days() == 0
            && conventions.averaging() == OvernightAveraging::Compound
            && !conventions.compound_spread_daily()
            && calendar.is_business_day(&self.start_date)
            && calendar.is_business_day(&self.end_date)
        {
            return Ok(discount_factor(self.start_date)?
                .div_val(discount_factor(self.end_date)?)
                .sub_val(T::one())
                .div_val(T::scalar(tau)));
        }
        let periods = self.overnight_periods(conventions)?;
        let rate_tau = if conventions.observation_shift() {
            periods.iter().map(|period| period.2).sum()
        } else {
            tau
        };
        let mut compound = T::scalar(1.0);
        let mut accumulated = T::scalar(0.0);
        for (position, &(_, _, weight)) in periods.iter().enumerate() {
            let observation_position = if conventions.lockout_days() > 0
                && position >= periods.len() - conventions.lockout_days()
            {
                periods.len() - conventions.lockout_days() - 1
            } else {
                position
            };
            let (observation, observation_end, _) = periods[observation_position];
            let known = if anchor_fixings && observation < evaluation_date {
                fixing(observation)?
            } else {
                None
            };
            let rate = if let Some(rate) = known {
                // Historical fixings use the index's own quoting convention.
                // In particular, CDI is an effective annual Business/252 rate.
                let definition = self.index.rate_index_details()?.rate_definition();
                let observation_tau = self.day_counter.year_fraction(observation, observation_end);
                let simple_rate =
                    if definition.compounding() == crate::rates::compounding::Compounding::Simple {
                        rate * definition
                            .day_counter()
                            .year_fraction(observation, observation_end)
                            / observation_tau
                    } else {
                        let factor = InterestRate::<f64>::from_rate_definition(rate, definition)
                            .compound_factor(observation, observation_end);
                        (factor - 1.0) / observation_tau
                    };
                T::scalar(simple_rate)
            } else if anchor_fixings && observation < evaluation_date {
                return Err(QSError::NotFoundErr(format!(
                    "Missing {} overnight fixing for {observation}",
                    self.index
                )));
            } else {
                discount_factor(observation)?
                    .div_val(discount_factor(observation_end)?)
                    .sub_val(T::one())
                    .div_val(T::scalar(
                        self.day_counter.year_fraction(observation, observation_end),
                    ))
            };
            accumulated = accumulated.add_val(rate.mul_val(T::scalar(weight)));
            let daily_rate = if conventions.compound_spread_daily() {
                rate.add_val(self.spread)
            } else {
                rate
            };
            compound = compound.mul_val(T::one().add_val(daily_rate.mul_val(T::scalar(weight))));
        }
        Ok(match conventions.averaging() {
            OvernightAveraging::Simple => accumulated.div_val(T::scalar(rate_tau)),
            OvernightAveraging::Compound => {
                let rate = compound.sub_val(T::one()).div_val(T::scalar(rate_tau));
                if conventions.compound_spread_daily() {
                    rate.sub_val(self.spread)
                } else {
                    rate
                }
            }
        })
    }

    /// Sets the fixing for the coupon.
    ///
    /// # Panics
    /// Panics if the fixing lock has been poisoned by a panic while held for writing.
    #[allow(clippy::unwrap_used)]
    pub fn set_fixing(&self, fixing: T) {
        *self.fixing.write().unwrap() = Some(fixing);
    }

    /// Returns the market index associated with this floating rate coupon.
    pub const fn market_index(&self) -> &MarketIndex {
        &self.index
    }

    /// Returns the spread applied to this coupon.
    pub const fn spread(&self) -> T {
        self.spread
    }

    /// Returns the fixing value if set.
    ///
    /// # Panics
    /// Panics if the fixing lock has been poisoned by a panic while held for writing.
    #[allow(clippy::unwrap_used)]
    pub fn fixing(&self) -> Option<T> {
        *self.fixing.read().unwrap()
    }

    /// Returns the day counter used for year fraction calculations.
    pub const fn day_counter(&self) -> DayCounter {
        self.day_counter
    }

    /// Contractual principal; it is not an AD input.
    #[must_use]
    pub const fn notional(&self) -> f64 {
        self.notional
    }

    /// Contractual payment date, independent of the rate scalar type.
    #[must_use]
    pub const fn payment_date(&self) -> Date {
        self.payment_date
    }

    /// Returns the accrual start date.
    pub const fn accrual_start_date(&self) -> Date {
        self.start_date
    }

    /// Returns the accrual end date.
    pub const fn accrual_end_date(&self) -> Date {
        self.end_date
    }
}

#[allow(clippy::unwrap_used)] // RwLock poisoning is unrecoverable
impl Cashflow<f64> for FloatingRateCoupon<f64> {
    /// Calculates the contractual cashflow amount with its scalar dependencies.
    fn amount(&self) -> Result<f64> {
        let fixing = self
            .fixing
            .read()
            .unwrap()
            .ok_or_else(|| QSError::InvalidValueErr("Fixing not set".into()))?;
        let year_fraction = self
            .day_counter
            .year_fraction(self.start_date, self.end_date);
        Ok((fixing + self.spread) * (year_fraction * self.notional))
    }

    fn payment_date(&self) -> Date {
        self.payment_date
    }
}

#[allow(clippy::unwrap_used)] // RwLock poisoning is unrecoverable
impl LinearCoupon<f64> for FloatingRateCoupon<f64> {
    /// Calculates the coupon accrual at the requested date.
    fn accrued_amount(&self, start_date: Date, end_date: Date) -> Result<f64> {
        let year_fraction = accrual_fraction(
            self.day_counter,
            self.start_date,
            self.end_date,
            start_date,
            end_date,
        )?;
        if year_fraction == 0.0 {
            return Ok(0.0);
        }
        if self.overnight_conventions().is_some()
            && (start_date > self.start_date || end_date < self.end_date)
        {
            return Err(QSError::InvalidValueErr(
                "Partial overnight accrual requires daily observation amounts".into(),
            ));
        }
        let fixing = self
            .fixing()
            .ok_or_else(|| QSError::InvalidValueErr("Fixing not set".into()))?;
        Ok((fixing + self.spread) * (year_fraction * self.notional))
    }

    fn accrual_start_date(&self) -> Date {
        self.start_date
    }

    fn accrual_end_date(&self) -> Date {
        self.end_date
    }

    fn notional(&self) -> f64 {
        self.notional
    }
}

#[allow(clippy::unwrap_used)] // RwLock poisoning is unrecoverable
impl Cashflow<Recorded> for FloatingRateCoupon<Recorded> {
    /// Calculates the contractual cashflow amount with its scalar dependencies.
    fn amount(&self) -> Result<Recorded> {
        let fixing = self
            .fixing
            .read()
            .unwrap()
            .ok_or_else(|| QSError::InvalidValueErr("Fixing not set".into()))?;
        let year_fraction = self
            .day_counter
            .year_fraction(self.start_date, self.end_date);
        Ok((fixing + self.spread) * Recorded::new(year_fraction * self.notional))
    }

    fn payment_date(&self) -> Date {
        self.payment_date
    }
}

#[allow(clippy::unwrap_used)] // RwLock poisoning is unrecoverable
impl LinearCoupon<Recorded> for FloatingRateCoupon<Recorded> {
    /// Calculates the coupon accrual at the requested date.
    fn accrued_amount(&self, start_date: Date, end_date: Date) -> Result<Recorded> {
        let year_fraction = accrual_fraction(
            self.day_counter,
            self.start_date,
            self.end_date,
            start_date,
            end_date,
        )?;
        if year_fraction == 0.0 {
            return Ok(Recorded::zero());
        }
        if self.overnight_conventions().is_some()
            && (start_date > self.start_date || end_date < self.end_date)
        {
            return Err(QSError::InvalidValueErr(
                "Partial overnight accrual requires daily observation amounts".into(),
            ));
        }
        let fixing = self
            .fixing
            .read()
            .unwrap()
            .ok_or_else(|| QSError::InvalidValueErr("Fixing not set".into()))?;
        Ok((fixing + self.spread) * Recorded::new(year_fraction * self.notional))
    }

    fn accrual_start_date(&self) -> Date {
        self.start_date
    }

    fn accrual_end_date(&self) -> Date {
        self.end_date
    }

    fn notional(&self) -> f64 {
        self.notional
    }
}

impl From<FloatingRateCoupon<f64>> for FloatingRateCoupon<Recorded> {
    /// Records the spread and any available index fixing as separate rates.
    /// A spread of `0.0025` adds 25 basis points to the fixing. The conversion
    /// preserves notional, index, day count, overnight conventions and all
    /// fixing, accrual and payment dates.
    fn from(value: FloatingRateCoupon<f64>) -> Self {
        let fixing = value.fixing();
        let mut coupon = Self::new(
            value.notional,
            Recorded::new(value.spread.value()),
            value.index,
            value.start_date,
            value.end_date,
            value.payment_date,
        );
        coupon.overnight_conventions = value.overnight_conventions;
        coupon.day_counter = value.day_counter;
        coupon.fixing_date = value.fixing_date;
        if let Some(fixing) = fixing {
            coupon.set_fixing(Recorded::new(fixing.value()));
        }
        coupon
    }
}

#[allow(clippy::unwrap_used)] // RwLock poisoning is unrecoverable
impl From<FloatingRateCoupon<Recorded>> for FloatingRateCoupon<f64> {
    /// Extracts the decimal spread and optional fixing without derivatives.
    /// An unset fixing remains unset. The notional, index, day count, overnight
    /// conventions and fixing, accrual and payment dates remain unchanged.
    fn from(value: FloatingRateCoupon<Recorded>) -> Self {
        let fixing = value.fixing();
        let mut coupon = Self::new(
            value.notional,
            value.spread.value(),
            value.index,
            value.start_date,
            value.end_date,
            value.payment_date,
        );
        coupon.overnight_conventions = value.overnight_conventions;
        coupon.day_counter = value.day_counter;
        coupon.fixing_date = value.fixing_date;
        if let Some(fixing) = fixing {
            coupon.set_fixing(fixing.value());
        }
        coupon
    }
}
