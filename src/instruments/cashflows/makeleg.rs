#[cfg(test)]
use crate::ad::recorded::Recorded;
use crate::{
    ad::scalar::Scalar,
    core::{
        instrument::AssetClass,
        makeinstrument::{resolve_date, MakeInstrument},
        trade::Side,
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    instruments::cashflows::{
        cashflow::SimpleCashflow,
        cashflowtype::{fixed_cashflow, floating_cashflow, CashflowType},
        leg::Leg,
    },
    instruments::fixedincome::loanrepaymentstructure::level_installment,
    rates::interestrate::InterestRate,
    time::{
        calendar::Calendar,
        calendars::{nullcalendar::NullCalendar, traits::IsCalendar},
        date::Date,
        enums::{BusinessDayConvention, DateGenerationRule, Frequency},
        period::Period,
        schedule::MakeSchedule,
    },
    utils::errors::{QSError, Result},
};
use std::collections::HashMap;

/// Enumeration for the type of rate used in the leg, either fixed or floating.
#[derive(Clone, Copy)]
pub enum RateType {
    /// Fixed rate
    Fixed,
    /// Floating rate
    Floating,
}

/// Payment structure for the leg.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PaymentStructure {
    /// Initial disbursement, regular coupons, and full principal redemption at maturity.
    Bullet,
    /// Fixed-rate equal coupon-plus-principal payments; floating rates are rejected.
    EqualPayments,
    /// Equal redemptions structure: principal is amortized in equal amounts over the payment schedule, with coupons calculated on the outstanding notional.
    EqualRedemptions,
    /// Initial disbursement and principal redemption at maturity, without coupons.
    Zero,
    /// Coupons plus the supplied disbursement/redemption date-amount maps;
    /// this is not an arbitrary payoff-program interface.
    Other,
}

/// [`MakeLeg`] is a builder for legs.
///
/// It supports fixed-rate, floating-rate, and option-embedded coupon legs
/// across several payment structures (bullet, equal payments, equal
/// redemptions, zero, or custom).
///
/// ## Example
/// ```rust
/// use quantsupport::prelude::*;
///
/// let rate = InterestRate::from_rate_definition(
///     Recorded::new(0.05),
///     RateDefinition::new(DayCounter::Actual360, Compounding::Simple, Frequency::Annual),
/// );
///
/// let leg = MakeLeg::default()
///     .with_start_date(Date::new(2024, 1, 1))
///     .with_end_date(Date::new(2025, 1, 1))
///     .with_notional(100_000.0)
///     .with_rate(rate)
///     .with_rate_type(RateType::Fixed)
///     .with_side(Side::ShortPay)
///     .with_currency(Currency::USD)
///     .with_payment_frequency(Frequency::Semiannual)
///     .with_forward_index(MarketIndex::SOFR)
///     .bullet()
///     .build()
///     .expect("failed to build leg");
///
/// // Initial advance, two semiannual coupons and principal at maturity.
/// assert_eq!(leg.cashflows().len(), 4);
/// ```
#[derive(Clone)]
pub struct MakeLeg<T: Scalar> {
    start_tenor: Option<Period>,
    first_coupon_tenor: Option<Period>,
    next_to_last_coupon_tenor: Option<Period>,
    // common fields
    leg_id: Option<usize>,
    start_date: Option<Date>,
    end_date: Option<Date>,
    first_coupon_date: Option<Date>,
    next_to_last_coupon_date: Option<Date>,
    payment_frequency: Option<Frequency>,
    tenor: Option<Period>,
    currency: Option<Currency>,
    side: Option<Side>,
    notional: Option<f64>,
    structure: Option<PaymentStructure>,
    redemptions: Option<HashMap<Date, f64>>,
    redemptions_tenors: Vec<(Period, f64)>,
    end_of_month: Option<bool>,
    calendar: Option<Calendar>,
    business_day_convention: Option<BusinessDayConvention>,
    termination_date_convention: Option<BusinessDayConvention>,
    date_generation_rule: Option<DateGenerationRule>,
    discount_index: Option<MarketIndex>,
    rate_type: Option<RateType>,

    // floating rate specific fields
    spread: Option<f64>,
    forward_index: Option<MarketIndex>,

    // fixed rate specific fields
    rate: Option<InterestRate<T>>,
    disbursements: Option<HashMap<Date, f64>>,
    disbursements_tenors: Vec<(Period, f64)>,

    // asset class
    asset_class: AssetClass,

    // option-embedded structures
    floorlet_strike: Option<f64>,
    caplet_strike: Option<f64>,
    // payoff_ops: Option<PayoffOps>, for later
}

impl<T> Default for MakeLeg<T>
where
    T: Scalar,
{
    fn default() -> Self {
        Self {
            start_tenor: None,
            first_coupon_tenor: None,
            next_to_last_coupon_tenor: None,
            leg_id: None,
            start_date: None,
            end_date: None,
            first_coupon_date: None,
            next_to_last_coupon_date: None,
            payment_frequency: None,
            tenor: None,
            currency: None,
            side: None,
            notional: None,
            structure: None,
            redemptions: None,
            redemptions_tenors: Vec::new(),
            end_of_month: None,
            calendar: None,
            business_day_convention: None,
            termination_date_convention: None,
            date_generation_rule: None,
            rate_type: None,
            spread: None,
            discount_index: None,
            forward_index: None,
            rate: None,
            disbursements: None,
            disbursements_tenors: Vec::new(),
            asset_class: AssetClass::InterestRate,
            floorlet_strike: None,
            caplet_strike: None,
        }
    }
}

