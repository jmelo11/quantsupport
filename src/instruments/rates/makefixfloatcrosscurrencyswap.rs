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
        rates::fixfloatcrosscurrencyswap::FixFloatCrossCurrencySwap,
    },
    rates::interestrate::{InterestRate, RateDefinition},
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

/// A builder for creating a [`FixFloatCrossCurrencySwap`] instance.
///
/// The domestic leg is built as a fixed-rate leg; the foreign leg is built as a floating-rate leg.
/// Both legs exchange notionals at inception and maturity.
///
/// ## Example
/// ```rust
/// use quantsupport::prelude::*;
///
/// let rate_def = RateDefinition::new(
///     DayCounter::Actual360,
///     Compounding::Simple,
///     Frequency::Semiannual,
/// );
///
/// let xccy = MakeFixFloatCrossCurrencySwap::<Recorded>::default()
///     .with_identifier("XCCY-USDEUR".to_string())
///     .with_start_date(Date::new(2024, 1, 1))
///     .with_maturity_date(Date::new(2029, 1, 1))
///     .with_domestic_notional(10_000_000.0)
///     .with_foreign_notional(9_200_000.0)
///     .with_fixed_rate(0.03)
///     .with_rate_definition(rate_def)
///     .with_domestic_currency(Currency::USD)
///     .with_foreign_currency(Currency::EUR)
///     .with_floating_index(MarketIndex::SOFR)
///     .build()
///     .expect("failed to build cross-currency swap");
///
/// assert_eq!(xccy.identifier(), "XCCY-USDEUR");
/// assert_eq!(xccy.domestic_currency(), Currency::USD);
/// assert_eq!(xccy.foreign_currency(), Currency::EUR);
/// ```
#[derive(Clone, Default)]
pub struct MakeFixFloatCrossCurrencySwap<T: Scalar> {
    start_tenor: Option<Period>,
    maturity_tenor: Option<Period>,
    start_date: Option<Date>,
    maturity_date: Option<Date>,
    domestic_notional: Option<f64>,
    foreign_notional: Option<f64>,
    fixed_rate: Option<f64>,
    spread: Option<f64>,
    identifier: Option<String>,
    rate_definition: Option<RateDefinition>,
    domestic_currency: Option<Currency>,
    foreign_currency: Option<Currency>,
    floating_market_index: Option<MarketIndex>,
    side: Option<Side>,
    domestic_leg_frequency: Option<Frequency>,
    foreign_leg_frequency: Option<Frequency>,
    floating_day_counter: Option<DayCounter>,
    calendar: Option<Calendar>,
    business_day_convention: Option<BusinessDayConvention>,
    date_generation_rule: Option<DateGenerationRule>,
    end_of_month: Option<bool>,
    _marker: PhantomData<T>,
}

