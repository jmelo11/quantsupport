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
        cashflows::makeleg::{MakeLeg, PaymentStructure, RateType},
        fixedincome::fixedratebond::FixedRateBond,
    },
    rates::interestrate::{InterestRate, RateDefinition},
    time::{
        calendar::Calendar,
        calendars::nullcalendar::NullCalendar,
        date::Date,
        enums::{BusinessDayConvention, DateGenerationRule, Frequency},
        period::Period,
    },
    utils::errors::{QSError, Result},
};
use std::marker::PhantomData;

/// A builder for creating a [`FixedRateBond`] instance, allowing for a flexible and stepwise construction process.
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
/// let bond = MakeFixedRateBond::<Recorded>::default()
///     .with_identifier("UST-5Y".to_string())
///     .with_start_date(Date::new(2024, 1, 1))
///     .with_maturity_date(Date::new(2029, 1, 1))
///     .with_rate(0.04)
///     .with_notional(1_000_000.0)
///     .with_rate_definition(rate_def)
///     .with_discount_index(MarketIndex::Other("UST".to_string()))
///     .with_currency(Currency::USD)
///     .with_payment_frequency(Frequency::Semiannual)
///     .with_payment_structure(PaymentStructure::Bullet)
///     .build()
///     .expect("failed to build fixed rate bond");
///
/// assert_eq!(bond.identifier(), "UST-5Y");
/// assert_eq!(bond.currency(), Currency::USD);
/// ```
#[derive(Clone, Default)]
pub struct MakeFixedRateBond<T: Scalar> {
    start_tenor: Option<Period>,
    maturity_tenor: Option<Period>,
    first_coupon_tenor: Option<Period>,
    next_to_last_coupon_tenor: Option<Period>,
    start_date: Option<Date>,
    maturity_date: Option<Date>,
    rate: Option<f64>,
    units: Option<f64>,
    notional: Option<f64>,
    identifier: Option<String>,
    rate_definition: Option<RateDefinition>,
    discount_index: Option<MarketIndex>,
    currency: Option<Currency>,
    payment_frequency: Option<Frequency>,
    payment_structure: Option<PaymentStructure>,
    calendar: Option<Calendar>,
    business_day_convention: Option<BusinessDayConvention>,
    date_generation_rule: Option<DateGenerationRule>,
    end_of_month: Option<bool>,
    first_coupon_date: Option<Date>,
    next_to_last_coupon_date: Option<Date>,
    _marker: PhantomData<T>,
}

impl<T> MakeFixedRateBond<T>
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

    /// Sets first coupon date as a tenor from the resolved start date.
    /// Replaces an explicitly supplied first coupon date. Use `build_using` when an external anchor is needed.
    #[must_use]
    pub const fn with_first_coupon_tenor(mut self, tenor: Period) -> Self {
        self.first_coupon_tenor = Some(tenor);
        self.first_coupon_date = None;
        self
    }

    /// Sets the start date of the bond.
    #[must_use]
    pub const fn with_start_date(mut self, start_date: Date) -> Self {
        self.start_date = Some(start_date);
        self.start_tenor = None;
        self
    }

    /// Sets the maturity date of the bond.
    #[must_use]
    pub const fn with_maturity_date(mut self, maturity_date: Date) -> Self {
        self.maturity_date = Some(maturity_date);
        self.maturity_tenor = None;
        self
    }

    /// Sets the coupon rate of the bond.
    #[must_use]
    pub const fn with_rate(mut self, rate: f64) -> Self {
        self.rate = Some(rate);
        self
    }

    /// Sets the notional amount of the bond.
    #[must_use]
    pub const fn with_notional(mut self, notional: f64) -> Self {
        self.notional = Some(notional);
        self
    }

    /// Sets the rate definition of the bond.
    #[must_use]
    pub const fn with_rate_definition(mut self, rate_definition: RateDefinition) -> Self {
        self.rate_definition = Some(rate_definition);
        self
    }

    /// Sets the market index associated with the bond.
    #[must_use]
    pub fn with_discount_index(mut self, discount_index: MarketIndex) -> Self {
        self.discount_index = Some(discount_index);
        self
    }

    /// Sets the currency of the bond.
    #[must_use]
    pub const fn with_currency(mut self, currency: Currency) -> Self {
        self.currency = Some(currency);
        self
    }

    /// Sets the units of the bond. Defaults to 100.0 if not set.
    #[must_use]
    pub const fn with_units(mut self, units: f64) -> Self {
        self.units = Some(units);
        self
    }

    /// Sets the identifier of the bond.
    #[must_use]
    pub fn with_identifier(mut self, identifier: String) -> Self {
        self.identifier = Some(identifier);
        self
    }

    /// Sets the coupon payment frequency (e.g., `Semiannual`, `Quarterly`).
    #[must_use]
    pub const fn with_payment_frequency(mut self, frequency: Frequency) -> Self {
        self.payment_frequency = Some(frequency);
        self
    }

    /// Sets the payment structure (e.g., `Bullet`, `EqualRedemptions`). Defaults to `Bullet`.
    #[must_use]
    pub const fn with_payment_structure(mut self, structure: PaymentStructure) -> Self {
        self.payment_structure = Some(structure);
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

    /// Sets the end-of-month flag for schedule generation.
    #[must_use]
    pub const fn with_end_of_month(mut self, eom: bool) -> Self {
        self.end_of_month = Some(eom);
        self
    }

    /// Sets the first coupon date (for long/short first coupon periods).
    #[must_use]
    pub const fn with_first_coupon_date(mut self, date: Date) -> Self {
        self.first_coupon_date = Some(date);
        self.first_coupon_tenor = None;
        self
    }
}