/// New, setters and getters
impl<T> MakeLeg<T>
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

    /// Sets first coupon date as a tenor from the resolved start date.
    /// Replaces an explicitly supplied first coupon date. Use `build_using` when an external anchor is needed.
    #[must_use]
    pub const fn with_first_coupon_tenor(mut self, tenor: Period) -> Self {
        self.first_coupon_tenor = Some(tenor);
        self.first_coupon_date = None;
        self
    }

    /// Sets the asset class for the leg.
    #[must_use]
    pub const fn with_asset_class(mut self, asset_class: AssetClass) -> Self {
        self.asset_class = asset_class;
        self
    }

    /// Sets the end of month flag.
    #[must_use]
    pub const fn with_end_of_month(mut self, end_of_month: Option<bool>) -> Self {
        self.end_of_month = end_of_month;
        self
    }

    /// Set the leg id.
    #[must_use]
    pub const fn with_leg_id(mut self, leg_id: usize) -> Self {
        self.leg_id = Some(leg_id);
        self
    }

    /// Sets the first coupon date.
    #[must_use]
    pub const fn with_first_coupon_date(mut self, first_coupon_date: Option<Date>) -> Self {
        self.first_coupon_date = first_coupon_date;
        self.first_coupon_tenor = None;
        self
    }

    /// Sets the floor of each coupon. This is only relevant for option-embedded structures (floating rate coupons).
    #[must_use]
    pub const fn with_floorlet_strike(mut self, floor: Option<f64>) -> Self {
        self.floorlet_strike = floor;
        self
    }

    /// Sets the cap of each coupon. This is only relevant for option-embedded structures (floating rate coupons).
    #[must_use]
    pub const fn with_caplet_strike(mut self, cap: Option<f64>) -> Self {
        self.caplet_strike = cap;
        self
    }

    /// Sets the rate type.
    #[must_use]
    pub const fn with_rate_type(mut self, rate_type: RateType) -> Self {
        self.rate_type = Some(rate_type);
        self
    }

    /// Sets the currency.
    #[must_use]
    pub const fn with_currency(mut self, currency: Currency) -> Self {
        self.currency = Some(currency);
        self
    }

    /// Sets the side.
    #[must_use]
    pub const fn with_side(mut self, side: Side) -> Self {
        self.side = Some(side);
        self
    }

    /// Sets the notional.
    #[must_use]
    pub const fn with_notional(mut self, notional: f64) -> Self {
        self.notional = Some(notional);
        self
    }

    /// Sets the calendar.
    #[must_use]
    pub fn with_calendar(mut self, calendar: Option<Calendar>) -> Self {
        self.calendar = calendar;
        self
    }

    /// Sets the business day convention.
    #[must_use]
    pub const fn with_business_day_convention(
        mut self,
        business_day_convention: Option<BusinessDayConvention>,
    ) -> Self {
        self.business_day_convention = business_day_convention;
        self
    }

    /// Sets the convention for adjusting the final schedule date.
    #[must_use]
    pub const fn with_termination_date_convention(
        mut self,
        convention: Option<BusinessDayConvention>,
    ) -> Self {
        self.termination_date_convention = convention;
        self
    }

    /// Sets the date generation rule.
    #[must_use]
    pub const fn with_date_generation_rule(
        mut self,
        date_generation_rule: Option<DateGenerationRule>,
    ) -> Self {
        self.date_generation_rule = date_generation_rule;
        self
    }

    /// Sets the start date.
    #[must_use]
    pub const fn with_start_date(mut self, start_date: Date) -> Self {
        self.start_date = Some(start_date);
        self.start_tenor = None;
        self
    }

    /// Sets the end date.
    #[must_use]
    pub const fn with_end_date(mut self, end_date: Date) -> Self {
        self.end_date = Some(end_date);
        self.tenor = None;
        self
    }

    /// Sets the disbursements.
    #[must_use]
    pub fn with_disbursements(mut self, disbursements: HashMap<Date, f64>) -> Self {
        self.disbursements = Some(disbursements);
        self.disbursements_tenors.clear();
        self
    }

    /// Sets the redemptions.
    #[must_use]
    pub fn with_redemptions(mut self, redemptions: HashMap<Date, f64>) -> Self {
        self.redemptions = Some(redemptions);
        self.redemptions_tenors.clear();
        self
    }

    /// Sets the rate.
    #[must_use]
    pub const fn with_rate(mut self, rate: InterestRate<T>) -> Self {
        self.rate = Some(rate);
        self
    }

    /// Sets the tenor.
    #[must_use]
    pub const fn with_tenor(mut self, tenor: Period) -> Self {
        self.tenor = Some(tenor);
        self.end_date = None;
        self
    }

    /// Sets the payment frequency.
    #[must_use]
    pub const fn with_payment_frequency(mut self, frequency: Frequency) -> Self {
        self.payment_frequency = Some(frequency);
        self
    }

    /// Sets disbursements as amounts at tenors from the resolved start date.
    #[must_use]
    pub fn with_disbursements_tenors(mut self, values: Vec<(Period, f64)>) -> Self {
        self.disbursements_tenors = values;
        self.disbursements = None;
        self
    }

    /// Sets redemptions as amounts at tenors from the resolved start date.
    #[must_use]
    pub fn with_redemptions_tenors(mut self, values: Vec<(Period, f64)>) -> Self {
        self.redemptions_tenors = values;
        self.redemptions = None;
        self
    }

    /// Sets the discounting index for cashflows.
    #[must_use]
    pub fn with_discount_index(mut self, market_index: Option<MarketIndex>) -> Self {
        self.discount_index = market_index;
        self
    }

    /// Sets the forward index for floating rate or option-embedded legs.
    #[must_use]
    pub fn with_forward_index(mut self, market_index: MarketIndex) -> Self {
        self.forward_index = Some(market_index);
        self
    }

    /// Sets the spread for floating rate or option-embedded legs.
    #[must_use]
    pub const fn with_spread(mut self, spread: f64) -> Self {
        self.spread = Some(spread);
        self
    }

    /// Sets the structure to bullet.
    #[must_use]
    pub const fn bullet(mut self) -> Self {
        self.structure = Some(PaymentStructure::Bullet);
        self
    }

    /// Sets the structure to equal redemptions.
    #[must_use]
    pub const fn equal_redemptions(mut self) -> Self {
        self.structure = Some(PaymentStructure::EqualRedemptions);
        self
    }

    /// Sets the structure to zero.
    #[must_use]
    pub const fn zero(mut self) -> Self {
        self.structure = Some(PaymentStructure::Zero);
        self.payment_frequency = Some(Frequency::Once);
        self
    }

    /// Splits a fixed-rate leg into equal payments of principal plus interest.
    /// Each coupon pays simple interest on the outstanding principal using
    /// the rate's day-count convention. The final payment retires the balance.
    #[must_use]
    pub const fn equal_payments(mut self) -> Self {
        self.structure = Some(PaymentStructure::EqualPayments);
        self
    }

    /// Sets the structure to other.
    #[must_use]
    pub const fn other(mut self) -> Self {
        self.structure = Some(PaymentStructure::Other);
        self.payment_frequency = Some(Frequency::OtherFrequency);
        self
    }

    /// Sets the structure.
    #[must_use]
    pub const fn with_structure(mut self, structure: PaymentStructure) -> Self {
        self.structure = Some(structure);
        self
    }
}

enum LegType {
    FixedRate,
    FloatingRate,
    OptionEmbedded,
}

impl<T> MakeLeg<T>
where
    T: Scalar,
{
    /// Checks the consistency of the configured fields and infers the leg type.
    fn check_leg_type(&self) -> Result<LegType> {
        match self.rate_type {
            Some(RateType::Fixed) => {
                if self.caplet_strike.is_some() || self.floorlet_strike.is_some() {
                    Err(QSError::InvalidValueErr(
                        "Caplet and floorlet strikes should not be set for fixed rate leg".into(),
                    ))
                } else {
                    Ok(LegType::FixedRate)
                }
            }
            Some(RateType::Floating) => {
                if self.structure == Some(PaymentStructure::EqualPayments) {
                    return Err(QSError::InvalidValueErr(
                        "Equal payments structure is not compatible with floating rate leg".into(),
                    ));
                }
                if self.caplet_strike.is_some() || self.floorlet_strike.is_some() {
                    Ok(LegType::OptionEmbedded)
                } else {
                    Ok(LegType::FloatingRate)
                }
            }
            None => Err(QSError::ValueNotSetErr("Rate type".into())),
        }
    }
}

