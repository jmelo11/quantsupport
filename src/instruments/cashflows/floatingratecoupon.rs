//! Index fixings, overnight averaging and accrued floating interest.

use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::{
    ad::{scalar::Scalar, Recorded},
    core::marketdatahandling::fixingrequest::FixingRequest,
    indices::marketindex::MarketIndex,
    instruments::{
        cashflows::{cashflow::Cashflow, coupons::LinearCoupon},
        rates::oisconventions::{OvernightAveraging, OvernightCouponConventions},
    },
    rates::{compounding::Compounding, interestrate::InterestRate},
    time::{
        calendars::traits::IsCalendar,
        date::Date,
        daycounter::DayCounter,
        enums::{BusinessDayConvention, TimeUnit},
        period::Period,
    },
    utils::errors::{QSError, Result},
};

/// Interest payment on a floating-rate bond, loan or swap leg.
///
/// The payment equals `notional * (fixing + spread) * accrual_year_fraction`.
/// The index sets the initial day count, which the contract can override.
/// Supply the fixing before requesting the amount. For an overnight coupon,
/// set the observation conventions and use [`Self::overnight_rate`] to
/// calculate the equivalent fixing from daily rates.
#[derive(Debug, Serialize, Deserialize)]
pub struct FloatingRateCoupon<T: Scalar> {
    notional: f64,
    spread: T,
    #[serde(default)]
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

impl<T> Clone for FloatingRateCoupon<T>
where
    T: Scalar,
{
    fn clone(&self) -> Self {
        Self {
            notional: self.notional,
            spread: self.spread,
            fixing: RwLock::new(self.fixing()),
            index: self.index.clone(),
            start_date: self.start_date,
            end_date: self.end_date,
            payment_date: self.payment_date,
            day_counter: self.day_counter,
            fixing_date: self.fixing_date,
            overnight_conventions: self.overnight_conventions.clone(),
        }
    }
}

impl<T> FloatingRateCoupon<T>
where
    T: Scalar,
{
    /// Creates an unfixed coupon accruing from `start_date` to `end_date`
    /// on the index day count. The annual spread is a decimal rate.
    ///
    /// # Errors
    /// Returns the index error if the market index lacks interest rate conventions.
    pub fn new(
        notional: f64,
        spread: T,
        index: MarketIndex,
        start_date: Date,
        end_date: Date,
        payment_date: Date,
    ) -> Result<Self> {
        let day_counter = index.rate_index_details()?.rate_definition().day_counter();

        Ok(Self {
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
        })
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

    /// Requests the term reset or the daily observations of an overnight coupon
    /// on the leg's projection index. A publication dated today is optional.
    ///
    /// # Errors
    /// Rejects inconsistent overnight conventions or lockout lengths.
    pub fn rate_fixing_requests(
        &self,
        index: &MarketIndex,
        evaluation_date: Date,
        anchor_fixings: bool,
    ) -> Result<Vec<FixingRequest>> {
        if !anchor_fixings {
            return Ok(Vec::new());
        }
        let request = |date| FixingRequest::for_rate(index, date, evaluation_date, anchor_fixings);
        if self.overnight_conventions.is_some() {
            return Ok(self
                .overnight_fixing_dates(evaluation_date)?
                .into_iter()
                .filter_map(request)
                .collect());
        }
        Ok(request(self.fixing_date()).into_iter().collect())
    }

    /// Business-day observations through the valuation date, including today's
    /// optional publication. A lockout can repeat the last fixing.
    ///
    /// # Errors
    /// Rejects invalid overnight conventions or lockout lengths.
    pub fn overnight_fixing_dates(&self, evaluation_date: Date) -> Result<Vec<Date>> {
        let conventions = self
            .overnight_conventions
            .as_ref()
            .ok_or_else(|| QSError::InvalidValueErr("Not an overnight coupon".into()))?;
        // A Saturday accrual can already depend on Friday's publication.
        if self.start_date > evaluation_date
            && conventions.lookback_days() == 0
            && self
                .index
                .rate_index_details()?
                .calendar()
                .is_business_day(&self.start_date)
        {
            return Ok(Vec::new());
        }
        let periods = self.overnight_periods(conventions)?;
        let mut dates = Vec::new();
        for (date, _, _) in periods {
            if date <= evaluation_date && dates.last() != Some(&date) {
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
        // A lockout repeats the last eligible observation and retains each
        // accrual day's weight. Both the market request and the coupon consume
        // this schedule, including days shifted across a weekend.
        if conventions.lockout_days() > 0 {
            let first_locked = periods.len() - conventions.lockout_days();
            let (last_start, last_end, _) = periods[first_locked - 1];
            for (start, end, _) in &mut periods[first_locked..] {
                *start = last_start;
                *end = last_end;
            }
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
        if (self.start_date > evaluation_date || !anchor_fixings)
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
        for (observation, observation_end, weight) in periods {
            let known = match FixingRequest::for_rate(
                &self.index,
                observation,
                evaluation_date,
                anchor_fixings,
            ) {
                Some(request) => request.check_publication(fixing(observation)?)?,
                None => None,
            };
            let rate = if let Some(rate) = known {
                // Historical fixings use the index's own quoting convention.
                // In particular, CDI is an effective annual Business/252 rate.
                let definition = self.index.rate_index_details()?.rate_definition();
                let observation_tau = self.day_counter.year_fraction(observation, observation_end);
                let simple_rate = if definition.compounding() == Compounding::Simple {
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

    /// Replace the contractual margin over the index while retaining reset and accrual conventions.
    #[must_use]
    pub const fn with_spread(mut self, spread: T) -> Self {
        self.spread = spread;
        self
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

impl<T: Scalar> Cashflow<T> for FloatingRateCoupon<T> {
    /// Pays interest for the full contractual accrual interval, excluding any payment lag.
    fn amount(&self) -> Result<T> {
        self.accrued_amount(self.start_date, self.end_date)
    }

    fn payment_date(&self) -> Date {
        self.payment_date
    }
}

impl<T: Scalar> LinearCoupon<T> for FloatingRateCoupon<T> {
    fn day_counter(&self) -> DayCounter {
        self.day_counter()
    }

    fn overnight_conventions(&self) -> Option<&OvernightCouponConventions> {
        self.overnight_conventions()
    }

    fn fixed_rate_or_spread(&self) -> T {
        self.spread()
    }

    fn index_reset(&self) -> Option<(&MarketIndex, Date)> {
        Some((self.market_index(), self.fixing_date()))
    }

    fn index_fixing(&self) -> Option<T> {
        self.fixing()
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
        Self {
            notional: value.notional,
            spread: Recorded::new(value.spread),
            fixing: RwLock::new(value.fixing().map(Recorded::new)),
            index: value.index,
            start_date: value.start_date,
            end_date: value.end_date,
            payment_date: value.payment_date,
            day_counter: value.day_counter,
            fixing_date: value.fixing_date,
            overnight_conventions: value.overnight_conventions,
        }
    }
}

impl From<FloatingRateCoupon<Recorded>> for FloatingRateCoupon<f64> {
    /// Extracts the decimal spread and optional fixing without derivatives.
    /// An unset fixing remains unset. The notional, index, day count, overnight
    /// conventions and fixing, accrual and payment dates remain unchanged.
    fn from(value: FloatingRateCoupon<Recorded>) -> Self {
        Self {
            notional: value.notional,
            spread: value.spread.value(),
            fixing: RwLock::new(value.fixing().as_ref().map(Recorded::value)),
            index: value.index,
            start_date: value.start_date,
            end_date: value.end_date,
            payment_date: value.payment_date,
            day_counter: value.day_counter,
            fixing_date: value.fixing_date,
            overnight_conventions: value.overnight_conventions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FloatingRateCoupon;
    use crate::{
        ad::Recorded,
        indices::marketindex::MarketIndex,
        instruments::{
            cashflows::cashflow::Cashflow,
            rates::oisconventions::{OvernightAveraging, OvernightCouponConventions},
        },
        time::{date::Date, daycounter::DayCounter},
        utils::errors::{QSError, Result},
    };

    #[test]
    fn coupon_rejects_an_index_without_rate_conventions() {
        let start = Date::new(2026, 1, 2);
        let end = Date::new(2026, 4, 2);
        let index = MarketIndex::Other("CUSTOM".into());
        assert!(matches!(
            FloatingRateCoupon::new(100.0, 0.01, index, start, end, end),
            Err(QSError::InvalidValueErr(_))
        ));
    }

    #[test]
    fn clone_and_scalar_conversions_preserve_contractual_accrual_and_fixing() -> Result<()> {
        let start = Date::new(2026, 1, 2);
        let end = Date::new(2026, 4, 2);
        let reset = Date::new(2025, 12, 30);
        let coupon = FloatingRateCoupon::new(100.0, 0.01, MarketIndex::EURIBOR3m, start, end, end)?
            .with_day_counter(DayCounter::Actual365)
            .with_fixing_date(reset);
        coupon.set_fixing(0.04);
        let snapshot = coupon.clone();
        coupon.set_fixing(0.06);
        let recorded: FloatingRateCoupon<Recorded> = snapshot.into();
        let restored: FloatingRateCoupon<f64> = recorded.into();
        assert_eq!(restored.fixing_date(), reset);
        assert_eq!(restored.day_counter(), DayCounter::Actual365);
        assert!((restored.amount()? - 100.0 * 0.05 * 90.0 / 365.0).abs() < 1e-14);
        Ok(())
    }

    fn coupon(start: Date, end: Date, spread: f64) -> Result<FloatingRateCoupon<f64>> {
        let mut coupon =
            FloatingRateCoupon::new(1.0, spread, MarketIndex::SOFR, start, end, end + 2)?;
        coupon.set_overnight_conventions(OvernightCouponConventions::default())?;
        Ok(coupon)
    }

    #[test]
    fn cdi_historical_fixings_compound_effective_annual_rates() -> Result<()> {
        let start = Date::new(2026, 1, 9);
        let end = Date::new(2026, 1, 13);
        let mut coupon = FloatingRateCoupon::new(1.0, 0.0, MarketIndex::CDI, start, end, end)?;
        coupon.set_overnight_conventions(OvernightCouponConventions::default())?;
        let rate = coupon.overnight_rate(end, |_| panic!("fully realized"), |_| Ok(Some(0.15)))?;
        coupon.set_fixing(rate);
        assert!((coupon.amount()? - (1.15_f64.powf(2.0 / 252.0) - 1.0)).abs() < 1e-14);
        Ok(())
    }

    #[test]
    fn overnight_weekend_and_partial_realization() -> Result<()> {
        let start = Date::new(2026, 1, 2);
        let monday = Date::new(2026, 1, 5);
        let end = Date::new(2026, 1, 6);
        let coupon = coupon(start, end, 0.001)?;
        let rate = coupon.overnight_rate(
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
        )?;
        coupon.set_fixing(rate);
        let expected = (1.0 + 0.04 * 3.0 / 360.0) / 0.9998 - 1.0 + 0.001 * 4.0 / 360.0;
        assert!((coupon.amount()? - expected).abs() < 1e-14);
        Ok(())
    }

    #[test]
    fn overnight_holiday_uses_previous_business_day_fixing() -> Result<()> {
        let start = Date::new(2026, 10, 9);
        let end = Date::new(2026, 10, 13);
        let coupon = coupon(start, end, 0.0)?;
        let rate = coupon.overnight_rate(
            end,
            |_| panic!("fully realized coupon"),
            |date| {
                assert_eq!(date, start);
                Ok(Some(0.04))
            },
        )?;
        assert!((rate - 0.04).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn overnight_today_uses_a_publication_only_if_anchored() -> Result<()> {
        let start = Date::new(2026, 1, 15);
        let coupon = coupon(start, start + 1, 0.0)?;
        let published =
            coupon.overnight_rate(start, |_| panic!("published"), |_| Ok(Some(0.06)))?;
        assert!((published - 0.06).abs() < 1e-12);
        let projected = coupon.overnight_rate_with_fixing_policy(
            start,
            false,
            |_| Ok(1.0),
            |_| panic!("projection only"),
        )?;
        assert!(projected.abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn overnight_weekend_start_requests_the_preceding_friday() -> Result<()> {
        let friday = Date::new(2026, 1, 2);
        let coupon = coupon(friday + 1, friday + 3, 0.0)?;
        assert_eq!(coupon.overnight_fixing_dates(friday - 1)?, [] as [Date; 0]);
        let published = coupon.overnight_fixing_dates(friday)?;
        assert_eq!(published, vec![friday]);
        let observed = coupon.overnight_rate(
            friday,
            |_| panic!("already published"),
            |date| Ok(published.contains(&date).then_some(0.06)),
        )?;
        assert!((observed - 0.06).abs() < 1e-12);
        assert!(coupon
            .overnight_rate(friday, |_| Ok(1.0), |_| Ok(Some(f64::NAN)))
            .is_err());
        assert!(coupon
            .overnight_rate(friday + 1, |_| Ok(1.0), |_| Ok(None))
            .is_err());
        let negative = coupon.overnight_rate(friday, |_| Ok(1.0), |_| Ok(Some(-0.005)))?;
        assert!((negative + 0.005).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn overnight_requires_all_historical_fixings() -> Result<()> {
        let coupon = coupon(Date::new(2026, 1, 2), Date::new(2026, 1, 6), 0.0)?;
        assert!(coupon
            .overnight_rate(Date::new(2026, 1, 5), |_| Ok(1.0), |_| Ok(None))
            .is_err());
        Ok(())
    }

    #[test]
    fn overnight_future_daily_product_matches_telescoping() -> Result<()> {
        let start = Date::new(2026, 1, 2);
        let end = Date::new(2026, 2, 2);
        let mut coupon = coupon(start, end, 0.0)?;
        let discount = |date| Ok((-0.04 * DayCounter::Actual365.year_fraction(start, date)).exp());
        let rate = coupon.overnight_rate(start, discount, |_| Ok(None))?;
        coupon.set_overnight_conventions(
            OvernightCouponConventions::default().with_compound_spread_daily(true),
        )?;
        let daily = coupon.overnight_rate(start, discount, |_| Ok(None))?;
        assert!((rate - daily).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn overnight_friday_accrues_the_published_rate_over_the_weekend() -> Result<()> {
        let start = Date::new(2026, 1, 2);
        let end = Date::new(2026, 1, 5);
        let coupon = coupon(start, end, 0.0)?;
        let discount = |date| Ok((-0.04 * DayCounter::Actual360.year_fraction(start, date)).exp());
        let published = coupon.overnight_rate(start, discount, |_| Ok(Some(0.03)))?;
        assert!((published - 0.03).abs() < 1e-12);
        let projected = coupon.overnight_rate(start, discount, |_| Ok(None))?;
        let tau = DayCounter::Actual360.year_fraction(start, end);
        assert!((projected - (0.04 * tau).exp_m1() / tau).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn overnight_lookback_shift_and_lockout() -> Result<()> {
        let start = Date::new(2026, 1, 5);
        let end = Date::new(2026, 1, 8);
        let mut coupon = coupon(start, end, 0.0)?;
        let fixings = |date| {
            Ok(Some(if date == Date::new(2026, 1, 2) {
                0.03
            } else {
                0.05
            }))
        };
        coupon.set_overnight_conventions(
            OvernightCouponConventions::default().with_lookback_days(1),
        )?;
        let unshifted = coupon.overnight_rate(end, |_| panic!("realized"), fixings)?;
        let expected = f64::mul_add(1.0 + 0.03 / 360.0, (1.0 + 0.05_f64 / 360.0).powi(2), -1.0)
            / (3.0 / 360.0);
        assert!((unshifted - expected).abs() < 1e-12);
        coupon.set_overnight_conventions(
            OvernightCouponConventions::default()
                .with_lookback_days(1)
                .with_observation_shift(true),
        )?;
        let shifted = coupon.overnight_rate(end, |_| panic!("realized"), fixings)?;
        let expected_shifted = f64::mul_add(
            1.0 + 0.03 * 3.0 / 360.0,
            (1.0 + 0.05_f64 / 360.0).powi(2),
            -1.0,
        ) / (5.0 / 360.0);
        assert!((shifted - expected_shifted).abs() < 1e-12);
        coupon.set_overnight_conventions(
            OvernightCouponConventions::default()
                .with_lookback_days(1)
                .with_lockout_days(2),
        )?;
        assert_eq!(
            coupon.overnight_fixing_dates(end)?,
            vec![Date::new(2026, 1, 2)]
        );
        let locked = coupon.overnight_rate(end, |_| panic!("realized"), fixings)?;
        assert!((locked - ((1.0 + 0.03_f64 / 360.0).powi(3) - 1.0) / (3.0 / 360.0)).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn overnight_arithmetic_and_compounded_spread() -> Result<()> {
        let start = Date::new(2026, 1, 5);
        let end = Date::new(2026, 1, 7);
        let mut coupon = coupon(start, end, 0.01)?;
        coupon.set_overnight_conventions(
            OvernightCouponConventions::default().with_averaging(OvernightAveraging::Simple),
        )?;
        let average = coupon.overnight_rate(
            end,
            |_| panic!("realized"),
            |date| Ok(Some(if date == start { 0.03 } else { 0.05 })),
        )?;
        assert!((average - 0.04).abs() < 1e-14);
        coupon.set_overnight_conventions(
            OvernightCouponConventions::default().with_compound_spread_daily(true),
        )?;
        let compounded = coupon.overnight_rate(end, |_| panic!("realized"), |_| Ok(Some(0.03)))?;
        coupon.set_fixing(compounded);
        assert!(
            (coupon.amount()? - (1.0 + 0.04_f64 / 360.0).mul_add(1.0 + 0.04_f64 / 360.0, -1.0))
                .abs()
                < 1e-14
        );
        let converted: FloatingRateCoupon<Recorded> = coupon.clone().into();
        assert_eq!(
            converted.overnight_conventions(),
            coupon.overnight_conventions()
        );
        Ok(())
    }
}
