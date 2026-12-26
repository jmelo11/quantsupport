use crate::{
    core::{
        makeinstrument::{resolve_date, MakeInstrument},
        trade::Side,
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    instruments::rates::{
        capfloor::{CapFloor, CapFloorType},
        capletfloorlet::{CapletFloorlet, CapletFloorletType},
    },
    rates::interestrate::RateDefinition,
    time::{
        calendar::Calendar,
        calendars::nullcalendar::NullCalendar,
        date::Date,
        enums::{BusinessDayConvention, DateGenerationRule, Frequency},
        period::Period,
        schedule::MakeSchedule,
    },
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::Strike,
};

/// A builder for creating a [`CapFloor`] strip.
///
/// ## Example
/// ```rust
/// use quantsupport::prelude::*;
///
/// let cap = MakeCapFloor::default()
///     .with_identifier("CAP-3Y".to_string())
///     .with_start_date(Date::new(2024, 1, 1))
///     .with_maturity_date(Date::new(2027, 1, 1))
///     .with_strike(0.04)
///     .with_notional(5_000_000.0)
///     .with_market_index(MarketIndex::TermSOFR3m)
///     .with_currency(Currency::USD)
///     .with_cap_floor_type(CapFloorType::Cap)
///     .with_frequency(Frequency::Quarterly)
///     .build()
///     .expect("failed to build cap");
///
/// assert_eq!(cap.identifier(), "CAP-3Y");
/// assert_eq!(cap.strike(), Strike::Absolute(0.04));
/// assert!(!cap.caplet_floorlets().is_empty());
/// ```
#[derive(Clone, Default)]
pub struct MakeCapFloor {
    start_tenor: Option<Period>,
    maturity_tenor: Option<Period>,
    start_date: Option<Date>,
    maturity_date: Option<Date>,
    strike: Option<f64>,
    notional: Option<f64>,
    identifier: Option<String>,
    rate_definition: Option<RateDefinition>,
    market_index: Option<MarketIndex>,
    currency: Option<Currency>,
    side: Option<Side>,
    cap_floor_type: Option<CapFloorType>,
    frequency: Option<Frequency>,
    calendar: Option<Calendar>,
    business_day_convention: Option<BusinessDayConvention>,
    date_generation_rule: Option<DateGenerationRule>,
    end_of_month: Option<bool>,
}

impl MakeCapFloor {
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

    /// Sets the start date.
    #[must_use]
    pub const fn with_start_date(mut self, start_date: Date) -> Self {
        self.start_date = Some(start_date);
        self.start_tenor = None;
        self
    }

    /// Sets the maturity date.
    #[must_use]
    pub const fn with_maturity_date(mut self, maturity_date: Date) -> Self {
        self.maturity_date = Some(maturity_date);
        self.maturity_tenor = None;
        self
    }

    /// Sets the strike rate.
    #[must_use]
    pub const fn with_strike(mut self, strike: f64) -> Self {
        self.strike = Some(strike);
        self
    }

    /// Supplies the required compatibility notional; `build` does not store its value.
    ///
    /// Position sizing belongs to `CapFloorTrade`.
    #[must_use]
    pub const fn with_notional(mut self, notional: f64) -> Self {
        self.notional = Some(notional);
        self
    }

    /// Sets the identifier.
    #[must_use]
    pub fn with_identifier(mut self, identifier: String) -> Self {
        self.identifier = Some(identifier);
        self
    }

    /// Stores a compatibility rate definition that `build` does not use.
    #[must_use]
    pub const fn with_rate_definition(mut self, rate_definition: RateDefinition) -> Self {
        self.rate_definition = Some(rate_definition);
        self
    }

    /// Sets the market index for the caplet/floorlet strip.
    #[must_use]
    pub fn with_market_index(mut self, market_index: MarketIndex) -> Self {
        self.market_index = Some(market_index);
        self
    }

    /// Sets the currency.
    #[must_use]
    pub const fn with_currency(mut self, currency: Currency) -> Self {
        self.currency = Some(currency);
        self
    }

    /// Stores a compatibility side that `build` does not use.
    #[must_use]
    pub const fn with_side(mut self, side: Side) -> Self {
        self.side = Some(side);
        self
    }

    /// Sets the cap/floor type.
    #[must_use]
    pub const fn with_cap_floor_type(mut self, cap_floor_type: CapFloorType) -> Self {
        self.cap_floor_type = Some(cap_floor_type);
        self
    }

    /// Sets the payment frequency.
    #[must_use]
    pub const fn with_frequency(mut self, frequency: Frequency) -> Self {
        self.frequency = Some(frequency);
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

impl MakeInstrument for MakeCapFloor {
    type Instrument = CapFloor;

    fn is_resolved(&self) -> bool {
        self.start_tenor.is_none() && self.maturity_tenor.is_none()
    }

    /// Builds the [`CapFloor`] instance.
    ///
    /// # Errors
    /// Returns an error when required fields are missing or the schedule build fails.
    #[allow(clippy::too_many_lines)]
    fn build(&self) -> Result<Self::Instrument> {
        if !self.is_resolved() {
            return Err(QSError::UnresolvedProductErr(
                "MakeCapFloor has unresolved date tenors. Supply the corresponding absolute dates or call maker.build_using(&context)".into(),
            ));
        }
        if [self.start_date, self.maturity_date].contains(&Some(Date::empty())) {
            return Err(QSError::InvalidValueErr(
                "MakeCapFloor dates must not be empty".into(),
            ));
        }
        let _notional = self
            .notional
            .ok_or_else(|| QSError::ValueNotSetErr("Notional".into()))?;
        let start_date = self
            .start_date
            .ok_or_else(|| QSError::ValueNotSetErr("Start date".into()))?;
        let maturity_date = self
            .maturity_date
            .ok_or_else(|| QSError::ValueNotSetErr("Maturity date".into()))?;
        let strike = self
            .strike
            .ok_or_else(|| QSError::ValueNotSetErr("Strike".into()))?;
        let currency = self
            .currency
            .ok_or_else(|| QSError::ValueNotSetErr("Currency".into()))?;
        let market_index = self
            .market_index
            .clone()
            .ok_or_else(|| QSError::ValueNotSetErr("Market index".into()))?;
        let identifier = self
            .identifier
            .clone()
            .ok_or_else(|| QSError::ValueNotSetErr("Identifier".into()))?;
        let cap_floor_type = self
            .cap_floor_type
            .ok_or_else(|| QSError::ValueNotSetErr("CapFloorType".into()))?;

        let _side = self.side.unwrap_or(Side::LongReceive);
        let frequency = self.frequency.unwrap_or(Frequency::Quarterly);

        let strike_spec = Strike::Absolute(strike);
        let option_type = match cap_floor_type {
            CapFloorType::Cap => CapletFloorletType::Caplet,
            CapFloorType::Floor => CapletFloorletType::Floorlet,
        };

        let schedule = MakeSchedule::new(start_date, maturity_date)
            .with_frequency(frequency)
            .with_calendar(
                self.calendar
                    .clone()
                    .unwrap_or(Calendar::NullCalendar(NullCalendar::new())),
            )
            .with_convention(
                self.business_day_convention
                    .unwrap_or(BusinessDayConvention::ModifiedFollowing),
            )
            .with_termination_date_convention(
                self.business_day_convention
                    .unwrap_or(BusinessDayConvention::ModifiedFollowing),
            )
            .with_rule(
                self.date_generation_rule
                    .unwrap_or(DateGenerationRule::Backward),
            )
            .end_of_month(self.end_of_month.unwrap_or(false))
            .build()?;

        let dates = schedule.dates();
        if dates.len() < 2 {
            return Err(QSError::InvalidValueErr(
                "CapFloor schedule must have at least two dates".into(),
            ));
        }

        let mut caplet_floorlets = Vec::with_capacity(dates.len().saturating_sub(1));
        for window in dates.windows(2) {
            let period_start = window[0];
            let period_end = window[1];
            let payment_date = period_end;
            let name = format!("{identifier}:{period_start}-{period_end}");

            let mut caplet = CapletFloorlet::new(
                name,
                market_index.clone(),
                currency,
                period_start,
                period_start,
                period_end,
                payment_date,
                option_type,
                strike_spec,
            );
            if let Some(definition) = self.rate_definition {
                caplet = caplet.with_day_counter(definition.day_counter());
            }
            caplet_floorlets.push(caplet);
        }

        let cf_start_date = dates.first().copied().unwrap_or(start_date);
        let cf_end_date = dates.last().copied().unwrap_or(maturity_date);

        Ok(CapFloor::new(
            identifier,
            caplet_floorlets,
            market_index,
            currency,
            cf_start_date,
            cf_end_date,
            cap_floor_type,
            Strike::Absolute(strike),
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
            .unwrap_or(BusinessDayConvention::ModifiedFollowing);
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

    fn base_builder() -> MakeCapFloor {
        MakeCapFloor::default()
            .with_identifier("capfloor_test".to_string())
            .with_start_date(Date::new(2024, 1, 1))
            .with_maturity_date(Date::new(2025, 1, 1))
            .with_strike(0.03)
            .with_notional(1_000_000.0)
            .with_market_index(MarketIndex::SOFR)
            .with_currency(Currency::USD)
            .with_cap_floor_type(CapFloorType::Cap)
    }

    #[test]
    fn test_build_capfloor_success() -> crate::TestResult {
        let result = base_builder().build();
        assert!(result.is_ok(), "expected cap/floor build to succeed");

        let capfloor = result?;
        assert_eq!(capfloor.identifier(), "capfloor_test");
        assert_eq!(capfloor.currency(), Currency::USD);
        assert_eq!(capfloor.market_index(), MarketIndex::SOFR);
        assert_eq!(capfloor.strike(), Strike::Absolute(0.03));
        assert!(!capfloor.caplet_floorlets().is_empty());
        Ok(())
    }

    #[test]
    fn test_build_capfloor_missing_strike_fails() {
        let result = MakeCapFloor::default()
            .with_identifier("capfloor_missing_strike".to_string())
            .with_start_date(Date::new(2024, 1, 1))
            .with_maturity_date(Date::new(2025, 1, 1))
            .with_notional(1_000_000.0)
            .with_market_index(MarketIndex::SOFR)
            .with_currency(Currency::USD)
            .with_cap_floor_type(CapFloorType::Cap)
            .build();

        assert!(result.is_err(), "expected missing strike to fail");
    }
}

#[cfg(test)]
mod resolution_tests {
    use crate::{
        core::makeinstrument::test_support::{empty_market, p, reference},
        prelude::*,
    };

    #[test]
    fn cap_resolves_relative_start_and_maturity() -> Result<()> {
        let market = empty_market(reference());
        let ctx = &market;
        let cap = MakeCapFloor::default()
            .with_identifier("cap".into())
            .with_start_tenor(p("0D")?)
            .with_tenor(p("2Y")?)
            .with_notional(100_000.0)
            .with_strike(0.04)
            .with_currency(Currency::EUR)
            .with_market_index(MarketIndex::EURIBOR3m)
            .with_cap_floor_type(CapFloorType::Cap)
            .build_using(ctx)?;
        assert_eq!(cap.start_date(), reference());
        assert!(!cap.caplet_floorlets().is_empty());
        Ok(())
    }
}