/// Helper function to build fixed rate coupons from a vector of notionals and schedule dates.
fn build_fixed_rate_coupons_from_notionals<T>(
    cashflows: &mut Vec<CashflowType<T>>,
    dates: &[Date],
    notionals: &[f64],
    rate: InterestRate<T>,
) -> Result<()>
where
    T: Scalar,
{
    if dates.len() - 1 != notionals.len() {
        Err(QSError::InvalidValueErr(
            "Dates and notionals must have the same length".to_string(),
        ))?;
    }
    if dates.len() < 2 {
        Err(QSError::InvalidValueErr(
            "Dates must have at least two elements".to_string(),
        ))?;
    }
    for (date_pair, notional) in dates.windows(2).zip(notionals) {
        let d1 = date_pair[0];
        let d2 = date_pair[1];
        cashflows.push(fixed_cashflow(*notional, rate, d1, d2, d2)?);
    }
    Ok(())
}

/// Helper function to build floating rate coupons from a vector of notionals and schedule dates.
fn build_floating_rate_coupons_from_notionals<T>(
    cashflows: &mut Vec<CashflowType<T>>,
    dates: &[Date],
    notionals: &[f64],
    spread: T,
    market_index: &MarketIndex,
) -> Result<()>
where
    T: Scalar,
{
    if dates.len() - 1 != notionals.len() {
        Err(QSError::InvalidValueErr(
            "Dates and notionals must have the same length".to_string(),
        ))?;
    }
    if dates.len() < 2 {
        Err(QSError::InvalidValueErr(
            "Dates must have at least two elements".to_string(),
        ))?;
    }
    for (date_pair, notional) in dates.windows(2).zip(notionals) {
        let d1 = date_pair[0];
        let d2 = date_pair[1];
        cashflows.push(floating_cashflow(
            *notional,
            market_index.clone(),
            spread,
            None,
            None,
            d1,
            d2,
            d2,
        )?);
    }
    Ok(())
}

/// Builds option-embedded coupons from aligned schedule dates and period notionals.
fn build_embedded_option_coupons_from_notionals<T>(
    cashflows: &mut Vec<CashflowType<T>>,
    dates: &[Date],
    notionals: &[f64],
    spread: T,
    market_index: &MarketIndex,
    floorlet_strike: Option<f64>,
    caplet_strike: Option<f64>,
) -> Result<()>
where
    T: Scalar,
{
    if dates.len() - 1 != notionals.len() {
        Err(QSError::InvalidValueErr(
            "Dates and notionals must have the same length".to_string(),
        ))?;
    }
    if dates.len() < 2 {
        Err(QSError::InvalidValueErr(
            "Dates must have at least two elements".to_string(),
        ))?;
    }

    if floorlet_strike.is_none() && caplet_strike.is_none() {
        Err(QSError::InvalidValueErr(
            "At least one of floorlet or caplet strike must be set for option-embedded coupons"
                .to_string(),
        ))?;
    }

    for (date_pair, notional) in dates.windows(2).zip(notionals) {
        let d1 = date_pair[0];
        let d2 = date_pair[1];
        cashflows.push(floating_cashflow(
            *notional,
            market_index.clone(),
            spread,
            floorlet_strike.map(|strike| strike + spread.value()),
            caplet_strike.map(|strike| strike + spread.value()),
            d1,
            d2,
            d2,
        )?);
    }
    Ok(())
}

/// Helper function to add cashflows to a vector based on dates, amounts and cashflow type (0 for redemption, 1 for disbursement).
fn add_cashflows_to_vec<T>(
    cashflows: &mut Vec<CashflowType<T>>,
    dates: &[Date],
    amounts: &[f64],
    cashflow_type: usize,
) where
    T: Scalar,
{
    for (date, amount) in dates.iter().zip(amounts) {
        let cashflow = SimpleCashflow::new(*amount, *date);
        match cashflow_type {
            0 => cashflows.push(CashflowType::Redemption(cashflow)),
            1 => cashflows.push(CashflowType::Disbursement(cashflow)),
            _ => (),
        }
    }
}

/// Generates a vector of notionals based on the payment structure.
fn notionals_vector(n: usize, notional: f64, structure: PaymentStructure) -> Vec<f64> {
    match structure {
        PaymentStructure::Bullet => vec![notional; n],
        PaymentStructure::EqualRedemptions => {
            let redemptions = vec![
                notional
                    / f64::from(u32::try_from(n).unwrap_or_else(|_| {
                        panic!("notional schedule length should fit in u32")
                    }));
                n
            ];
            let mut results = Vec::new();
            let mut sum = 0.0;
            for r in redemptions {
                results.push(notional - sum);
                sum += r;
            }
            results
        }
        PaymentStructure::Zero => vec![notional; 1],
        _ => vec![],
    }
}

/// Discounts each instalment back to the start of the leg, then splits
/// the level payment into interest and principal on each payment date.
fn calculate_equal_payment_redemptions<T: Scalar>(
    dates: &[Date],
    rate: InterestRate<T>,
    notional: f64,
) -> Result<Vec<f64>> {
    // FixedRateCoupon pays simple interest on the outstanding balance.
    // Use the same accrual fraction for both the payment and its interest component.
    let coupon_rate = rate.rate().value();
    let day_counter = rate.day_counter();
    let period_rates = dates
        .windows(2)
        .map(|period| coupon_rate * day_counter.year_fraction(period[0], period[1]));
    let payment = level_installment(notional, 0.0, period_rates.clone())?;
    let mut balance = notional;
    let mut redemptions = Vec::with_capacity(period_rates.len());
    for period_rate in period_rates {
        let interest = balance * period_rate;
        let principal = payment - interest;
        balance -= principal;
        redemptions.push(principal);
    }
    Ok(redemptions)
}

