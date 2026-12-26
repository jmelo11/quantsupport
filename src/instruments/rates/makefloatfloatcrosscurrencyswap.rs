#[cfg(test)]
use crate::ad::Recorded;
use crate::{
    ad::scalar::Scalar,
    core::{
        instrument::AssetClass,
        makeinstrument::{resolve_date, MakeInstrument},
        trade::Side,
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    instruments::{
        cashflows::makeleg::{MakeLeg, RateType},
        rates::floatfloatcrosscurrencyswap::FloatFloatCrossCurrencySwap,
    },
    time::{
        calendar::Calendar,
        calendars::nullcalendar::NullCalendar,
        date::Date,
        daycounter::DayCounter,
        enums::{BusinessDayConvention, DateGenerationRule, Frequency},
        period::Period,
    },
    utils::errors::{QSError, Result},
};
use std::marker::PhantomData;

/// A builder for creating a [`FloatFloatCrossCurrencySwap`] instance
/// (both legs floating, each in a different currency).
///
/// ## Example
/// ```rust
/// use quantsupport::prelude::*;
///
/// let ff_xccy = MakeFloatFloatCrossCurrencySwap::<Recorded>::default()
///     .with_identifier("FF-XCCY-USDEUR".to_string())
///     .with_start_date(Date::new(2024, 1, 1))
///     .with_maturity_date(Date::new(2027, 1, 1))
///     .with_domestic_notional(10_000_000.0)
///     .with_foreign_notional(9_200_000.0)
///     .with_domestic_spread(0.001)
///     .with_foreign_spread(0.002)
///     .with_domestic_currency(Currency::USD)
///     .with_foreign_currency(Currency::EUR)
///     .with_domestic_market_index(MarketIndex::SOFR)
///     .with_foreign_market_index(MarketIndex::TermSOFR3m)
///     .build()
///     .expect("failed to build float-float cross-currency swap");
///
/// assert_eq!(ff_xccy.identifier(), "FF-XCCY-USDEUR");
/// assert_eq!(ff_xccy.domestic_currency(), Currency::USD);
/// assert_eq!(ff_xccy.foreign_currency(), Currency::EUR);
/// ```
#[derive(Clone, Default)]
pub struct MakeFloatFloatCrossCurrencySwap<T: Scalar> {
    start_tenor: Option<Period>,
    maturity_tenor: Option<Period>,
    start_date: Option<Date>,
    maturity_date: Option<Date>,
    domestic_notional: Option<f64>,
    foreign_notional: Option<f64>,
    domestic_spread: Option<f64>,
    foreign_spread: Option<f64>,
    identifier: Option<String>,
    domestic_currency: Option<Currency>,
    foreign_currency: Option<Currency>,
    domestic_market_index: Option<MarketIndex>,
    foreign_market_index: Option<MarketIndex>,
    side: Option<Side>,
    domestic_leg_frequency: Option<Frequency>,
    foreign_leg_frequency: Option<Frequency>,
    domestic_day_counter: Option<DayCounter>,
    foreign_day_counter: Option<DayCounter>,
    calendar: Option<Calendar>,
    business_day_convention: Option<BusinessDayConvention>,
    date_generation_rule: Option<DateGenerationRule>,
    end_of_month: Option<bool>,
    _marker: PhantomData<T>,
}

impl<T> MakeFloatFloatCrossCurrencySwap<T>
where
    T: Scalar,
{
    /// Sets start date as a tenor from the context evaluation date.
    /// Replaces an explicitly supplied start date. Use `build_using` when an external anchor is needed.
    #[must_use]
    pub const fn with_start_tenor(mut self, tenor: Period) -> Self {
        self.start_tenor = Some(tenor);
        self.start_date = None;
        self
    }

    /// Sets maturity date as a tenor from the resolved start date.
    /// Replaces an explicitly supplied maturity date. Use `build_using` when an external anchor is needed.
    #[must_use]
    pub const fn with_maturity_tenor(mut self, tenor: Period) -> Self {
        self.maturity_tenor = Some(tenor);
        self.maturity_date = None;
        self
    }

    /// Sets maturity as a tenor from the resolved start date.
    #[must_use]
    pub const fn with_tenor(self, tenor: Period) -> Self {
        self.with_maturity_tenor(tenor)
    }

    /// Sets domestic day counter for coupon accrual without changing index quoting.
    #[must_use]
    pub const fn with_domestic_day_counter(mut self, dc: DayCounter) -> Self {
        self.domestic_day_counter = Some(dc);
        self
    }

    /// Sets foreign day counter for coupon accrual without changing index quoting.
    #[must_use]
    pub const fn with_foreign_day_counter(mut self, dc: DayCounter) -> Self {
        self.foreign_day_counter = Some(dc);
        self
    }

    /// Sets the start date.
    #[must_use]
    pub const fn with_start_date(mut self, date: Date) -> Self {
        self.start_date = Some(date);
        self.start_tenor = None;
        self
    }

    /// Sets the maturity date.
    #[must_use]
    pub const fn with_maturity_date(mut self, date: Date) -> Self {
        self.maturity_date = Some(date);
        self.maturity_tenor = None;
        self
    }

    /// Sets the domestic notional amount.
    #[must_use]
    pub const fn with_domestic_notional(mut self, notional: f64) -> Self {
        self.domestic_notional = Some(notional);
        self
    }

    /// Sets the foreign notional amount.
    #[must_use]
    pub const fn with_foreign_notional(mut self, notional: f64) -> Self {
        self.foreign_notional = Some(notional);
        self
    }

    /// Sets the spread on the domestic floating leg.
    #[must_use]
    pub const fn with_domestic_spread(mut self, spread: f64) -> Self {
        self.domestic_spread = Some(spread);
        self
    }

    /// Sets the spread on the foreign floating leg.
    #[must_use]
    pub const fn with_foreign_spread(mut self, spread: f64) -> Self {
        self.foreign_spread = Some(spread);
        self
    }

    /// Sets the identifier.
    #[must_use]
    pub fn with_identifier(mut self, identifier: String) -> Self {
        self.identifier = Some(identifier);
        self
    }

    /// Sets the domestic currency.
    #[must_use]
    pub const fn with_domestic_currency(mut self, currency: Currency) -> Self {
        self.domestic_currency = Some(currency);
        self
    }

    /// Sets the foreign currency.
    #[must_use]
    pub const fn with_foreign_currency(mut self, currency: Currency) -> Self {
        self.foreign_currency = Some(currency);
        self
    }

    /// Sets the domestic market index.
    #[must_use]
    pub fn with_domestic_market_index(mut self, idx: MarketIndex) -> Self {
        self.domestic_market_index = Some(idx);
        self
    }

    /// Sets the foreign market index.
    #[must_use]
    pub fn with_foreign_market_index(mut self, idx: MarketIndex) -> Self {
        self.foreign_market_index = Some(idx);
        self
    }

    /// Sets the side (domestic-leg perspective).
    #[must_use]
    pub const fn with_side(mut self, side: Side) -> Self {
        self.side = Some(side);
        self
    }

    /// Sets the domestic leg payment frequency.
    #[must_use]
    pub const fn with_domestic_leg_frequency(mut self, freq: Frequency) -> Self {
        self.domestic_leg_frequency = Some(freq);
        self
    }

    /// Sets the foreign leg payment frequency.
    #[must_use]
    pub const fn with_foreign_leg_frequency(mut self, freq: Frequency) -> Self {
        self.foreign_leg_frequency = Some(freq);
        self
    }

    /// Sets the calendar for business day adjustments.
    #[must_use]
    pub fn with_calendar(mut self, calendar: Calendar) -> Self {
        self.calendar = Some(calendar);
        self
    }

    /// Sets the business day convention.
    #[must_use]
    pub const fn with_business_day_convention(mut self, convention: BusinessDayConvention) -> Self {
        self.business_day_convention = Some(convention);
        self
    }

    /// Sets the date generation rule.
    #[must_use]
    pub const fn with_date_generation_rule(mut self, rule: DateGenerationRule) -> Self {
        self.date_generation_rule = Some(rule);
        self
    }

    /// Sets the end-of-month flag.
    #[must_use]
    pub const fn with_end_of_month(mut self, eom: bool) -> Self {
        self.end_of_month = Some(eom);
        self
    }
}

impl<T: Scalar> MakeInstrument for MakeFloatFloatCrossCurrencySwap<T> {
    type Instrument = FloatFloatCrossCurrencySwap<T>;

    fn is_resolved(&self) -> bool {
        self.start_tenor.is_none() && self.maturity_tenor.is_none()
    }

    /// Builds the [`FloatFloatCrossCurrencySwap`] instance.
    ///
    /// # Errors
    /// Returns an error if any of the required fields are missing or invalid.
    fn build(&self) -> Result<Self::Instrument> {
        if !self.is_resolved() {
            return Err(QSError::UnresolvedProductErr(
                "MakeFloatFloatCrossCurrencySwap has unresolved date tenors. Supply the corresponding absolute dates or call maker.build_using(&context)".into(),
            ));
        }
        if [self.start_date, self.maturity_date].contains(&Some(Date::empty())) {
            return Err(QSError::InvalidValueErr(
                "MakeFloatFloatCrossCurrencySwap dates must not be empty".into(),
            ));
        }
        let start_date = self
            .start_date
            .ok_or_else(|| QSError::ValueNotSetErr("Start date".into()))?;
        let maturity_date = self
            .maturity_date
            .ok_or_else(|| QSError::ValueNotSetErr("Maturity date".into()))?;
        let domestic_notional = self
            .domestic_notional
            .ok_or_else(|| QSError::ValueNotSetErr("Domestic notional".into()))?;
        let foreign_notional = self
            .foreign_notional
            .ok_or_else(|| QSError::ValueNotSetErr("Foreign notional".into()))?;
        let domestic_currency = self
            .domestic_currency
            .ok_or_else(|| QSError::ValueNotSetErr("Domestic currency".into()))?;
        let foreign_currency = self
            .foreign_currency
            .ok_or_else(|| QSError::ValueNotSetErr("Foreign currency".into()))?;
        let domestic_market_index = self
            .domestic_market_index
            .clone()
            .ok_or_else(|| QSError::ValueNotSetErr("Domestic market index".into()))?;
        let foreign_market_index = self
            .foreign_market_index
            .clone()
            .ok_or_else(|| QSError::ValueNotSetErr("Foreign market index".into()))?;
        let identifier = self
            .identifier
            .clone()
            .ok_or_else(|| QSError::ValueNotSetErr("Identifier".into()))?;

        let side = self.side.unwrap_or(Side::LongReceive);
        let domestic_spread = self.domestic_spread.unwrap_or(0.0);
        let foreign_spread = self.foreign_spread.unwrap_or(0.0);
        let domestic_freq = self.domestic_leg_frequency.unwrap_or(Frequency::Quarterly);
        let foreign_freq = self.foreign_leg_frequency.unwrap_or(Frequency::Quarterly);

        // Domestic (floating) leg
        let mut domestic_leg = MakeLeg::<T>::default()
            .with_leg_id(0)
            .with_notional(domestic_notional)
            .with_side(side)
            .with_asset_class(AssetClass::Fx)
            .with_currency(domestic_currency)
            .with_forward_index(domestic_market_index.clone())
            .with_start_date(start_date)
            .with_end_date(maturity_date)
            .with_rate_type(RateType::Floating)
            .with_spread(domestic_spread)
            .with_payment_frequency(domestic_freq)
            .bullet()
            .with_calendar(self.calendar.clone())
            .with_business_day_convention(self.business_day_convention)
            .with_date_generation_rule(self.date_generation_rule)
            .with_end_of_month(self.end_of_month)
            .build()?;

        // Foreign (floating) leg — opposite side
        let foreign_side = match side {
            Side::LongReceive => Side::PayShort,
            Side::PayShort => Side::LongReceive,
        };

        let mut foreign_leg = MakeLeg::<T>::default()
            .with_leg_id(1)
            .with_notional(foreign_notional)
            .with_side(foreign_side)
            .with_asset_class(AssetClass::Fx)
            .with_currency(foreign_currency)
            .with_forward_index(foreign_market_index.clone())
            .with_start_date(start_date)
            .with_end_date(maturity_date)
            .with_rate_type(RateType::Floating)
            .with_spread(foreign_spread)
            .with_payment_frequency(foreign_freq)
            .bullet()
            .with_calendar(self.calendar.clone())
            .with_business_day_convention(self.business_day_convention)
            .with_date_generation_rule(self.date_generation_rule)
            .with_end_of_month(self.end_of_month)
            .build()?;

        if let Some(dc) = self.domestic_day_counter {
            domestic_leg = domestic_leg.with_floating_day_counter(dc);
        }
        if let Some(dc) = self.foreign_day_counter {
            foreign_leg = foreign_leg.with_floating_day_counter(dc);
        }

        Ok(FloatFloatCrossCurrencySwap::new(
            identifier,
            domestic_leg,
            foreign_leg,
            domestic_currency,
            foreign_currency,
            domestic_market_index,
            foreign_market_index,
        ))
    }

    fn resolve_dates(&self, reference_date: Date) -> Result<Self> {
        let mut resolved = self.clone();
        let calendar = self
            .calendar
            .clone()
            .unwrap_or_else(|| Calendar::NullCalendar(NullCalendar::new()));
        let convention = self
            .business_day_convention
            .unwrap_or(BusinessDayConvention::Unadjusted);
        let date_calendar = &calendar;
        let date_convention = convention;
        let date_end_of_month = self.end_of_month.unwrap_or(false);
        resolved.start_date = Some(resolve_date(
            self.start_date,
            self.start_tenor,
            reference_date,
            "start_date",
            date_calendar,
            date_convention,
            date_end_of_month,
        )?);
        resolved.start_tenor = None;
        resolved.maturity_date = Some(resolve_date(
            self.maturity_date,
            self.maturity_tenor,
            resolved
                .start_date
                .ok_or_else(|| QSError::ValueNotSetErr("start_date".into()))?,
            "maturity_date",
            date_calendar,
            date_convention,
            date_end_of_month,
        )?);
        resolved.maturity_tenor = None;
        Ok(resolved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::instrument::Instrument;

    fn base_builder() -> MakeFloatFloatCrossCurrencySwap<Recorded> {
        MakeFloatFloatCrossCurrencySwap::<Recorded>::default()
            .with_identifier("ff_xccy_swap_test".to_string())
            .with_start_date(Date::new(2024, 1, 1))
            .with_maturity_date(Date::new(2025, 1, 1))
            .with_domestic_notional(1_000_000.0)
            .with_foreign_notional(900_000.0)
            .with_domestic_spread(0.001)
            .with_foreign_spread(0.002)
            .with_domestic_currency(Currency::USD)
            .with_foreign_currency(Currency::EUR)
            .with_domestic_market_index(MarketIndex::SOFR)
            .with_foreign_market_index(MarketIndex::TermSOFR3m)
    }

    #[test]
    fn test_build_float_float_cross_currency_swap_success() -> crate::TestResult {
        let result = base_builder().build();
        assert!(
            result.is_ok(),
            "expected float-float cross-currency swap build to succeed"
        );

        let swap = result?;
        assert_eq!(swap.identifier(), "ff_xccy_swap_test");
        assert_eq!(swap.domestic_currency(), Currency::USD);
        assert_eq!(swap.foreign_currency(), Currency::EUR);
        assert_eq!(swap.domestic_forward_index(), MarketIndex::SOFR);
        assert_eq!(swap.foreign_forward_index(), MarketIndex::TermSOFR3m);
        Ok(())
    }

    #[test]
    fn test_build_float_float_cross_currency_swap_missing_foreign_currency_fails() {
        let result = MakeFloatFloatCrossCurrencySwap::<Recorded>::default()
            .with_identifier("ff_xccy_missing_foreign_ccy".to_string())
            .with_start_date(Date::new(2024, 1, 1))
            .with_maturity_date(Date::new(2025, 1, 1))
            .with_domestic_notional(1_000_000.0)
            .with_foreign_notional(900_000.0)
            .with_domestic_currency(Currency::USD)
            .with_domestic_market_index(MarketIndex::SOFR)
            .with_foreign_market_index(MarketIndex::TermSOFR3m)
            .build();

        assert!(result.is_err(), "expected missing foreign currency to fail");
    }
}

#[cfg(test)]
mod resolution_tests {
    use crate::{
        core::makeinstrument::test_support::{assert_legs, empty_market, p, reference},
        prelude::*,
    };

    #[test]
    fn float_float_cross_currency_swap_resolves_dates_before_building_legs() -> Result<()> {
        let market = empty_market(reference());
        let ctx = &market;
        let end = reference() + p("2Y")?;
        let ff = MakeFloatFloatCrossCurrencySwap::<f64>::default()
            .with_identifier("ff".into())
            .with_start_tenor(p("0D")?)
            .with_tenor(p("2Y")?)
            .with_domestic_notional(100_000.0)
            .with_foreign_notional(110_000.0)
            .with_domestic_currency(Currency::EUR)
            .with_foreign_currency(Currency::USD)
            .with_domestic_market_index(MarketIndex::EURIBOR3m)
            .with_foreign_market_index(MarketIndex::TermSOFR3m);
        assert_legs(
            &ff.build_using(ctx)?,
            &ff.with_start_date(reference())
                .with_maturity_date(end)
                .build()?,
        )?;
        Ok(())
    }
}