impl<T> MakeFixFloatCrossCurrencySwap<T>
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

    /// Sets floating day counter for coupon accrual without changing index quoting.
    #[must_use]
    pub const fn with_floating_day_counter(mut self, dc: DayCounter) -> Self {
        self.floating_day_counter = Some(dc);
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

    /// Sets the fixed rate for the domestic leg.
    #[must_use]
    pub const fn with_fixed_rate(mut self, rate: f64) -> Self {
        self.fixed_rate = Some(rate);
        self
    }

    /// Sets the spread on the foreign (floating) leg.
    #[must_use]
    pub const fn with_spread(mut self, spread: f64) -> Self {
        self.spread = Some(spread);
        self
    }

    /// Sets the identifier.
    #[must_use]
    pub fn with_identifier(mut self, identifier: String) -> Self {
        self.identifier = Some(identifier);
        self
    }

    /// Sets the rate definition for the domestic fixed leg.
    #[must_use]
    pub const fn with_rate_definition(mut self, rd: RateDefinition) -> Self {
        self.rate_definition = Some(rd);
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

    /// Sets the foreign market index.
    #[must_use]
    pub fn with_floating_index(mut self, idx: MarketIndex) -> Self {
        self.floating_market_index = Some(idx);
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

impl<T: Scalar> MakeInstrument for MakeFixFloatCrossCurrencySwap<T> {
    type Instrument = FixFloatCrossCurrencySwap<T>;

    fn is_resolved(&self) -> bool {
        self.start_tenor.is_none() && self.maturity_tenor.is_none()
    }

    /// Builds the [`FixFloatCrossCurrencySwap`] instance.
    ///
    /// # Errors
    /// Returns an error if any of the required fields are missing or invalid.
    fn build(&self) -> Result<Self::Instrument> {
        if !self.is_resolved() {
            return Err(QSError::UnresolvedProductErr(
                "MakeFixFloatCrossCurrencySwap has unresolved date tenors. Supply the corresponding absolute dates or call maker.build_using(&context)".into(),
            ));
        }
        if [self.start_date, self.maturity_date].contains(&Some(Date::empty())) {
            return Err(QSError::InvalidValueErr(
                "MakeFixFloatCrossCurrencySwap dates must not be empty".into(),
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
        let fixed_rate = self
            .fixed_rate
            .ok_or_else(|| QSError::ValueNotSetErr("Fixed rate".into()))?;
        let rate_definition = self
            .rate_definition
            .ok_or_else(|| QSError::ValueNotSetErr("Rate definition".into()))?;
        let domestic_currency = self
            .domestic_currency
            .ok_or_else(|| QSError::ValueNotSetErr("Domestic currency".into()))?;
        let foreign_currency = self
            .foreign_currency
            .ok_or_else(|| QSError::ValueNotSetErr("Foreign currency".into()))?;
        let floating_market_index = self
            .floating_market_index
            .clone()
            .ok_or_else(|| QSError::ValueNotSetErr("Foreign market index".into()))?;
        let identifier = self
            .identifier
            .clone()
            .ok_or_else(|| QSError::ValueNotSetErr("Identifier".into()))?;

        let side = self.side.unwrap_or(Side::LongReceive);
        let spread = self.spread.unwrap_or(0.0);
        let domestic_freq = self.domestic_leg_frequency.unwrap_or(Frequency::Semiannual);
        let foreign_freq = self.foreign_leg_frequency.unwrap_or(Frequency::Quarterly);

        let interest_rate =
            InterestRate::from_rate_definition(T::scalar(fixed_rate), rate_definition);

        // Domestic (fixed) leg
        let domestic_leg = MakeLeg::<T>::default()
            .with_leg_id(0)
            .with_notional(domestic_notional)
            .with_side(side)
            .with_asset_class(AssetClass::Fx)
            .with_currency(domestic_currency)
            .with_start_date(start_date)
            .with_end_date(maturity_date)
            .with_rate_type(RateType::Fixed)
            .with_rate(interest_rate)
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
            .with_forward_index(floating_market_index.clone())
            .with_start_date(start_date)
            .with_end_date(maturity_date)
            .with_rate_type(RateType::Floating)
            .with_spread(spread)
            .with_payment_frequency(foreign_freq)
            .bullet()
            .with_calendar(self.calendar.clone())
            .with_business_day_convention(self.business_day_convention)
            .with_date_generation_rule(self.date_generation_rule)
            .with_end_of_month(self.end_of_month)
            .build()?;

        if let Some(dc) = self.floating_day_counter {
            foreign_leg = foreign_leg.with_floating_day_counter(dc);
        }

        Ok(FixFloatCrossCurrencySwap::new(
            identifier,
            domestic_leg,
            foreign_leg,
            domestic_currency,
            foreign_currency,
            floating_market_index,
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
    use crate::{
        core::instrument::Instrument,
        rates::compounding::Compounding,
        time::{daycounter::DayCounter, enums::Frequency},
    };

    fn sample_rate_definition() -> RateDefinition {
        RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Semiannual,
        )
    }

    fn base_builder() -> MakeFixFloatCrossCurrencySwap<Recorded> {
        MakeFixFloatCrossCurrencySwap::<Recorded>::default()
            .with_identifier("xccy_swap_test".to_string())
            .with_start_date(Date::new(2024, 1, 1))
            .with_maturity_date(Date::new(2025, 1, 1))
            .with_domestic_notional(1_000_000.0)
            .with_foreign_notional(900_000.0)
            .with_fixed_rate(0.03)
            .with_rate_definition(sample_rate_definition())
            .with_domestic_currency(Currency::USD)
            .with_foreign_currency(Currency::EUR)
            .with_floating_index(MarketIndex::TermSOFR3m)
    }

    #[test]
    fn test_build_cross_currency_swap_success() -> crate::TestResult {
        let result = base_builder().build();
        assert!(
            result.is_ok(),
            "expected cross-currency swap build to succeed"
        );

        let swap = result?;
        assert_eq!(swap.identifier(), "xccy_swap_test");
        assert_eq!(swap.domestic_currency(), Currency::USD);
        assert_eq!(swap.foreign_currency(), Currency::EUR);
        assert_eq!(swap.forward_index(), MarketIndex::TermSOFR3m);
        Ok(())
    }

    #[test]
    fn test_build_cross_currency_swap_missing_domestic_currency_fails() {
        let result = MakeFixFloatCrossCurrencySwap::<Recorded>::default()
            .with_identifier("xccy_missing_dom_ccy".to_string())
            .with_start_date(Date::new(2024, 1, 1))
            .with_maturity_date(Date::new(2025, 1, 1))
            .with_domestic_notional(1_000_000.0)
            .with_foreign_notional(900_000.0)
            .with_fixed_rate(0.03)
            .with_rate_definition(sample_rate_definition())
            .with_foreign_currency(Currency::EUR)
            .with_floating_index(MarketIndex::TermSOFR3m)
            .build();

        assert!(
            result.is_err(),
            "expected missing domestic currency to fail"
        );
    }
}

#[cfg(test)]
mod resolution_tests {
    use crate::{
        core::makeinstrument::test_support::{assert_legs, empty_market, p, reference},
        prelude::*,
    };

    #[test]
    fn fix_float_cross_currency_swap_resolves_dates_before_building_legs() -> Result<()> {
        let market = empty_market(reference());
        let ctx = &market;
        let end = reference() + p("2Y")?;
        let fixed = MakeFixFloatCrossCurrencySwap::<f64>::default()
            .with_identifier("fixed".into())
            .with_start_tenor(p("0D")?)
            .with_tenor(p("2Y")?)
            .with_domestic_notional(100_000.0)
            .with_foreign_notional(110_000.0)
            .with_fixed_rate(0.03)
            .with_domestic_currency(Currency::EUR)
            .with_foreign_currency(Currency::USD)
            .with_floating_index(MarketIndex::TermSOFR3m)
            .with_rate_definition(RateDefinition::new(
                DayCounter::Actual360,
                Compounding::Simple,
                Frequency::Semiannual,
            ));
        assert_legs(
            &fixed.build_using(ctx)?,
            &fixed
                .with_start_date(reference())
                .with_maturity_date(end)
                .build()?,
        )?;
        Ok(())
    }
}