impl<T: Scalar> MakeLeg<T> {
    /// Sets the last regular coupon boundary before maturity.
    #[must_use]
    pub const fn with_next_to_last_coupon_date(mut self, date: Option<Date>) -> Self {
        self.next_to_last_coupon_date = date;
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

impl<T: Scalar> MakeInstrument for MakeLeg<T> {
    type Instrument = Leg<T>;

    fn is_resolved(&self) -> bool {
        self.start_tenor.is_none()
            && self.first_coupon_tenor.is_none()
            && self.next_to_last_coupon_tenor.is_none()
            && self.tenor.is_none()
            && self.redemptions_tenors.is_empty()
            && self.disbursements_tenors.is_empty()
    }

    /// Builds the leg from the configured [`MakeLeg`] builder.
    ///
    /// # Errors
    /// Returns an error if required builder fields are missing or inconsistent.
    #[allow(clippy::too_many_lines)]
    fn build(&self) -> Result<Self::Instrument> {
        if !self.is_resolved() {
            return Err(QSError::UnresolvedProductErr(
                "MakeLeg has unresolved date tenors. Supply the corresponding absolute dates or call maker.build_using(&context)".into(),
            ));
        }
        if [
            self.start_date,
            self.end_date,
            self.first_coupon_date,
            self.next_to_last_coupon_date,
        ]
        .contains(&Some(Date::empty()))
        {
            return Err(QSError::InvalidValueErr(
                "MakeLeg dates must not be empty".into(),
            ));
        }
        let mut cashflows = Vec::new();
        let structure = self
            .structure
            .ok_or_else(|| QSError::ValueNotSetErr("Structure".into()))?;

        let payment_frequency = self
            .payment_frequency
            .ok_or_else(|| QSError::ValueNotSetErr("Payment frequency".into()))?;

        let side = self
            .side
            .ok_or_else(|| QSError::ValueNotSetErr("Side".into()))?;
        let currency = self
            .currency
            .ok_or_else(|| QSError::ValueNotSetErr("Currency".into()))?;

        let leg_id = self.leg_id.unwrap_or(0);
        match structure {
            PaymentStructure::Bullet => {
                let leg_type = self.check_leg_type()?;
                let start_date = self
                    .start_date
                    .ok_or_else(|| QSError::ValueNotSetErr("Start date".into()))?;
                let end_date = self
                    .end_date
                    .ok_or_else(|| QSError::ValueNotSetErr("End date".into()))?;

                let schedule_builder = MakeSchedule::new(start_date, end_date)
                    .with_frequency(payment_frequency)
                    .end_of_month(self.end_of_month.unwrap_or(false))
                    .with_calendar(
                        self.calendar
                            .clone()
                            .unwrap_or(Calendar::NullCalendar(NullCalendar::new())),
                    )
                    .with_convention(
                        self.business_day_convention
                            .unwrap_or(BusinessDayConvention::Unadjusted),
                    )
                    .with_termination_date_convention(
                        self.termination_date_convention
                            .unwrap_or(BusinessDayConvention::Unadjusted),
                    )
                    .with_rule(
                        self.date_generation_rule
                            .unwrap_or(DateGenerationRule::Forward),
                    );

                let schedule_builder = if let Some(date) = self.next_to_last_coupon_date {
                    schedule_builder.with_next_to_last_date(date)
                } else {
                    schedule_builder
                };
                let schedule = if let Some(date) = self.first_coupon_date {
                    if date > start_date {
                        schedule_builder.with_first_date(date).build()?
                    } else {
                        Err(QSError::InvalidValueErr(
                            "First coupon date must be after start date".into(),
                        ))?
                    }
                } else {
                    schedule_builder.build()?
                };

                let notional = self
                    .notional
                    .ok_or_else(|| QSError::ValueNotSetErr("Notional".into()))?;
                let side = self
                    .side
                    .ok_or_else(|| QSError::ValueNotSetErr("Side".into()))?;

                let first_date = vec![*schedule
                    .dates()
                    .first()
                    .ok_or_else(|| QSError::ValueNotSetErr("Schedule dates".into()))?];
                let last_date = vec![*schedule
                    .dates()
                    .last()
                    .ok_or_else(|| QSError::ValueNotSetErr("Schedule dates".into()))?];
                let notionals = notionals_vector(
                    schedule.dates().len() - 1,
                    notional,
                    PaymentStructure::Bullet,
                );

                add_cashflows_to_vec(&mut cashflows, &first_date, &[notional], 1);
                add_cashflows_to_vec(&mut cashflows, &last_date, &[notional], 0);

                match leg_type {
                    LegType::FixedRate => {
                        // create coupon cashflows
                        let rate = self
                            .rate
                            .ok_or_else(|| QSError::ValueNotSetErr("Rate".into()))?;

                        build_fixed_rate_coupons_from_notionals(
                            &mut cashflows,
                            schedule.dates(),
                            &notionals,
                            rate,
                        )?;

                        let leg = Leg::new(
                            leg_id,
                            cashflows,
                            currency,
                            self.discount_index.clone(),
                            None,
                            None,
                            self.rate,
                            side,
                            true,
                            self.asset_class,
                            schedule.dates()[1],
                            last_date[0],
                        );

                        Ok(leg)
                    }
                    LegType::FloatingRate => {
                        // create coupon cashflows
                        let spread = self
                            .spread
                            .ok_or_else(|| QSError::ValueNotSetErr("Spread".into()))?;

                        let forward_index = self.forward_index.clone().ok_or_else(|| {
                            QSError::ValueNotSetErr("Forward Market Index".into())
                        })?;

                        build_floating_rate_coupons_from_notionals(
                            &mut cashflows,
                            schedule.dates(),
                            &notionals,
                            T::scalar(spread),
                            &forward_index,
                        )?;

                        let leg = Leg::new(
                            leg_id,
                            cashflows,
                            currency,
                            self.discount_index.clone(),
                            Some(forward_index),
                            Some(T::scalar(spread)),
                            None,
                            side,
                            true,
                            self.asset_class,
                            schedule.dates()[1],
                            last_date[0],
                        );
                        Ok(leg)
                    }
                    LegType::OptionEmbedded => {
                        let spread = self
                            .spread
                            .ok_or_else(|| QSError::ValueNotSetErr("Spread".into()))?;

                        let forward_index = self.forward_index.clone().ok_or_else(|| {
                            QSError::ValueNotSetErr("Forward Market Index".into())
                        })?;

                        build_embedded_option_coupons_from_notionals(
                            &mut cashflows,
                            schedule.dates(),
                            &notionals,
                            T::scalar(spread),
                            &forward_index,
                            self.floorlet_strike,
                            self.caplet_strike,
                        )?;

                        let leg = Leg::new(
                            leg_id,
                            cashflows,
                            currency,
                            self.discount_index.clone(),
                            Some(forward_index),
                            Some(T::scalar(spread)),
                            None,
                            side,
                            true,
                            self.asset_class,
                            schedule.dates()[1],
                            last_date[0],
                        );
                        Ok(leg)
                    }
                }
            }
            PaymentStructure::Other => {
                let disbursements = self
                    .disbursements
                    .clone()
                    .ok_or_else(|| QSError::ValueNotSetErr("Disbursements".into()))?;
                let redemptions = self
                    .redemptions
                    .clone()
                    .ok_or_else(|| QSError::ValueNotSetErr("Redemptions".into()))?;
                let notional = disbursements.values().fold(0.0, |acc, x| acc + x).abs();
                let redemption = redemptions.values().fold(0.0, |acc, x| acc + x).abs();
                if (notional - redemption).abs() > 0.000_001 {
                    return Err(QSError::InvalidValueErr(
                        "Notional and redemption must be equal".into(),
                    ));
                }

                // Add disbursements as CashflowType::Disbursement
                for (date, amount) in &disbursements {
                    cashflows.push(CashflowType::Disbursement(SimpleCashflow::new(
                        *amount, *date,
                    )));
                }

                // Add redemptions as CashflowType::Redemption
                for (date, amount) in &redemptions {
                    cashflows.push(CashflowType::Redemption(SimpleCashflow::new(
                        *amount, *date,
                    )));
                }

                // Derive first/last payment dates from the user-supplied date maps.
                let mut all_dates: Vec<Date> = disbursements
                    .keys()
                    .chain(redemptions.keys())
                    .copied()
                    .collect();
                all_dates.sort();
                let first_pay = all_dates
                    .first()
                    .copied()
                    .unwrap_or_else(|| Date::new(1970, 1, 1));
                let last_pay = all_dates
                    .last()
                    .copied()
                    .unwrap_or_else(|| Date::new(1970, 1, 1));

                let leg = Leg::new(
                    leg_id,
                    cashflows,
                    currency,
                    self.discount_index.clone(),
                    None,
                    None,
                    None,
                    side,
                    true,
                    self.asset_class,
                    first_pay,
                    last_pay,
                );

                Ok(leg)
            }
            PaymentStructure::EqualPayments => {
                let leg_type = self.check_leg_type()?;
                let start_date = self
                    .start_date
                    .ok_or_else(|| QSError::ValueNotSetErr("Start date".into()))?;
                let end_date = self
                    .end_date
                    .ok_or_else(|| QSError::ValueNotSetErr("End date".into()))?;
                let schedule_builder = MakeSchedule::new(start_date, end_date)
                    .with_frequency(payment_frequency)
                    .end_of_month(self.end_of_month.unwrap_or(false))
                    .with_calendar(
                        self.calendar
                            .clone()
                            .unwrap_or(Calendar::NullCalendar(NullCalendar::new())),
                    )
                    .with_convention(
                        self.business_day_convention
                            .unwrap_or(BusinessDayConvention::Unadjusted),
                    )
                    .with_termination_date_convention(
                        self.termination_date_convention
                            .unwrap_or(BusinessDayConvention::Unadjusted),
                    )
                    .with_rule(
                        self.date_generation_rule
                            .unwrap_or(DateGenerationRule::Backward),
                    );

                let schedule_builder = if let Some(date) = self.next_to_last_coupon_date {
                    schedule_builder.with_next_to_last_date(date)
                } else {
                    schedule_builder
                };
                let schedule = if let Some(date) = self.first_coupon_date {
                    if date > start_date {
                        schedule_builder.with_first_date(date).build()?
                    } else {
                        Err(QSError::InvalidValueErr(
                            "First coupon date must be after start date".into(),
                        ))?
                    }
                } else {
                    schedule_builder.build()?
                };

                let notional = self
                    .notional
                    .ok_or_else(|| QSError::ValueNotSetErr("Notional".into()))?;

                let first_date = vec![*schedule
                    .dates()
                    .first()
                    .ok_or_else(|| QSError::ValueNotSetErr("Schedule dates".into()))?];

                // Add initial disbursement
                add_cashflows_to_vec(&mut cashflows, &first_date, &[notional], 1);

                // Only FixedRate supports EqualPayments structure
                match leg_type {
                    LegType::FixedRate => {
                        let rate = self
                            .rate
                            .ok_or_else(|| QSError::ValueNotSetErr("Rate".into()))?;

                        let redemptions =
                            calculate_equal_payment_redemptions(schedule.dates(), rate, notional)?;

                        let mut notionals =
                            redemptions.iter().try_fold(vec![notional], |mut acc, x| {
                                let last = *acc.last().ok_or_else(|| {
                                    QSError::InvalidValueErr(
                                        "Notional schedule cannot be empty".into(),
                                    )
                                })?;
                                acc.push(last - x);
                                Ok::<_, QSError>(acc)
                            })?;

                        notionals.pop();

                        build_fixed_rate_coupons_from_notionals(
                            &mut cashflows,
                            schedule.dates(),
                            &notionals,
                            rate,
                        )?;

                        let redemption_dates: Vec<Date> =
                            schedule.dates().iter().skip(1).copied().collect();
                        add_cashflows_to_vec(&mut cashflows, &redemption_dates, &redemptions, 0);

                        let leg = Leg::new(
                            leg_id,
                            cashflows,
                            currency,
                            self.discount_index.clone(),
                            None,
                            None,
                            self.rate,
                            side,
                            true,
                            self.asset_class,
                            schedule.dates()[1],
                            *schedule
                                .dates()
                                .last()
                                .ok_or_else(|| QSError::InvalidValueErr("Empty schedule".into()))?,
                        );

                        Ok(leg)
                    }
                    LegType::FloatingRate | LegType::OptionEmbedded => {
                        Err(QSError::InvalidValueErr(
                            "EqualPayments structure is only supported for fixed rate legs".into(),
                        ))
                    }
                }
            }
            PaymentStructure::Zero => {
                let start_date = self
                    .start_date
                    .ok_or_else(|| QSError::ValueNotSetErr("Start date".into()))?;
                let end_date = self
                    .end_date
                    .ok_or_else(|| QSError::ValueNotSetErr("End date".into()))?;
                let schedule = MakeSchedule::new(start_date, end_date)
                    .with_frequency(payment_frequency)
                    .with_convention(
                        self.business_day_convention
                            .unwrap_or(BusinessDayConvention::Unadjusted),
                    )
                    .with_termination_date_convention(
                        self.termination_date_convention
                            .unwrap_or(BusinessDayConvention::Unadjusted),
                    )
                    .with_calendar(
                        self.calendar
                            .clone()
                            .unwrap_or(Calendar::NullCalendar(NullCalendar::new())),
                    )
                    .with_rule(
                        self.date_generation_rule
                            .unwrap_or(DateGenerationRule::Backward),
                    )
                    .build()?;

                let notional = self
                    .notional
                    .ok_or_else(|| QSError::ValueNotSetErr("Notional".into()))?;

                let first_date = vec![*schedule
                    .dates()
                    .first()
                    .ok_or_else(|| QSError::ValueNotSetErr("Schedule dates".into()))?];
                let last_date = vec![*schedule
                    .dates()
                    .last()
                    .ok_or_else(|| QSError::ValueNotSetErr("Schedule dates".into()))?];

                // Add initial disbursement
                add_cashflows_to_vec(&mut cashflows, &first_date, &[notional], 1);
                // Add final redemption
                add_cashflows_to_vec(&mut cashflows, &last_date, &[notional], 0);

                let leg = Leg::new(
                    leg_id,
                    cashflows,
                    currency,
                    self.discount_index.clone(),
                    None,
                    None,
                    None,
                    side,
                    true,
                    self.asset_class,
                    first_date[0],
                    last_date[0],
                );

                Ok(leg)
            }
            PaymentStructure::EqualRedemptions => {
                let leg_type = self.check_leg_type()?;
                let start_date = self
                    .start_date
                    .ok_or_else(|| QSError::ValueNotSetErr("Start date".into()))?;
                let end_date = self
                    .end_date
                    .ok_or_else(|| QSError::ValueNotSetErr("End date".into()))?;
                let schedule_builder = MakeSchedule::new(start_date, end_date)
                    .with_frequency(payment_frequency)
                    .end_of_month(self.end_of_month.unwrap_or(false))
                    .with_convention(
                        self.business_day_convention
                            .unwrap_or(BusinessDayConvention::Unadjusted),
                    )
                    .with_termination_date_convention(
                        self.termination_date_convention
                            .unwrap_or(BusinessDayConvention::Unadjusted),
                    )
                    .with_calendar(
                        self.calendar
                            .clone()
                            .unwrap_or(Calendar::NullCalendar(NullCalendar::new())),
                    )
                    .with_rule(
                        self.date_generation_rule
                            .unwrap_or(DateGenerationRule::Backward),
                    );

                let schedule_builder = if let Some(date) = self.next_to_last_coupon_date {
                    schedule_builder.with_next_to_last_date(date)
                } else {
                    schedule_builder
                };
                let schedule = if let Some(date) = self.first_coupon_date {
                    if date > start_date {
                        schedule_builder.with_first_date(date).build()?
                    } else {
                        Err(QSError::InvalidValueErr(
                            "First coupon date must be after start date".into(),
                        ))?
                    }
                } else {
                    schedule_builder.build()?
                };

                let notional = self
                    .notional
                    .ok_or_else(|| QSError::ValueNotSetErr("Notional".into()))?;

                let first_date = vec![*schedule
                    .dates()
                    .first()
                    .ok_or_else(|| QSError::ValueNotSetErr("Schedule dates".into()))?];

                let n = schedule.dates().len() - 1;
                let notionals = notionals_vector(n, notional, PaymentStructure::EqualRedemptions);
                let n_f64 = f64::from(u32::try_from(n).map_err(|_| {
                    QSError::InvalidValueErr("Redemption count exceeds u32".into())
                })?);
                let redemptions = vec![notional / n_f64; n];

                // Add initial disbursement
                add_cashflows_to_vec(&mut cashflows, &first_date, &[notional], 1);

                match leg_type {
                    LegType::FixedRate => {
                        let rate = self
                            .rate
                            .ok_or_else(|| QSError::ValueNotSetErr("Rate".into()))?;

                        build_fixed_rate_coupons_from_notionals(
                            &mut cashflows,
                            schedule.dates(),
                            &notionals,
                            rate,
                        )?;

                        let redemption_dates: Vec<Date> =
                            schedule.dates().iter().skip(1).copied().collect();
                        add_cashflows_to_vec(&mut cashflows, &redemption_dates, &redemptions, 0);

                        let leg = Leg::new(
                            leg_id,
                            cashflows,
                            currency,
                            self.discount_index.clone(),
                            None,
                            None,
                            self.rate,
                            side,
                            true,
                            self.asset_class,
                            schedule.dates()[1],
                            *schedule
                                .dates()
                                .last()
                                .ok_or_else(|| QSError::InvalidValueErr("Empty schedule".into()))?,
                        );

                        Ok(leg)
                    }
                    LegType::FloatingRate => {
                        let spread = self
                            .spread
                            .ok_or_else(|| QSError::ValueNotSetErr("Spread".into()))?;

                        let forward_index = self.forward_index.clone().ok_or_else(|| {
                            QSError::ValueNotSetErr("Forward Market Index".into())
                        })?;

                        build_floating_rate_coupons_from_notionals(
                            &mut cashflows,
                            schedule.dates(),
                            &notionals,
                            T::scalar(spread),
                            &forward_index,
                        )?;

                        let redemption_dates: Vec<Date> =
                            schedule.dates().iter().skip(1).copied().collect();
                        add_cashflows_to_vec(&mut cashflows, &redemption_dates, &redemptions, 0);

                        let leg = Leg::new(
                            leg_id,
                            cashflows,
                            currency,
                            self.discount_index.clone(),
                            Some(forward_index),
                            Some(T::scalar(spread)),
                            None,
                            side,
                            true,
                            self.asset_class,
                            schedule.dates()[1],
                            *schedule
                                .dates()
                                .last()
                                .ok_or_else(|| QSError::InvalidValueErr("Empty schedule".into()))?,
                        );
                        Ok(leg)
                    }
                    LegType::OptionEmbedded => {
                        let spread = self
                            .spread
                            .ok_or_else(|| QSError::ValueNotSetErr("Spread".into()))?;

                        let forward_index = self.forward_index.clone().ok_or_else(|| {
                            QSError::ValueNotSetErr("Forward Market Index".into())
                        })?;

                        build_embedded_option_coupons_from_notionals(
                            &mut cashflows,
                            schedule.dates(),
                            &notionals,
                            T::scalar(spread),
                            &forward_index,
                            self.floorlet_strike,
                            self.caplet_strike,
                        )?;

                        let redemption_dates: Vec<Date> =
                            schedule.dates().iter().skip(1).copied().collect();
                        add_cashflows_to_vec(&mut cashflows, &redemption_dates, &redemptions, 0);

                        let leg = Leg::new(
                            leg_id,
                            cashflows,
                            currency,
                            self.discount_index.clone(),
                            Some(forward_index),
                            Some(T::scalar(spread)),
                            None,
                            side,
                            true,
                            self.asset_class,
                            schedule.dates()[1],
                            *schedule
                                .dates()
                                .last()
                                .ok_or_else(|| QSError::InvalidValueErr("Empty schedule".into()))?,
                        );
                        Ok(leg)
                    }
                }
            }
        }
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
        resolved.end_date = Some(resolve_date(
            self.end_date,
            self.tenor,
            resolved
                .start_date
                .ok_or_else(|| QSError::ValueNotSetErr("start_date".into()))?,
            "end_date",
            date_calendar,
            date_convention,
            date_end_of_month,
        )?);
        resolved.tenor = None;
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
                    .end_date
                    .ok_or_else(|| QSError::ValueNotSetErr("maturity_date".into()))?,
                "next_to_last_coupon_date",
                date_calendar,
                date_convention,
                date_end_of_month,
            )?);
        }
        resolved.next_to_last_coupon_tenor = None;