impl<T: Scalar> MakeFixedRateBond<T> {
    /// Sets the last regular coupon boundary before maturity.
    #[must_use]
    pub const fn with_next_to_last_coupon_date(mut self, date: Date) -> Self {
        self.next_to_last_coupon_date = Some(date);
        self.next_to_last_coupon_tenor = None;
        self
    }

    /// Sets the last regular boundary relative to maturity.
    #[must_use]
    pub const fn with_next_to_last_coupon_tenor(mut self, tenor: Period) -> Self {
        self.next_to_last_coupon_tenor = Some(tenor);
        self.next_to_last_coupon_date = None;
        self
    }
}

impl<T: Scalar> MakeInstrument for MakeFixedRateBond<T> {
    type Instrument = FixedRateBond<T>;

    fn is_resolved(&self) -> bool {
        self.start_tenor.is_none()
            && self.maturity_tenor.is_none()
            && self.first_coupon_tenor.is_none()
            && self.next_to_last_coupon_tenor.is_none()
    }

    /// Builds the [`FixedRateBond`] instance.
    ///
    /// # Errors
    /// Returns an error if any of the required fields are missing or invalid.
    fn build(&self) -> Result<Self::Instrument> {
        if !self.is_resolved() {
            return Err(QSError::UnresolvedProductErr(
                "MakeFixedRateBond has unresolved date tenors. Supply the corresponding absolute dates or call maker.build_using(&context)".into(),
            ));
        }
        if [
            self.start_date,
            self.maturity_date,
            self.first_coupon_date,
            self.next_to_last_coupon_date,
        ]
        .contains(&Some(Date::empty()))
        {
            return Err(QSError::InvalidValueErr(
                "MakeFixedRateBond dates must not be empty".into(),
            ));
        }
        let notional = self
            .notional
            .ok_or_else(|| QSError::ValueNotSetErr("Notional".into()))?;
        let start_date = self
            .start_date
            .ok_or_else(|| QSError::ValueNotSetErr("Start date".into()))?;
        let maturity_date = self
            .maturity_date
            .ok_or_else(|| QSError::ValueNotSetErr("Maturity date".into()))?;
        let rate = self
            .rate
            .ok_or_else(|| QSError::ValueNotSetErr("Rate".into()))?;
        let rate_definition = self
            .rate_definition
            .ok_or_else(|| QSError::ValueNotSetErr("Rate definition".into()))?;
        let currency = self
            .currency
            .ok_or_else(|| QSError::ValueNotSetErr("Currency".into()))?;

        let identifier = self
            .identifier
            .clone()
            .ok_or_else(|| QSError::ValueNotSetErr("Identifier".into()))?;

        let units = self.units.unwrap_or(100.0);
        let payment_frequency = self.payment_frequency.unwrap_or(Frequency::Semiannual);
        let structure = self.payment_structure.unwrap_or(PaymentStructure::Bullet);

        let interest_rate = InterestRate::from_rate_definition(T::scalar(rate), rate_definition);

        let leg = MakeLeg::<T>::default()
            .with_leg_id(0)
            .with_notional(notional)
            .with_side(Side::LongReceive)
            .with_asset_class(AssetClass::FixedIncome)
            .with_currency(currency)
            .with_discount_index(self.discount_index.clone())
            .with_start_date(start_date)
            .with_end_date(maturity_date)
            .with_rate_type(RateType::Fixed)
            .with_rate(interest_rate)
            .with_payment_frequency(payment_frequency)
            .with_structure(structure)
            .with_calendar(self.calendar.clone())
            .with_business_day_convention(self.business_day_convention)
            .with_date_generation_rule(self.date_generation_rule)
            .with_end_of_month(self.end_of_month)
            .with_first_coupon_date(self.first_coupon_date)
            .with_next_to_last_coupon_date(self.next_to_last_coupon_date)
            .build()?;

        Ok(FixedRateBond::new(
            identifier,
            units,
            leg,
            self.discount_index.clone(),
            currency,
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
        if self.first_coupon_date.is_some() || self.first_coupon_tenor.is_some() {
            resolved.first_coupon_date = Some(resolve_date(
                self.first_coupon_date,
                self.first_coupon_tenor,
                resolved
                    .start_date
                    .ok_or_else(|| QSError::ValueNotSetErr("start_date".into()))?,
                "first_coupon_date",
                date_calendar,
                date_convention,
                date_end_of_month,
            )?);
        }
        resolved.first_coupon_tenor = None;
        if self.next_to_last_coupon_date.is_some() || self.next_to_last_coupon_tenor.is_some() {
            resolved.next_to_last_coupon_date = Some(resolve_date(
                self.next_to_last_coupon_date,
                self.next_to_last_coupon_tenor,
                resolved
                    .maturity_date
                    .ok_or_else(|| QSError::ValueNotSetErr("maturity_date".into()))?,
                "next_to_last_coupon_date",
                date_calendar,
                date_convention,
                date_end_of_month,
            )?);
        }
        resolved.next_to_last_coupon_tenor = None;

        Ok(resolved)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        core::makeinstrument::test_support::{assert_legs, empty_market, p, reference},
        prelude::*,
    };

    #[test]
    fn portable_bond_preserves_settlement_and_spread_conventions() -> crate::TestResult {
        let bond = MakeFixedRateBond::<f64>::default()
            .with_identifier("Sovereign".into())
            .with_start_date(reference())
            .with_maturity_date(reference() + p("5Y")?)
            .with_rate(0.04)
            .with_notional(100_000.0)
            .with_currency(Currency::EUR)
            .with_discount_index(MarketIndex::ESTR)
            .with_rate_definition(RateDefinition::new(
                DayCounter::Actual365,
                Compounding::Simple,
                Frequency::Annual,
            ))
            .with_payment_frequency(Frequency::Semiannual)
            .build()?;
        let position = FixedRateBondTrade::new(
            bond,
            reference(),
            100_000.0,
            Side::LongReceive,
            BondPricingAnchor::ZSpread(0.002),
        )
        .with_spread_day_counter(DayCounter::Actual360)
        .with_settlement_date(reference() + 2);
        let saved = serde_json::to_value(position)?;
        let restored: FixedRateBondTrade<f64> = serde_json::from_value(saved.clone())?;
        assert_eq!(serde_json::to_value(restored)?, saved);
        Ok(())
    }

    #[test]
    fn bond_resolves_relative_start_maturity_and_first_coupon() -> Result<()> {
        let market = empty_market(reference());
        let ctx = &market;
        let end = reference() + p("2Y")?;
        let first = reference() + p("3M")?;
        let bond = MakeFixedRateBond::<f64>::default()
            .with_identifier("bond".into())
            .with_start_tenor(p("0D")?)
            .with_maturity_tenor(p("2Y")?)
            .with_first_coupon_tenor(p("3M")?)
            .with_rate(0.04)
            .with_notional(100_000.0)
            .with_currency(Currency::EUR)
            .with_rate_definition(RateDefinition::new(
                DayCounter::Actual365,
                Compounding::Simple,
                Frequency::Annual,
            ))
            .with_payment_frequency(Frequency::Semiannual);
        assert_legs(
            &bond.build_using(ctx)?,
            &bond
                .with_start_date(reference())
                .with_maturity_date(end)
                .with_first_coupon_date(first)
                .build()?,
        )?;
        Ok(())
    }
}