        for (tenors, dates, unresolved, name) in [
            (
                &self.disbursements_tenors,
                &mut resolved.disbursements,
                &mut resolved.disbursements_tenors,
                "disbursements",
            ),
            (
                &self.redemptions_tenors,
                &mut resolved.redemptions,
                &mut resolved.redemptions_tenors,
                "redemptions",
            ),
        ] {
            if tenors.is_empty() {
                continue;
            }
            let start = resolved
                .start_date
                .ok_or_else(|| QSError::ValueNotSetErr("Start date".into()))?;
            let mut values = HashMap::new();
            for (tenor, amount) in tenors {
                let date = date_calendar.advance(
                    start,
                    *tenor,
                    Some(date_convention),
                    date_end_of_month,
                )?;
                if values.insert(date, *amount).is_some() {
                    return Err(QSError::InvalidValueErr(format!(
                        "Duplicate resolved {name} date"
                    )));
                }
            }
            *dates = Some(values);
            unresolved.clear();
        }
        Ok(resolved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        rates::{compounding::Compounding, interestrate::RateDefinition},
        time::daycounter::DayCounter,
    };

    #[test]
    fn leg_and_shared_definition_build_identical_bounded_coupons() -> Result<()> {
        let start = Date::new(2025, 1, 1);
        let end = Date::new(2026, 1, 1);
        let mut legacy = Vec::<CashflowType<f64>>::new();
        build_embedded_option_coupons_from_notionals(
            &mut legacy,
            &[start, end],
            &[100.0],
            0.01,
            &MarketIndex::SOFR,
            Some(0.01),
            Some(0.04),
        )?;
        let shared =
            CashflowType::<f64>::floating(MarketIndex::SOFR, 0.01, Some(0.02), Some(0.05))?
                .for_period(
                    100.0,
                    start,
                    end,
                    end,
                    Some(RateDefinition::new(
                        DayCounter::Actual365,
                        Compounding::Simple,
                        Frequency::Annual,
                    )),
                )?;
        let (
            CashflowType::OptionEmbeddedCoupon(legacy),
            CashflowType::OptionEmbeddedCoupon(shared),
        ) = (&legacy[0], shared)
        else {
            panic!("both constructors must produce bounded coupons");
        };
        for fixing in [-0.10, 0.03, 0.10] {
            let legacy_amount = legacy.clone().with_fixing(fixing).amount()?;
            let shared_amount = shared.clone().with_fixing(fixing).amount()?;
            assert!((legacy_amount - shared_amount).abs() < 1.0e-12);
        }
        assert!(build_embedded_option_coupons_from_notionals(
            &mut Vec::<CashflowType<f64>>::new(),
            &[start, end],
            &[100.0],
            0.01,
            &MarketIndex::SOFR,
            Some(0.04),
            Some(0.01),
        )
        .is_err());
        Ok(())
    }

    const PRINCIPAL_USD: f64 = 100_000.0;

    /// A USD advance on 1 January 2024 at 5% simple interest, ACT/360.
    fn fixed_leg() -> MakeLeg<Recorded> {
        let rate = InterestRate::from_rate_definition(
            Recorded::new(0.05),
            RateDefinition::new(
                DayCounter::Actual360,
                Compounding::Simple,
                Frequency::Annual,
            ),
        );
        MakeLeg::<Recorded>::default()
            .with_start_date(Date::new(2024, 1, 1))
            .with_end_date(Date::new(2025, 1, 1))
            .with_notional(PRINCIPAL_USD)
            .with_rate(rate)
            .with_rate_type(RateType::Fixed)
            .with_side(Side::ShortPay)
            .with_currency(Currency::USD)
            .with_payment_frequency(Frequency::Annual)
    }

    struct Payments {
        interest: Vec<(Date, f64)>,
        principal: Vec<(Date, f64)>,
    }

    /// Check the initial advance separately from the borrower's repayments.
    fn payments(leg: &Leg<Recorded>) -> Result<Payments> {
        use crate::instruments::cashflows::cashflow::Cashflow;

        let mut advances = Vec::new();
        let mut interest = Vec::new();
        let mut principal = Vec::new();
        for cashflow in leg.cashflows() {
            match cashflow {
                CashflowType::Disbursement(advance) => {
                    advances.push((advance.payment_date(), advance.amount()?));
                }
                CashflowType::Redemption(redemption) => {
                    principal.push((redemption.payment_date(), redemption.amount()?));
                }
                CashflowType::FixedRateCoupon(coupon) => {
                    interest.push((coupon.payment_date(), coupon.amount()?.value()));
                }
                _ => panic!("unexpected cashflow on a fixed-rate leg"),
            }
        }
        assert_eq!(advances, [(Date::new(2024, 1, 1), PRINCIPAL_USD)]);
        Ok(Payments {
            interest,
            principal,
        })
    }

    #[test]
    fn fixed_bullet_pays_leap_year_interest_and_principal_at_maturity() -> Result<()> {
        let leg = fixed_leg().bullet().build()?;
        let flows = payments(&leg)?;
        let maturity = Date::new(2025, 1, 1);
        assert_eq!(flows.principal, [(maturity, PRINCIPAL_USD)]);
        assert_eq!(flows.interest.len(), 1);
        assert_eq!(flows.interest[0].0, maturity);
        let expected = PRINCIPAL_USD * 0.05 * 366.0 / 360.0;
        assert!((flows.interest[0].1 - expected).abs() < 1e-8);
        Ok(())
    }

    #[test]
    fn zero_coupon_returns_only_the_principal_at_maturity() -> Result<()> {
        let leg = fixed_leg().zero().build()?;
        let flows = payments(&leg)?;
        assert_eq!(flows.interest, [] as [(Date, f64); 0]);
        assert_eq!(flows.principal, [(Date::new(2025, 1, 1), PRINCIPAL_USD)]);
        Ok(())
    }

    #[test]
    fn equal_redemptions_charge_interest_on_the_outstanding_balance() -> Result<()> {
        let leg = fixed_leg()
            .equal_redemptions()
            .with_payment_frequency(Frequency::Semiannual)
            .build()?;
        let flows = payments(&leg)?;
        let july = Date::new(2024, 7, 1);
        let maturity = Date::new(2025, 1, 1);
        assert_eq!(flows.principal, [(july, 50_000.0), (maturity, 50_000.0)]);
        assert_eq!(flows.interest.len(), 2);
        assert_eq!(flows.interest[0].0, july);
        assert_eq!(flows.interest[1].0, maturity);
        let first = PRINCIPAL_USD * 0.05 * 182.0 / 360.0;
        let second = 50_000.0 * 0.05 * 184.0 / 360.0;
        assert!((flows.interest[0].1 - first).abs() < 1e-8);
        assert!((flows.interest[1].1 - second).abs() < 1e-8);
        Ok(())
    }

    #[test]
    fn equal_payments_amortize_the_full_principal_across_unequal_periods() -> Result<()> {
        let leg = fixed_leg()
            .equal_payments()
            .with_payment_frequency(Frequency::Semiannual)
            .build()?;
        let flows = payments(&leg)?;
        assert_eq!(flows.principal.len(), 2);
        assert_eq!(flows.interest.len(), 2);
        let repaid: f64 = flows.principal.iter().map(|(_, amount)| amount).sum();
        assert!(
            (repaid - PRINCIPAL_USD).abs() < 1e-8,
            "principal repaid {repaid}"
        );

        // With period rates r1 = 5% × 182/360 and r2 = 5% × 184/360,
        // the two-period payment is principal × (1+r1) × (1+r2) / (2+r2).
        // Each installment is USD 51,910.663132 before rounding to cents.
        let expected = [
            (Date::new(2024, 7, 1), 2_527.777_778, 49_382.885_354),
            (Date::new(2025, 1, 1), 1_293.548_485, 50_617.114_646),
        ];
        for (index, (date, interest, principal)) in expected.into_iter().enumerate() {
            let (coupon_date, coupon) = flows.interest[index];
            let (repayment_date, repayment) = flows.principal[index];
            assert_eq!(coupon_date, date);
            assert_eq!(repayment_date, date);
            assert!((coupon - interest).abs() < 1e-6);
            assert!((repayment - principal).abs() < 1e-6);
            assert!((coupon + repayment - 51_910.663_132).abs() < 1e-6);
        }
        Ok(())
    }

    #[test]
    fn level_payments_use_the_same_simple_accrual_as_fixed_coupons() -> Result<()> {
        // FixedRateCoupon pays the stated rate times the accrual fraction,
        // even if the rate definition specifies compounding for discounting.
        for compounding in [Compounding::Compounded, Compounding::Continuous] {
            let rate = InterestRate::new(
                Recorded::new(0.05),
                compounding,
                Frequency::Annual,
                DayCounter::Actual365,
            );
            let leg = fixed_leg()
                .with_rate(rate)
                .equal_payments()
                .with_payment_frequency(Frequency::Semiannual)
                .build()?;
            let flows = payments(&leg)?;
            assert_eq!(flows.principal.len(), 2);
            assert_eq!(flows.interest.len(), 2);
            let first_payment = flows.interest[0].1 + flows.principal[0].1;
            let last_payment = flows.interest[1].1 + flows.principal[1].1;
            assert!(
                (first_payment - last_payment).abs() < 1e-8,
                "{compounding:?}: {first_payment} and {last_payment}"
            );
            assert!((flows.principal[0].1 + flows.principal[1].1 - PRINCIPAL_USD).abs() < 1e-8);
        }
        Ok(())
    }

    #[test]
    fn fixed_bullet_reports_the_specific_missing_input() -> Result<()> {
        let builder = || {
            MakeLeg::<Recorded>::default()
                .with_start_date(Date::new(2024, 1, 1))
                .with_end_date(Date::new(2025, 1, 1))
                .bullet()
                .with_rate_type(RateType::Fixed)
                .with_side(Side::ShortPay)
                .with_currency(Currency::USD)
                .with_payment_frequency(Frequency::Annual)
        };
        let rate =
            || InterestRate::from_rate_definition(Recorded::new(0.05), RateDefinition::default());

        let missing_notional = builder().with_rate(rate()).build();
        assert!(
            matches!(missing_notional, Err(QSError::ValueNotSetErr(field)) if field == "Notional")
        );
        let missing_rate = builder().with_notional(100_000.0).build();
        assert!(matches!(missing_rate, Err(QSError::ValueNotSetErr(field)) if field == "Rate"));

        let leg = builder()
            .with_notional(100_000.0)
            .with_rate(rate())
            .build()?;
        assert_eq!(leg.cashflows().len(), 3);
        Ok(())
    }

    #[test]
    fn test_other_structure_with_disbursements_and_redemptions() -> crate::TestResult {
        let start_date = Date::new(2024, 1, 1);
        let end_date = Date::new(2025, 1, 1);

        let mut disbursements = HashMap::new();
        disbursements.insert(start_date, 100_000.0);

        let mut redemptions = HashMap::new();
        redemptions.insert(end_date, 100_000.0);

        let leg_builder = MakeLeg::<Recorded>::default()
            .with_start_date(start_date)
            .with_end_date(end_date)
            .with_notional(100_000.0)
            .other()
            .with_side(Side::ShortPay)
            .with_currency(Currency::USD)
            .with_disbursements(disbursements)
            .with_redemptions(redemptions);

        let result = leg_builder.build();
        if let Err(e) = &result {
            panic!("Failed to build other structure leg: {e}");
        }

        let leg = result?;
        assert!(!leg.cashflows().is_empty(), "Leg should have cashflows");
        Ok(())
    }

    #[test]
    fn test_other_structure_unequal_notional_error() {
        let start_date = Date::new(2024, 1, 1);
        let end_date = Date::new(2025, 1, 1);

        let mut disbursements = HashMap::new();
        disbursements.insert(start_date, 100_000.0);

        let mut redemptions = HashMap::new();
        redemptions.insert(end_date, 95_000.0); // Unequal amount

        let leg_builder = MakeLeg::<Recorded>::default()
            .with_start_date(start_date)
            .with_end_date(end_date)
            .other()
            .with_side(Side::ShortPay)
            .with_currency(Currency::USD)
            .with_disbursements(disbursements)
            .with_redemptions(redemptions);

        let result = leg_builder.build();
        assert!(
            result.is_err(),
            "Should fail when disbursements and redemptions are unequal"
        );
    }
}

#[cfg(test)]
mod resolution_tests {
    use crate::{
        core::makeinstrument::test_support::{empty_market, p, reference},
        instruments::cashflows::makeleg::RateType,
        prelude::*,
        time::calendars::nullcalendar::NullCalendar,
    };

    #[test]
    fn leg_makers_resolve_custom_principal_dates() -> Result<()> {
        let market = empty_market(reference());
        let ctx = &market;
        let maker = MakeLeg::<f64>::default()
            .with_start_tenor(p("0D")?)
            .with_tenor(p("1Y")?)
            .with_currency(Currency::EUR)
            .with_side(Side::LongReceive)
            .with_payment_frequency(Frequency::Semiannual)
            .with_rate_type(RateType::Fixed)
            .with_rate(InterestRate::new(
                0.04,
                Compounding::Simple,
                Frequency::Annual,
                DayCounter::Actual365,
            ))
            .with_notional(100.0)
            .other()
            .with_disbursements_tenors(vec![(p("0D")?, 100.0)])
            .with_redemptions_tenors(vec![(p("1Y")?, 100.0)]);
        let leg = maker.build_using(ctx)?;
        assert!(!leg.cashflows().is_empty());
        assert!(maker.build().is_err());
        let duplicate = MakeLeg::<f64>::default()
            .with_start_tenor(p("0D")?)
            .with_tenor(p("1Y")?)
            .with_redemptions_tenors(vec![(p("12M")?, 50.0), (p("1Y")?, 50.0)]);
        assert!(duplicate.build_using(ctx).is_err());
        // The default context has no calendar adjustment.
        let null = Calendar::NullCalendar(NullCalendar::new());
        assert_eq!(
            null.advance(
                reference(),
                p("1Y")?,
                Some(BusinessDayConvention::Unadjusted),
                false
            )?,
            reference() + p("1Y")?
        );
        Ok(())
    }
}
