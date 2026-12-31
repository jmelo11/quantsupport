//! Contractual loan schedules built with existing coupon and redemption types.

use crate::{
    ad::scalar::Scalar,
    core::{
        instrument::AssetClass,
        makeinstrument::{resolve_date, MakeInstrument},
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            marketdata::{MarketDataProvider, MarketDataRequest},
            marketrequesttypes::{
                fixingrequest::FixingRequest, forwardraterequest::ForwardRateRequest,
            },
        },
        trade::Side,
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    instruments::{
        cashflows::{cashflow::SimpleCashflow, cashflowtype::CashflowType, leg::Leg},
        fixedincome::{
            loan::Loan,
            loanrepaymentstructure::{level_installment, LoanRepaymentStructure},
        },
    },
    models::{
        prepaymentmodel::PrepaymentModel,
        prepaymentmodelconfiguration::PrepaymentModelConfiguration,
    },
    time::{
        calendar::Calendar,
        calendars::{nullcalendar::NullCalendar, traits::IsCalendar},
        date::Date,
        daycounter::DayCounter,
        enums::{BusinessDayConvention, DateGenerationRule, Frequency, TimeUnit},
        period::Period,
        schedule::MakeSchedule,
    },
    utils::errors::{QSError, Result},
};
use std::{collections::HashSet, sync::Arc};

/// Builds contractual principal schedules.
///
/// Defaults belong to this builder:
/// monthly payments, French amortization, unadjusted dates, no
/// prepayment or credit, and 40% recovery. Index tenor and reset frequency come
/// from rate-index metadata. Accrual conventions belong to each coupon; floating
/// coupons default to the index day counter. Context-based resolution obtains the initial
/// floating all-in rate; an explicit amortization rate overrides it. The resolved
/// notionals stay fixed when market curves change.
///
/// Set the identifier, origination and maturity dates, positive principal,
/// currency, and coupon list before resolving the maker. [`Self::build`] handles
/// explicit dates and requires an amortization override for floating-first loans.
/// Rates, spreads, recovery, and balloon fractions are decimal values.
/// Coupon templates and custom prepayment models use the same scalar type `T`.
/// Coupon templates are positional, as for the stepped-coupon bond: the final
/// entry repeats through maturity. Floating-index changes start new reset grids.
#[derive(Clone, Default)]
pub struct MakeLoan<T: Scalar = f64> {
    start_tenor: Option<Period>,
    maturity_tenor: Option<Period>,
    first_coupon_tenor: Option<Period>,
    next_to_last_coupon_tenor: Option<Period>,
    first_coupon_date: Option<Date>,
    next_to_last_coupon_date: Option<Date>,
    date_generation_rule: Option<DateGenerationRule>,
    end_of_month: Option<bool>,
    identifier: Option<String>,
    start_date: Option<Date>,
    maturity_date: Option<Date>,
    notional: Option<f64>,
    coupons: Vec<CashflowType<T>>,
    repayment: Option<LoanRepaymentStructure>,
    currency: Option<Currency>,
    payment_frequency: Option<Frequency>,
    fixing_frequency: Option<Frequency>,
    amortization_rate: Option<f64>,
    prepayment: Option<PrepaymentModelConfiguration>,
    prepayment_tenors: Vec<(Period, f64)>,
    credit_index: Option<MarketIndex>,
    recovery: Option<f64>,
    fixing_lag: Option<i32>,
    index_tenor: Option<Period>,
    calendar: Option<Calendar>,
    business_day_convention: Option<BusinessDayConvention>,
    prepayment_function: Option<Arc<dyn PrepaymentModel<T>>>,
}

impl<T: Scalar> MakeLoan<T> {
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

    /// Sets the contract identifier.
    #[must_use]
    pub fn with_identifier(mut self, identifier: String) -> Self {
        self.identifier = Some(identifier);
        self
    }

    /// Sets the origination accrual date.
    #[must_use]
    pub const fn with_start_date(mut self, start_date: Date) -> Self {
        self.start_date = Some(start_date);
        self.start_tenor = None;
        self
    }

    /// Sets the final contractual accrual date.
    #[must_use]
    pub const fn with_maturity_date(mut self, maturity_date: Date) -> Self {
        self.maturity_date = Some(maturity_date);
        self.maturity_tenor = None;
        self
    }

    /// Selects forward or differentiate schedule generation and the location of a stub.
    #[must_use]
    pub const fn with_date_generation_rule(mut self, rule: DateGenerationRule) -> Self {
        self.date_generation_rule = Some(rule);
        self
    }

    /// Preserves month-end boundaries on the regular schedule grid.
    #[must_use]
    pub const fn with_end_of_month(mut self, enabled: bool) -> Self {
        self.end_of_month = Some(enabled);
        self
    }

    /// Sets the first coupon boundary, including a short or long first period.
    #[must_use]
    pub const fn with_first_coupon_date(mut self, date: Date) -> Self {
        self.first_coupon_date = Some(date);
        self.first_coupon_tenor = None;
        self
    }

    /// Sets the first coupon boundary relative to origination.
    #[must_use]
    pub const fn with_first_coupon_tenor(mut self, tenor: Period) -> Self {
        self.first_coupon_tenor = Some(tenor);
        self.first_coupon_date = None;
        self
    }

    /// Sets the penultimate coupon boundary, including a short or long last period.
    #[must_use]
    pub const fn with_next_to_last_coupon_date(mut self, date: Date) -> Self {
        self.next_to_last_coupon_date = Some(date);
        self.next_to_last_coupon_tenor = None;
        self
    }

    /// Sets the penultimate boundary relative to maturity, normally a negative tenor.
    #[must_use]
    pub const fn with_next_to_last_coupon_tenor(mut self, tenor: Period) -> Self {
        self.next_to_last_coupon_tenor = Some(tenor);
        self.next_to_last_coupon_date = None;
        self
    }

    /// Sets the original positive principal.
    #[must_use]
    pub const fn with_notional(mut self, notional: f64) -> Self {
        self.notional = Some(notional);
        self
    }

    /// Sets positional coupon templates, using the stepped-coupon bond convention.
    ///
    /// The list must be nonempty and no longer than the generated payment
    /// schedule. Its final entry repeats through maturity. Each fixed, floating,
    /// or bounded floating template is rebound to the period dates and principal.
    #[must_use]
    pub fn with_coupons(mut self, coupons: Vec<CashflowType<T>>) -> Self {
        self.coupons = coupons;
        self
    }

    /// Sets the contractual amortization structure.
    ///
    /// Defaults to French level initial instalments. Bullet repays all principal
    /// at maturity; balloon leaves a fraction of original principal for maturity.
    /// Principal is calculated at construction, before prepayment or credit.
    #[must_use]
    pub const fn with_repayment_structure(mut self, repayment: LoanRepaymentStructure) -> Self {
        self.repayment = Some(repayment);
        self
    }

    /// Sets the contract currency.
    #[must_use]
    pub const fn with_currency(mut self, currency: Currency) -> Self {
        self.currency = Some(currency);
        self
    }

    /// Sets the payment frequency, independently of resets.
    ///
    /// Defaults to monthly. Accrual dates are generated forward without calendar
    /// adjustment; only payment dates use the chosen calendar and convention.
    /// Frequencies without a positive period are rejected during construction.
    #[must_use]
    pub const fn with_payment_frequency(mut self, frequency: Frequency) -> Self {
        self.payment_frequency = Some(frequency);
        self
    }

    /// Sets the reset frequency, independently of index tenor.
    ///
    /// Defaults to the index's metadata frequency, or the payment frequency for
    /// daily indices. Each reset must fall on a payment accrual boundary; several
    /// coupons may share a reset and its full index observation interval.
    #[must_use]
    pub const fn with_coupon_reset_frequency(mut self, frequency: Frequency) -> Self {
        self.fixing_frequency = Some(frequency);
        self
    }

    /// Attaches the conditional prepayment configuration, checked during build.
    ///
    /// Defaults to no prepayment. The pricer applies the function after scheduled
    /// principal; the generated contractual cashflows do not include prepayments.
    /// A function supplied by [`Self::with_custom_prepayment_model`] takes precedence.
    #[must_use]
    pub fn with_prepayment_configuration(
        mut self,
        prepayment: PrepaymentModelConfiguration,
    ) -> Self {
        self.prepayment = Some(prepayment);
        self.prepayment_tenors.clear();
        self
    }

    /// Sets annual CPR observations at tenors from the resolved loan start.
    /// The observations must resolve to strictly increasing dates.
    #[must_use]
    pub fn with_prepayment_tenors(mut self, points: Vec<(Period, f64)>) -> Self {
        self.prepayment_tenors = points;
        self.prepayment = None;
        self
    }

    /// Sets the credit survival curve index.
    ///
    /// Must be a `MarketIndex::Credit` variant. Without an index, valuation
    /// assumes no default; setting one does not change contractual amortization.
    #[must_use]
    pub fn with_credit_curve_index(mut self, credit_index: MarketIndex) -> Self {
        self.credit_index = Some(credit_index);
        self
    }

    /// Sets the fraction of principal recovered on default.
    ///
    /// Defaults to 0.4; construction requires a finite fraction in [0, 1].
    /// The pricer applies recovery to opening principal at the payment date.
    #[must_use]
    pub const fn with_recovery_fraction(mut self, recovery: f64) -> Self {
        self.recovery = Some(recovery);
        self
    }

    /// Sets the business-day fixing lag.
    ///
    /// Defaults to zero; must be nonnegative. The builder moves backwards from
    /// each reset date using the selected calendar and the Preceding convention.
    #[must_use]
    pub const fn with_fixing_lag_business_days(mut self, fixing_lag: i32) -> Self {
        self.fixing_lag = Some(fixing_lag);
        self
    }

    /// Sets the forward-rate tenor.
    ///
    /// Defaults to the index's metadata frequency and must have positive length.
    /// This observation period is independent of payment and reset frequencies;
    /// its start/end dates use `ModifiedFollowing` with the selected calendar.
    #[must_use]
    pub const fn with_index_observation_tenor(mut self, index_tenor: Period) -> Self {
        self.index_tenor = Some(index_tenor);
        self
    }

    /// Sets the payment and fixing calendar.
    ///
    /// Defaults to a null calendar. Contractual accrual boundaries stay unadjusted.
    #[must_use]
    pub fn with_calendar(mut self, calendar: Calendar) -> Self {
        self.calendar = Some(calendar);
        self
    }

    /// Sets the payment date adjustment convention.
    ///
    /// Defaults to Unadjusted. This affects payment dates, including the final
    /// payment, without moving accrual boundaries or changing fixing conventions.
    #[must_use]
    pub const fn with_business_day_convention(mut self, convention: BusinessDayConvention) -> Self {
        self.business_day_convention = Some(convention);
        self
    }

    /// Initial all-in rate used only to generate contractual amortization.
    ///
    /// An annual decimal override. Without it, resolution uses the first fixed
    /// coupon or the first floating observation plus its spread and payoff rules.
    /// [`Self::build`] requires this override for floating-first amortizing loans
    /// because it has no market context. An explicit rate is never replaced.
    #[must_use]
    pub const fn with_initial_amortization_rate(mut self, rate: f64) -> Self {
        self.amortization_rate = Some(rate);
        self
    }

    /// Attaches an arbitrary conditional prepayment function for the pricer.
    ///
    /// Overrides the portable configuration and is omitted from serialization.
    /// The model's state and returned probability use the builder's scalar type `T`.
    /// The function must return a finite interval probability in [0, 1]. A custom
    /// model needing a refinancing observation must implement
    /// [`PrepaymentModel::requires_refinancing_benchmark`]; a closure uses the default `false`.
    #[must_use]
    pub fn with_custom_prepayment_model(
        mut self,
        function: impl PrepaymentModel<T> + 'static,
    ) -> Self {
        self.prepayment_function = Some(Arc::new(function));
        self
    }
}

/// Builds the reset observation shared by cashflow construction and initial-rate resolution.
fn loan_coupon_observation(
    index: &MarketIndex,
    reset_date: Date,
    fixing_lag: i32,
    index_tenor: Option<Period>,
    calendar: &Calendar,
) -> Result<ForwardRateRequest> {
    if fixing_lag < 0 {
        return Err(QSError::InvalidValueErr(
            "Loan fixing lag must be nonnegative".into(),
        ));
    }
    if index_tenor.is_some_and(|tenor| tenor.length() <= 0) {
        return Err(QSError::InvalidValueErr(
            "Loan index tenor must be positive".into(),
        ));
    }
    let fixing_date = calendar.advance(
        reset_date,
        Period::new(-fixing_lag, TimeUnit::Days),
        Some(BusinessDayConvention::Preceding),
        false,
    )?;
    let start = calendar.adjust(reset_date, Some(BusinessDayConvention::ModifiedFollowing));
    let tenor = index_tenor.unwrap_or(require_positive_schedule_period(
        index.rate_index_details()?.frequency(),
    )?);
    let end = calendar.advance(
        start,
        tenor,
        Some(BusinessDayConvention::ModifiedFollowing),
        false,
    )?;
    Ok(ForwardRateRequest::new(index.clone(), fixing_date)
        .with_start_date(start)
        .with_end_date(end))
}

/// Requests only the data needed to fix the initial contractual amortization rate.
fn initial_index_rate(
    market: &dyn MarketDataProvider,
    observation: &ForwardRateRequest,
) -> Result<f64> {
    let request = if market.anchor_fixings() && observation.fixing_date() < market.evaluation_date()
    {
        MarketDataRequest::default().with_fixings_request(vec![FixingRequest::new(
            observation.market_index(),
            observation.fixing_date(),
        )])
    } else {
        MarketDataRequest::default().with_constructed_elements_request(vec![
            ConstructedElementRequest::DiscountCurve {
                market_index: observation.market_index(),
            },
        ])
    };
    let data = market.handle_request(&request)?;
    Ok(observation
        .resolve_index_rate(&data, market.evaluation_date(), market.anchor_fixings())?
        .value())
}

/// Returns the projection index for floating or bounded-floating coupon templates.
const fn coupon_projection_index<T: Scalar>(coupon: &CashflowType<T>) -> Option<&MarketIndex> {
    match coupon {
        CashflowType::FloatingRateCoupon(coupon) => Some(coupon.market_index()),
        CashflowType::OptionEmbeddedCoupon(coupon) => Some(coupon.market_index()),
        _ => None,
    }
}

/// Extracts a mandatory construction term, naming it in a missing-value error.
///
/// # Errors
/// Returns `ValueNotSetErr` when `value` is `None`.
fn require_loan_term<V>(value: Option<V>, name: &str) -> Result<V> {
    value.ok_or_else(|| QSError::ValueNotSetErr(name.into()))
}
/// Converts a schedule frequency into a strictly positive calendar period.
///
/// # Errors
/// Rejects frequencies that have no period or convert to a nonpositive length.
fn require_positive_schedule_period(frequency: Frequency) -> Result<Period> {
    Period::from_frequency(frequency)
        .filter(|period| period.length() > 0)
        .ok_or_else(|| QSError::InvalidValueErr("Unsupported loan frequency".into()))
}

/// Computes one opening contractual principal balance per accrual interval.
///
/// `period_rates` contains annual initial all-in rate times each interval's
/// accrual fraction. French/balloon instalments use cumulative annuity discount
/// factors, reserving the balloon fraction of original principal for maturity.
/// Bullet returns the original principal for every interval. The final balance
/// is redeemed in full by the caller. All arithmetic is `f64`, independent of AD
/// and market discount curves.
///
/// # Errors
/// Rejects empty schedules, nonpositive/nonfinite principal, nonfinite period
/// rates or rates at/below -1, invalid balloon fractions, invalid annuity factors,
/// and principal schedules that become nonpositive or increase.
pub fn calculate_contractual_opening_balances(
    principal: f64,
    period_rates: &[f64],
    repayment: &LoanRepaymentStructure,
) -> Result<Vec<f64>> {
    if period_rates.is_empty()
        || !principal.is_finite()
        || principal <= 0.0
        || period_rates
            .iter()
            .any(|rate| !rate.is_finite() || *rate <= -1.0)
    {
        return Err(QSError::InvalidValueErr(
            "Invalid loan amortization rate or schedule".into(),
        ));
    }
    let residual = match repayment {
        LoanRepaymentStructure::Balloon { residual_fraction } => *residual_fraction,
        _ => 0.0,
    };
    if !residual.is_finite() || !(0.0..=1.0).contains(&residual) {
        return Err(QSError::InvalidValueErr(
            "Loan balloon fraction must be in [0, 1]".into(),
        ));
    }
    if matches!(repayment, LoanRepaymentStructure::Bullet) {
        return Ok(vec![principal; period_rates.len()]);
    }
    let payment = level_installment(
        principal,
        principal * residual,
        period_rates.iter().copied(),
    )?;
    let mut balance = principal;
    let mut notionals = Vec::with_capacity(period_rates.len());
    for (position, rate) in period_rates.iter().enumerate() {
        notionals.push(balance);
        if position + 1 < period_rates.len() {
            let next = balance.mul_add(1.0 + rate, -payment);
            if !next.is_finite() || next <= 0.0 || next > principal.mul_add(1e-10, balance) {
                return Err(QSError::InvalidValueErr(
                    "Loan amortization must retain positive, nonincreasing principal".into(),
                ));
            }
            balance = next.min(balance);
        }
    }
    Ok(notionals)
}

impl<T: Scalar> MakeInstrument for MakeLoan<T> {
    type Instrument = Loan<T>;

    fn is_resolved(&self) -> bool {
        self.start_tenor.is_none()
            && self.maturity_tenor.is_none()
            && self.first_coupon_tenor.is_none()
            && self.next_to_last_coupon_tenor.is_none()
            && self.prepayment_tenors.is_empty()
            && (self.amortization_rate.is_some()
                || matches!(self.repayment, Some(LoanRepaymentStructure::Bullet))
                || self.coupons.first().is_none_or(|coupon| match coupon {
                    CashflowType::FloatingRateCoupon(coupon) => coupon.fixing().is_some(),
                    CashflowType::OptionEmbeddedCoupon(coupon) => coupon.fixing().is_some(),
                    _ => true,
                }))
    }

    /// Builds contractual cashflows from positional coupon templates.
    ///
    /// The last coupon repeats through maturity. Each contiguous run of the
    /// same floating index has its own reset grid; spread or cap/floor changes
    /// keep that grid. Principal uses the explicit initial amortization rate,
    /// or the first fixed coupon's rate when available, and stays contractual.
    ///
    /// # Errors
    /// Rejects missing/invalid terms, empty or oversized coupon lists, non-coupon
    /// entries, unaligned resets, and amortizing floating-first schedules without
    /// an explicit initial amortization rate.
    fn build(&self) -> Result<Self::Instrument> {
        let terms = self.validated_terms()?;
        let dates = self.payment_dates(&terms)?;
        let coupons = self.period_coupons(dates.len() - 1)?;
        let observations = self.coupon_observations(&terms, &dates, &coupons)?;
        let rate = self.initial_rate(coupons[0], &terms.repayment)?;
        let balances = Self::opening_balances(&terms, &dates, &coupons, rate)?;
        let cashflows = contractual_cashflows(&terms, &dates, &coupons, &observations, &balances)?;
        self.finish_loan(terms, cashflows, observations, rate)
    }

    fn build_using(&self, market: &dyn MarketDataProvider) -> Result<Self::Instrument> {
        let mut maker = self.resolve_dates(market.evaluation_date())?;
        if !maker.is_resolved() {
            let start = require_loan_term(maker.start_date, "Loan start date")?;
            let coupon = maker
                .coupons
                .first()
                .ok_or_else(|| QSError::ValueNotSetErr("Initial loan coupon".into()))?;
            let index = coupon_projection_index(coupon)
                .ok_or_else(|| QSError::InvalidValueErr("Invalid initial loan coupon".into()))?;
            let calendar = maker
                .calendar
                .clone()
                .unwrap_or_else(|| Calendar::NullCalendar(NullCalendar::new()));
            let observation = loan_coupon_observation(
                index,
                start,
                maker.fixing_lag.unwrap_or(0),
                maker.index_tenor,
                &calendar,
            )?;
            let fixing = initial_index_rate(market, &observation)?;
            let rate = match coupon {
                CashflowType::FloatingRateCoupon(coupon) => fixing + coupon.spread().value(),
                CashflowType::OptionEmbeddedCoupon(coupon) => {
                    coupon.payoff_ops().eval(fixing)? + coupon.spread().value()
                }
                _ => {
                    return Err(QSError::InvalidValueErr(
                        "Invalid initial loan coupon".into(),
                    ))
                }
            };
            maker.amortization_rate = Some(rate);
        }
        maker.build()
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
                require_loan_term(resolved.start_date, "Loan start date")?,
                "first_coupon_date",
                &calendar,
                convention,
                date_end_of_month,
            )?);
        }
        if self.next_to_last_coupon_date.is_some() || self.next_to_last_coupon_tenor.is_some() {
            resolved.next_to_last_coupon_date = Some(resolve_date(
                self.next_to_last_coupon_date,
                self.next_to_last_coupon_tenor,
                require_loan_term(resolved.maturity_date, "Loan maturity date")?,
                "next_to_last_coupon_date",
                &calendar,
                convention,
                date_end_of_month,
            )?);
        }
        resolved.first_coupon_tenor = None;
        resolved.next_to_last_coupon_tenor = None;

        if !self.prepayment_tenors.is_empty() {
            let start = resolved
                .start_date
                .ok_or_else(|| QSError::ValueNotSetErr("Loan start date".into()))?;
            resolved.prepayment = Some(PrepaymentModelConfiguration::CPRCurve(
                self.prepayment_tenors
                    .iter()
                    .map(|(tenor, rate)| {
                        Ok((
                            date_calendar.advance(
                                start,
                                *tenor,
                                Some(date_convention),
                                date_end_of_month,
                            )?,
                            *rate,
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?,
            ));
            resolved.prepayment_tenors.clear();
        }
        Ok(resolved)
    }
}

/// Validated inputs shared by schedule generation and contractual assembly.
struct LoanBuildTerms {
    identifier: String,
    start: Date,
    end: Date,
    notional: f64,
    currency: Currency,
    repayment: LoanRepaymentStructure,
    payment_period: Period,
    calendar: Calendar,
    convention: BusinessDayConvention,
    fixing_lag: i32,
}

impl<T: Scalar> MakeLoan<T> {
    /// Validates required contract inputs once, before allocating the schedule.
    fn validated_terms(&self) -> Result<LoanBuildTerms> {
        if !self.is_resolved() {
            return Err(QSError::UnresolvedProductErr(
                "MakeLoan has unresolved dates or initial floating rate; supply absolute dates and an initial amortization rate or call maker.build_using(&context)".into()));
        }
        let identifier = require_loan_term(self.identifier.clone(), "Loan identifier")?;
        let start = require_loan_term(self.start_date, "Loan start date")?;
        let end = require_loan_term(self.maturity_date, "Loan maturity date")?;
        let notional = require_loan_term(self.notional, "Loan notional")?;
        if identifier.trim().is_empty()
            || start == Date::empty()
            || end == Date::empty()
            || start >= end
            || !notional.is_finite()
            || notional <= 0.0
            || [self.first_coupon_date, self.next_to_last_coupon_date]
                .contains(&Some(Date::empty()))
        {
            return Err(QSError::InvalidValueErr(
                "Invalid loan identifier, dates or principal".into(),
            ));
        }
        let payment_period =
            require_positive_schedule_period(self.payment_frequency.unwrap_or(Frequency::Monthly))?;
        if let Some(frequency) = self.fixing_frequency {
            require_positive_schedule_period(frequency)?;
        }
        if self.index_tenor.is_some_and(|tenor| tenor.length() <= 0) {
            return Err(QSError::InvalidValueErr(
                "Loan index tenor must be positive".into(),
            ));
        }
        let fixing_lag = self.fixing_lag.unwrap_or(0);
        if fixing_lag < 0 {
            return Err(QSError::InvalidValueErr(
                "Loan fixing lag must be nonnegative".into(),
            ));
        }
        Ok(LoanBuildTerms {
            identifier,
            start,
            end,
            notional,
            currency: require_loan_term(self.currency, "Loan currency")?,
            repayment: self
                .repayment
                .clone()
                .unwrap_or(LoanRepaymentStructure::French),
            payment_period,
            calendar: self
                .calendar
                .clone()
                .unwrap_or_else(|| Calendar::NullCalendar(NullCalendar::new())),
            convention: self
                .business_day_convention
                .unwrap_or(BusinessDayConvention::Unadjusted),
            fixing_lag,
        })
    }

    /// Generates unadjusted accrual boundaries with explicit stub anchors.
    fn schedule(&self, start: Date, end: Date, tenor: Period) -> Result<Vec<Date>> {
        let mut schedule = MakeSchedule::new(start, end)
            .with_tenor(tenor)
            .with_rule(
                self.date_generation_rule
                    .unwrap_or(DateGenerationRule::Forward),
            )
            .end_of_month(self.end_of_month.unwrap_or(false));
        if let Some(date) = self
            .first_coupon_date
            .filter(|date| *date > start && *date < end)
        {
            schedule = schedule.with_first_date(date);
        }
        if let Some(date) = self
            .next_to_last_coupon_date
            .filter(|date| *date > start && *date < end)
        {
            schedule = schedule.with_next_to_last_date(date);
        }
        Ok(schedule.build()?.dates().clone())
    }

    /// Checks stub anchors before generating the payment grid.
    fn payment_dates(&self, terms: &LoanBuildTerms) -> Result<Vec<Date>> {
        for date in [self.first_coupon_date, self.next_to_last_coupon_date]
            .into_iter()
            .flatten()
        {
            if date <= terms.start || date >= terms.end {
                return Err(QSError::InvalidValueErr(
                    "Loan stub dates must lie inside the accrual schedule".into(),
                ));
            }
        }
        self.schedule(terms.start, terms.end, terms.payment_period)
    }

    /// Expands positional coupon templates by borrowing the final repeated entry.
    fn period_coupons(&self, periods: usize) -> Result<Vec<&CashflowType<T>>> {
        let last = self.coupons.last().ok_or_else(|| {
            QSError::InvalidValueErr("Loan requires at least one coupon definition".into())
        })?;
        if periods == 0 || self.coupons.len() > periods {
            return Err(QSError::InvalidValueErr(
                "Loan coupon list exceeds its payment schedule".into(),
            ));
        }
        for coupon in &self.coupons {
            coupon.validate_coupon()?;
        }
        Ok((0..periods)
            .map(|position| self.coupons.get(position).unwrap_or(last))
            .collect())
    }

    /// Builds one reset grid per contiguous floating-index segment.
    fn coupon_observations(
        &self,
        terms: &LoanBuildTerms,
        dates: &[Date],
        coupons: &[&CashflowType<T>],
    ) -> Result<Vec<Option<ForwardRateRequest>>> {
        let mut observations = Vec::with_capacity(coupons.len());
        let mut position = 0;
        while position < coupons.len() {
            let Some(index) = coupon_projection_index(coupons[position]) else {
                observations.push(None);
                position += 1;
                continue;
            };
            let end = (position + 1..coupons.len())
                .find(|next| coupon_projection_index(coupons[*next]) != Some(index))
                .unwrap_or(coupons.len());
            let index_frequency = index.rate_index_details()?.frequency();
            let frequency = self.fixing_frequency.unwrap_or_else(|| {
                if index_frequency == Frequency::Daily {
                    self.payment_frequency.unwrap_or(Frequency::Monthly)
                } else {
                    index_frequency
                }
            });
            let resets = self.schedule(
                dates[position],
                dates[end],
                require_positive_schedule_period(frequency)?,
            )?;
            if resets.iter().any(|date| dates.binary_search(date).is_err()) {
                return Err(QSError::InvalidValueErr(
                    "Loan resets must align with payment accrual boundaries".into(),
                ));
            }
            let mut reset = 0;
            while position < end {
                while reset + 1 < resets.len() && resets[reset + 1] <= dates[position] {
                    reset += 1;
                }
                observations.push(Some(loan_coupon_observation(
                    index,
                    resets[reset],
                    terms.fixing_lag,
                    self.index_tenor,
                    &terms.calendar,
                )?));
                position += 1;
            }
        }
        Ok(observations)
    }

    /// Resolves the initial construction rate without changing coupon terms.
    fn initial_rate(
        &self,
        coupon: &CashflowType<T>,
        repayment: &LoanRepaymentStructure,
    ) -> Result<f64> {
        if let Some(rate) = self.amortization_rate {
            return Ok(rate);
        }
        match coupon {
            CashflowType::FixedRateCoupon(coupon) => Ok(coupon.rate().rate().value()),
            _ if matches!(repayment, LoanRepaymentStructure::Bullet) => Ok(0.0),
            CashflowType::FloatingRateCoupon(coupon) => Ok(coupon
                .fixing()
                .ok_or_else(|| {
                    QSError::UnresolvedProductErr("Initial loan fixing is missing".into())
                })?
                .value()
                + coupon.spread().value()),
            CashflowType::OptionEmbeddedCoupon(coupon) => Ok(coupon.payoff_ops().eval(
                coupon
                    .fixing()
                    .ok_or_else(|| {
                        QSError::UnresolvedProductErr("Initial loan fixing is missing".into())
                    })?
                    .value(),
            )? + coupon.spread().value()),
            _ => Err(QSError::InvalidValueErr("Expected a loan coupon".into())),
        }
    }

    /// Recasts known fixed coupon steps; floating baseline rates use the construction rate.
    fn opening_balances(
        terms: &LoanBuildTerms,
        dates: &[Date],
        coupons: &[&CashflowType<T>],
        initial_rate: f64,
    ) -> Result<Vec<f64>> {
        if matches!(terms.repayment, LoanRepaymentStructure::Bullet) {
            return Ok(vec![terms.notional; coupons.len()]);
        }
        let fractions = dates
            .windows(2)
            .zip(coupons)
            .map(|(period, coupon)| Ok(coupon_basis(coupon)?.year_fraction(period[0], period[1])))
            .collect::<Result<Vec<_>>>()?;
        let quotes: Vec<_> = coupons
            .iter()
            .map(|coupon| match coupon {
                CashflowType::FixedRateCoupon(coupon) => Some(coupon.rate().rate().value()),
                _ => None,
            })
            .collect();
        let residual = match terms.repayment {
            LoanRepaymentStructure::Balloon { residual_fraction } => {
                terms.notional * residual_fraction
            }
            _ => 0.0,
        };
        if !residual.is_finite() || !(0.0..=terms.notional).contains(&residual) {
            return Err(QSError::InvalidValueErr(
                "Loan balloon fraction must be in [0, 1]".into(),
            ));
        }
        let mut balances = Vec::with_capacity(coupons.len());
        let mut balance = terms.notional;
        let mut payment = 0.0;
        let mut rate = initial_rate;
        for position in 0..coupons.len() {
            if position == 0 || quotes[position] != quotes[position - 1] {
                if position > 0 {
                    rate = quotes[position].unwrap_or(initial_rate);
                }
                payment = level_installment(
                    balance,
                    residual,
                    fractions[position..].iter().map(|fraction| rate * fraction),
                )?;
            }
            balances.push(balance);
            if position + 1 < coupons.len() {
                let next = balance.mul_add(rate.mul_add(fractions[position], 1.0), -payment);
                if !next.is_finite() || next <= 0.0 || next > terms.notional.mul_add(1e-10, balance)
                {
                    return Err(QSError::InvalidValueErr(
                        "Loan amortization must retain positive, nonincreasing principal".into(),
                    ));
                }
                balance = next.min(balance);
            }
        }
        Ok(balances)
    }

    /// Assembles the immutable contract after schedule and model validation.
    fn finish_loan(
        &self,
        terms: LoanBuildTerms,
        cashflows: Vec<CashflowType<T>>,
        observations: Vec<Option<ForwardRateRequest>>,
        rate: f64,
    ) -> Result<Loan<T>> {
        let configuration = self.prepayment.clone().unwrap_or_default();
        configuration.validate_parameters()?;
        let prepayment = self
            .prepayment_function
            .clone()
            .unwrap_or_else(|| Arc::new(configuration));
        let indices: HashSet<_> = observations
            .iter()
            .flatten()
            .map(ForwardRateRequest::market_index)
            .collect();
        let forward = if indices.len() == 1 {
            indices.into_iter().next()
        } else {
            None
        };
        let last_payment = terms.calendar.adjust(terms.end, Some(terms.convention));
        let leg = Leg::new(
            0,
            cashflows,
            terms.currency,
            None,
            forward,
            None,
            None,
            Side::LongReceive,
            true,
            AssetClass::FixedIncome,
            terms.start,
            last_payment,
        );
        Loan::new(
            terms.identifier,
            terms.notional,
            leg,
            observations,
            prepayment,
            Some(terms.repayment),
            self.credit_index.clone(),
            self.recovery.unwrap_or(0.4),
        )
        .map(|loan| loan.with_initial_amortization_rate(rate))
    }
}

/// Returns the accrual basis carried by a coupon template.
fn coupon_basis<T: Scalar>(coupon: &CashflowType<T>) -> Result<DayCounter> {
    match coupon {
        CashflowType::FixedRateCoupon(coupon) => Ok(coupon.rate().day_counter()),
        CashflowType::FloatingRateCoupon(coupon) => Ok(coupon.day_counter()),
        CashflowType::OptionEmbeddedCoupon(coupon) => coupon.day_counter(),
        _ => Err(QSError::InvalidValueErr("Expected a loan coupon".into())),
    }
}

/// Binds coupon templates and reset dates to the validated principal schedule.
fn contractual_cashflows<T: Scalar>(
    terms: &LoanBuildTerms,
    dates: &[Date],
    coupons: &[&CashflowType<T>],
    observations: &[Option<ForwardRateRequest>],
    balances: &[f64],
) -> Result<Vec<CashflowType<T>>> {
    let mut cashflows = Vec::with_capacity(coupons.len() * 2 + 1);
    cashflows.push(CashflowType::Disbursement(SimpleCashflow::new(
        terms.notional,
        terms.start,
    )));
    for (position, period) in dates.windows(2).enumerate() {
        let payment = terms.calendar.adjust(period[1], Some(terms.convention));
        let mut coupon = coupons[position].for_period(
            balances[position],
            period[0],
            period[1],
            payment,
            None,
        )?;
        if let Some(observation) = &observations[position] {
            coupon = match coupon {
                CashflowType::FloatingRateCoupon(coupon) => CashflowType::FloatingRateCoupon(
                    coupon.with_fixing_date(observation.fixing_date()),
                ),
                CashflowType::OptionEmbeddedCoupon(coupon) => CashflowType::OptionEmbeddedCoupon(
                    coupon.with_fixing_date(observation.fixing_date()),
                ),
                other => other,
            };
        }
        cashflows.push(coupon);
        let principal = balances[position] - balances.get(position + 1).copied().unwrap_or(0.0);
        if principal > 0.0 {
            cashflows.push(CashflowType::Redemption(SimpleCashflow::new(
                principal, payment,
            )));
        }
    }
    Ok(cashflows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ad::{recorded::Recorded, recording::Recording},
        core::{instrument::Instrument, makeinstrument::test_support::cashflows, trade::Trade},
        instruments::{
            cashflows::{cashflow::Cashflow, fixedratecoupon::FixedRateCoupon},
            fixedincome::loan::LoanTrade,
        },
        models::prepaymentmodelstate::PrepaymentModelState,
        rates::{compounding::Compounding, interestrate::InterestRate},
        time::daycounter::DayCounter,
    };

    fn fixed_coupon(rate: f64, basis: DayCounter, compounding: Compounding) -> CashflowType<f64> {
        let date = Date::new(1970, 1, 1);
        CashflowType::FixedRateCoupon(FixedRateCoupon::new(
            1.0,
            Box::new(InterestRate::new(
                rate,
                compounding,
                Frequency::Annual,
                basis,
            )),
            date,
            date,
            date,
        ))
    }

    fn default_loan_builder() -> MakeLoan<f64> {
        MakeLoan::default()
            .with_identifier("LOAN".into())
            .with_start_date(Date::new(2026, 1, 1))
            .with_maturity_date(Date::new(2028, 1, 1))
            .with_notional(100_000.0)
            .with_currency(Currency::EUR)
            .with_coupons(vec![CashflowType::fixed(0.06, DayCounter::Actual365)])
    }

    #[test]
    fn coupon_lists_repeat_the_last_entry_and_reject_invalid_shapes() -> Result<()> {
        let loan = default_loan_builder()
            .with_coupons(vec![
                CashflowType::fixed(0.03, DayCounter::Actual365),
                CashflowType::fixed(0.05, DayCounter::Actual365),
            ])
            .build()?;
        let rates = loan
            .contractual_leg()
            .cashflows()
            .iter()
            .filter_map(|cashflow| {
                if let CashflowType::FixedRateCoupon(coupon) = cashflow {
                    Some(coupon.rate().rate())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(rates.len(), 24);
        assert_eq!(rates[0], 0.03);
        assert!(rates[1..].iter().all(|rate| (*rate - 0.05).abs() < 1e-14));
        assert!(default_loan_builder().with_coupons(vec![]).build().is_err());
        assert!(default_loan_builder()
            .with_coupons(vec![CashflowType::fixed(0.03, DayCounter::Actual365); 25])
            .build()
            .is_err());
        assert!(default_loan_builder()
            .with_coupons(vec![CashflowType::Redemption(SimpleCashflow::new(
                1.0,
                Date::new(2026, 1, 1)
            ))])
            .build()
            .is_err());
        Ok(())
    }

    #[test]
    fn coupon_index_transitions_start_independent_reset_grids() -> Result<()> {
        let mut coupons = vec![CashflowType::fixed(0.03, DayCounter::Actual365); 6];
        coupons.push(CashflowType::floating(
            MarketIndex::EURIBOR12m,
            0.01,
            None,
            None,
        )?);
        coupons.push(CashflowType::floating(
            MarketIndex::EURIBOR12m,
            0.02,
            None,
            None,
        )?);
        coupons.extend(vec![
            CashflowType::floating(
                MarketIndex::EURIBOR12m,
                0.01,
                None,
                None
            )?;
            4
        ]);
        coupons.push(CashflowType::floating(
            MarketIndex::EURIBOR3m,
            0.005,
            None,
            None,
        )?);
        let loan = default_loan_builder().with_coupons(coupons).build()?;
        let observations = loan.coupon_rate_observations();
        assert!(observations[..6].iter().all(Option::is_none));
        let annual = observations[6]
            .as_ref()
            .ok_or_else(|| QSError::ValueNotSetErr("Annual observation".into()))?;
        assert_eq!(annual.market_index(), MarketIndex::EURIBOR12m);
        assert_eq!(annual.start_date(), Some(Date::new(2026, 7, 1)));
        assert_eq!(annual.end_date(), Some(Date::new(2027, 7, 1)));
        assert_eq!(
            observations[7]
                .as_ref()
                .map(ForwardRateRequest::fixing_date),
            Some(annual.fixing_date())
        );
        let quarterly = observations[12]
            .as_ref()
            .ok_or_else(|| QSError::ValueNotSetErr("Quarterly observation".into()))?;
        assert_eq!(quarterly.market_index(), MarketIndex::EURIBOR3m);
        assert_eq!(quarterly.start_date(), Some(Date::new(2027, 1, 1)));
        assert_eq!(quarterly.end_date(), Some(Date::new(2027, 4, 1)));
        assert_eq!(loan.contractual_leg().forward_index(), None);
        Ok(())
    }
    #[test]
    fn french_floating_payments_use_coupon_basis_including_index_default() -> Result<()> {
        use crate::instruments::cashflows::floatingratecoupon::FloatingRateCoupon;
        for basis in [
            None,
            Some(DayCounter::Actual365),
            Some(DayCounter::Thirty360),
        ] {
            let start = Date::new(2026, 1, 1);
            let mut coupon =
                FloatingRateCoupon::new(1.0, 0.01, MarketIndex::EURIBOR12m, start, start, start)?;
            if let Some(basis) = basis {
                coupon.set_day_counter(basis);
            }
            let expected_basis = basis.unwrap_or(DayCounter::Actual360);
            let loan = default_loan_builder()
                .with_coupons(vec![CashflowType::FloatingRateCoupon(coupon)])
                .with_initial_amortization_rate(0.05)
                .build()?;
            let mut payments = std::collections::BTreeMap::new();
            for cashflow in loan.contractual_leg().cashflows() {
                let (date, amount) = match cashflow {
                    CashflowType::FloatingRateCoupon(coupon) => {
                        assert_eq!(coupon.day_counter(), expected_basis);
                        coupon.set_fixing(0.04);
                        (coupon.payment_date(), coupon.amount()?)
                    }
                    CashflowType::Redemption(principal) => {
                        (principal.payment_date(), principal.amount()?)
                    }
                    _ => continue,
                };
                *payments.entry(date).or_insert(0.0) += amount;
            }
            let first = payments[&Date::new(2026, 2, 1)];
            assert_eq!(payments.len(), 24);
            assert!(payments
                .values()
                .all(|amount| (amount - first).abs() < 1e-7));
        }
        Ok(())
    }

    #[test]
    fn french_fixed_payments_preserve_coupon_compounding_and_basis() -> Result<()> {
        for compounding in [
            Compounding::Simple,
            Compounding::Compounded,
            Compounding::Continuous,
        ] {
            let loan = default_loan_builder()
                .with_coupons(vec![fixed_coupon(0.06, DayCounter::Actual360, compounding)])
                .build()?;
            let mut payments = std::collections::BTreeMap::new();
            for cashflow in loan.contractual_leg().cashflows() {
                let (date, amount) = match cashflow {
                    CashflowType::FixedRateCoupon(coupon) => {
                        assert_eq!(coupon.rate().compounding(), compounding);
                        assert_eq!(coupon.rate().day_counter(), DayCounter::Actual360);
                        (coupon.payment_date(), coupon.amount()?)
                    }
                    CashflowType::Redemption(principal) => {
                        (principal.payment_date(), principal.amount()?)
                    }
                    _ => continue,
                };
                *payments.entry(date).or_insert(0.0) += amount;
            }
            let first = payments[&Date::new(2026, 2, 1)];
            assert!(payments
                .values()
                .all(|amount| (amount - first).abs() < 1e-7));
        }
        Ok(())
    }

    #[test]
    fn french_contract_uses_existing_cashflows_and_matches_annuity() -> Result<()> {
        let loan = default_loan_builder()
            .with_maturity_date(Date::new(2056, 1, 1))
            .with_coupons(vec![fixed_coupon(
                0.06,
                DayCounter::Thirty360,
                Compounding::Simple,
            )])
            .build()?;
        let amounts = loan
            .contractual_leg()
            .cashflows()
            .iter()
            .filter_map(|cashflow| match cashflow {
                CashflowType::FixedRateCoupon(coupon) => Some(coupon.amount()),
                CashflowType::Redemption(principal) => Some(principal.amount()),
                _ => None,
            })
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(amounts.len(), 720);
        for payment in amounts.chunks(2) {
            assert!((payment[0] + payment[1] - 599.550_525_152_756_9).abs() < 1e-6);
        }
        let principal: f64 = loan
            .contractual_leg()
            .cashflows()
            .iter()
            .filter_map(|cashflow| {
                if let CashflowType::Redemption(principal) = cashflow {
                    principal.amount().ok()
                } else {
                    None
                }
            })
            .sum();
        assert!((principal - loan.notional()).abs() < 1e-7);
        Ok(())
    }
    #[test]
    fn index_frequency_defines_reset_requests_and_tenor() -> Result<()> {
        for (index, frequency) in [
            (MarketIndex::EURIBOR1m, Frequency::Monthly),
            (MarketIndex::EURIBOR3m, Frequency::Quarterly),
            (MarketIndex::EURIBOR6m, Frequency::Semiannual),
            (MarketIndex::EURIBOR12m, Frequency::Annual),
            (MarketIndex::TermSOFR1m, Frequency::Monthly),
            (MarketIndex::TermSOFR3m, Frequency::Quarterly),
            (MarketIndex::TermSOFR6m, Frequency::Semiannual),
            (MarketIndex::TermSOFR12m, Frequency::Annual),
            (MarketIndex::TIBOR3m, Frequency::Quarterly),
            (MarketIndex::TIBOR6m, Frequency::Semiannual),
        ] {
            assert_eq!(index.rate_index_details()?.frequency(), frequency);
            let loan = default_loan_builder()
                .with_coupons(vec![CashflowType::floating(index, 0.01, None, None)?])
                .with_initial_amortization_rate(0.05)
                .build()?;
            let requests: Vec<_> = loan.coupon_rate_observations().iter().flatten().collect();
            assert_eq!(requests.len(), 24);
            let period = Period::from_frequency(frequency)
                .ok_or_else(|| QSError::ValueNotSetErr("Index period".into()))?;
            let first = requests[0];
            assert_eq!(
                first.end_date(),
                Some(Date::new(2026, 1, 1).advance(period.length(), period.units())?)
            );
            let distinct = requests
                .iter()
                .map(|request| request.fixing_date())
                .collect::<std::collections::HashSet<_>>();
            assert_eq!(distinct.len(), frequency as usize * 2);
        }
        Ok(())
    }
    #[test]
    fn prepayment_does_not_modify_contractual_cashflows() -> Result<()> {
        let plain = default_loan_builder().build()?;
        let prepaying = default_loan_builder()
            .with_prepayment_configuration(PrepaymentModelConfiguration::CPR(1.0))
            .build()?;
        let principals = |loan: &Loan<f64>| {
            loan.contractual_leg()
                .cashflows()
                .iter()
                .filter_map(|cashflow| {
                    if let CashflowType::Redemption(principal) = cashflow {
                        Some(principal.amount())
                    } else {
                        None
                    }
                })
                .collect::<Result<Vec<_>>>()
        };
        assert_eq!(principals(&plain)?, principals(&prepaying)?);
        let coupons = |loan: &Loan<f64>| {
            loan.contractual_leg()
                .cashflows()
                .iter()
                .filter_map(|cashflow| {
                    if let CashflowType::FixedRateCoupon(coupon) = cashflow {
                        Some(coupon.notional())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(coupons(&plain), coupons(&prepaying));
        let ad: Loan<Recorded> =
            prepaying.into_scalar(Arc::new(PrepaymentModelConfiguration::CPR(1.0)));
        assert_eq!(ad.notional(), 100_000.0);
        Ok(())
    }

    #[test]
    fn custom_prepayment_uses_plain_builder_scalars() -> Result<()> {
        let builder = default_loan_builder()
            .with_prepayment_configuration(PrepaymentModelConfiguration::CPR(1.0))
            .with_custom_prepayment_model(|state: &PrepaymentModelState<f64>| {
                Ok(
                    (state.contractual_coupon_rate() - state.refinancing_benchmark_rate()).max(0.0)
                        * state.interval_year_fraction(),
                )
            });
        let loan = builder.build()?;
        let state = PrepaymentModelState::new(
            Date::new(2026, 1, 1),
            Date::new(2026, 4, 1),
            0.25,
            100_000.0,
            0.06,
            0.04,
        );
        let probability = loan
            .prepayment_model()
            .conditional_prepayment_probability(&state)?;
        assert!((probability - 0.005).abs() < 1e-12);
        Ok(())
    }

    /// Checks custom prepayment preserves compiled derivatives.
    #[test]
    fn custom_prepayment_preserves_compiled_derivatives() -> Result<()> {
        Recording::start();
        let coupon = Recorded::new(0.06);
        let loan = MakeLoan::<Recorded>::default()
            .with_identifier("FORWARD-LOAN".into())
            .with_start_date(Date::new(2026, 1, 1))
            .with_maturity_date(Date::new(2028, 1, 1))
            .with_notional(100_000.0)
            .with_currency(Currency::EUR)
            .with_coupons(vec![CashflowType::fixed(0.06, DayCounter::Actual365)])
            .with_custom_prepayment_model(|state: &PrepaymentModelState<Recorded>| {
                Ok(
                    (state.contractual_coupon_rate() - state.refinancing_benchmark_rate())
                        .max_val(Recorded::zero())
                        * Recorded::scalar(state.interval_year_fraction()),
                )
            })
            .build()?;
        let probability = loan.prepayment_model().conditional_prepayment_probability(
            &PrepaymentModelState::new(
                Date::new(2026, 1, 1),
                Date::new(2026, 4, 1),
                0.25,
                Recorded::scalar(100_000.0),
                coupon,
                Recorded::scalar(0.04),
            ),
        )?;
        assert!((probability.value() - 0.005).abs() < 1e-12);
        probability.differentiate()?;
        assert!((coupon.derivative()?.value() - 0.25).abs() < 1e-12);
        Recording::stop();
        Ok(())
    }

    #[test]
    fn explicit_scalar_conversion_preserves_contract_trade_and_model_risk() -> Result<()> {
        let configuration = PrepaymentModelConfiguration::Refinancing {
            base_cpr: 0.02,
            incentive_multiplier: 4.0,
            maximum_cpr: 0.4,
        };
        let loan = default_loan_builder()
            .with_repayment_structure(LoanRepaymentStructure::Bullet)
            .with_credit_curve_index(MarketIndex::Credit("BORROWER".into()))
            .with_recovery_fraction(0.3)
            .with_prepayment_configuration(configuration.clone())
            .build()?;
        let contractual_cashflows = cashflows(loan.contractual_leg())?;
        let trade_date = Date::new(2026, 1, 15);
        let trade = LoanTrade::new(loan, trade_date, Side::ShortPay);
        let converted = trade.into_scalar::<Recorded>(Arc::new(configuration.clone()));
        assert!(converted
            .instrument()
            .prepayment_model()
            .requires_refinancing_benchmark());
        Recording::start();
        let coupon = Recorded::new(0.06);
        let probability = converted
            .instrument()
            .prepayment_model()
            .conditional_prepayment_probability(&PrepaymentModelState::new(
                Date::new(2026, 1, 1),
                Date::new(2026, 7, 1),
                0.5,
                Recorded::scalar(100_000.0),
                coupon,
                Recorded::scalar(0.04),
            ))?;
        assert!((probability.value() - (1.0 - 0.9_f64.sqrt())).abs() < 1e-12);
        probability.differentiate()?;
        assert!((coupon.derivative()?.value() - 2.0 / 0.9_f64.sqrt()).abs() < 1e-12);
        Recording::stop();

        let roundtrip = converted.into_scalar::<f64>(Arc::new(configuration));
        assert_eq!(roundtrip.trade_date(), trade_date);
        assert_eq!(roundtrip.side(), Side::ShortPay);
        let loan = roundtrip.instrument();
        assert_eq!(loan.identifier(), "LOAN");
        assert_eq!(loan.notional(), 100_000.0);
        assert_eq!(loan.currency(), Currency::EUR);
        assert_eq!(loan.start_date(), Date::new(2026, 1, 1));
        assert_eq!(loan.maturity_date(), Date::new(2028, 1, 1));
        assert_eq!(
            loan.credit_curve_index(),
            Some(&MarketIndex::Credit("BORROWER".into()))
        );
        assert!((loan.recovery_fraction() - 0.3).abs() < 1e-12);
        assert!(matches!(
            loan.repayment_structure(),
            Some(LoanRepaymentStructure::Bullet)
        ));
        assert!(loan.prepayment_model().requires_refinancing_benchmark());
        assert_eq!(contractual_cashflows, cashflows(loan.contractual_leg())?);
        Ok(())
    }
    #[test]
    fn stubs_bullet_balloon_and_zero_rates_repay_principal() -> Result<()> {
        for structure in [
            LoanRepaymentStructure::French,
            LoanRepaymentStructure::Bullet,
            LoanRepaymentStructure::Balloon {
                residual_fraction: 0.5,
            },
        ] {
            let loan = default_loan_builder()
                .with_coupons(vec![CashflowType::fixed(0.0, DayCounter::Actual365)])
                .with_repayment_structure(structure)
                .with_maturity_date(Date::new(2027, 1, 15))
                .build()?;
            let principal: f64 = loan
                .contractual_leg()
                .cashflows()
                .iter()
                .filter_map(|cashflow| {
                    if let CashflowType::Redemption(principal) = cashflow {
                        principal.amount().ok()
                    } else {
                        None
                    }
                })
                .sum();
            assert!((principal - loan.notional()).abs() < 1e-7);
        }
        Ok(())
    }
    #[test]
    fn invalid_terms_and_missing_floating_amortization_are_rejected() -> Result<()> {
        assert!(MakeLoan::<f64>::default().build().is_err());
        assert!(default_loan_builder().with_notional(-1.0).build().is_err());
        assert!(default_loan_builder()
            .with_coupons(vec![CashflowType::floating(
                MarketIndex::EURIBOR12m,
                0.01,
                None,
                None
            )?])
            .build()
            .is_err());
        assert!(default_loan_builder()
            .with_coupon_reset_frequency(Frequency::Once)
            .build()
            .is_err());
        assert!(default_loan_builder()
            .with_credit_curve_index(MarketIndex::ESTR)
            .build()
            .is_err());
        assert!(default_loan_builder()
            .with_prepayment_configuration(PrepaymentModelConfiguration::CPR(1.1))
            .build()
            .is_err());
        assert!(default_loan_builder()
            .with_repayment_structure(LoanRepaymentStructure::Balloon {
                residual_fraction: 1.1
            })
            .build()
            .is_err());
        Ok(())
    }
    #[test]
    fn generic_constructor_accepts_custom_contract_without_builder_metadata() -> Result<()> {
        let loan = default_loan_builder().build()?;
        let custom = Loan::new(
            "CUSTOM".into(),
            loan.notional(),
            loan.contractual_leg().clone(),
            loan.coupon_rate_observations().to_vec(),
            Arc::new(PrepaymentModelConfiguration::None),
            None,
            None,
            0.25,
        )?;
        assert!(custom.repayment_structure().is_none());
        assert_eq!(
            custom.contractual_leg().cashflows().len(),
            loan.contractual_leg().cashflows().len()
        );
        Ok(())
    }
}

#[cfg(test)]
mod resolution_tests {
    use crate::{
        core::makeinstrument::test_support::{cashflows, empty_market, loan, market, p, reference},
        prelude::*,
        time::calendars::target::TARGET,
    };

    #[test]
    fn known_initial_fixing_takes_precedence_over_forecast_and_respects_fixing_lag() -> Result<()> {
        let mut fixings = FixingStore::default();
        fixings.add_fixing(&MarketIndex::EURIBOR12m, Date::new(2026, 2, 20), 0.025);
        let market = market(reference(), 0.10, fixings);
        let maker = loan()?
            .with_calendar(Calendar::TARGET(TARGET::new()))
            .with_fixing_lag_business_days(2);
        let resolved = maker.build_using(&market)?;
        let explicit = maker
            .with_start_date(reference())
            .with_maturity_date(reference() + p("2Y")?)
            .with_initial_amortization_rate(0.035)
            .build()?;
        assert_eq!(
            cashflows(resolved.contractual_leg())?,
            cashflows(explicit.contractual_leg())?
        );
        Ok(())
    }

    #[test]
    fn missing_historical_initial_fixing_is_an_error_but_override_needs_no_market() -> Result<()> {
        let market = empty_market(reference());
        let ctx = &market;
        let maker = loan()?.with_start_date(Date::new(2025, 2, 24));
        assert!(maker.build_using(ctx).is_err());
        assert!(maker
            .with_initial_amortization_rate(0.05)
            .build_using(ctx)
            .is_ok());
        Ok(())
    }

    #[test]
    fn todays_observation_projects_even_when_a_fixing_is_stored() -> Result<()> {
        let mut fixings = FixingStore::default();
        fixings.add_fixing(&MarketIndex::EURIBOR12m, reference(), 0.10);
        let market = market(reference(), 0.02, fixings);
        let maker = loan()?.with_coupons(vec![CashflowType::floating(
            MarketIndex::EURIBOR12m,
            0.01,
            Some(0.02),
            Some(0.06),
        )?]);
        let automatic = maker.build_using(&market)?;
        let explicit = maker
            .with_start_date(reference())
            .with_maturity_date(reference() + p("2Y")?)
            .with_initial_amortization_rate(0.03)
            .build()?;
        assert_eq!(
            cashflows(automatic.contractual_leg())?,
            cashflows(explicit.contractual_leg())?
        );
        Ok(())
    }

    #[test]
    fn resolved_loans_remain_fixed_when_the_definition_is_resolved_again() -> Result<()> {
        let low = market(reference(), 0.02, FixingStore::default());
        let high = market(reference(), 0.08, FixingStore::default());
        let maker = loan()?;
        let a = maker.build_using(&low)?;
        let before = cashflows(a.contractual_leg())?;
        let b = maker.build_using(&high)?;
        assert_ne!(before, cashflows(b.contractual_leg())?);
        assert_eq!(before, cashflows(a.contractual_leg())?);
        let anchored = maker.with_start_date(Date::new(2025, 2, 24));
        assert!(anchored.build_using(&high).is_err()); // Requires the original historical fixing.
        Ok(())
    }

    #[test]
    fn fixed_and_bullet_loans_resolve_without_forecast_dependencies() -> Result<()> {
        let market = empty_market(reference());
        let ctx = &market;
        let fixed = loan()?
            .with_coupons(vec![CashflowType::fixed(0.04, DayCounter::Actual365)])
            .build_using(ctx)?;
        let bullet = loan()?
            .with_repayment_structure(LoanRepaymentStructure::Bullet)
            .build_using(ctx)?;
        assert_eq!(fixed.notional(), bullet.notional());
        let prepaid = loan()?
            .with_coupons(vec![CashflowType::fixed(0.04, DayCounter::Actual365)])
            .with_prepayment_tenors(vec![(p("0D")?, 0.1), (p("1Y")?, 0.2)])
            .build_using(ctx)?;
        assert_eq!(prepaid.notional(), fixed.notional());
        Ok(())
    }

    #[test]
    fn historical_initial_observation_resolves_without_any_projection_curve() -> Result<()> {
        let mut fixings = FixingStore::default();
        fixings.add_fixing(&MarketIndex::EURIBOR12m, reference(), 0.035);
        let later_market = empty_market(Date::new(2027, 3, 25)).with_fixing_store(fixings);
        let maker = loan()?.with_start_date(reference());
        let resolved = maker.build_using(&later_market)?;
        let explicit = maker
            .with_maturity_date(reference() + p("2Y")?)
            .with_initial_amortization_rate(0.045)
            .build()?;
        assert_eq!(
            cashflows(resolved.contractual_leg())?,
            cashflows(explicit.contractual_leg())?
        );
        Ok(())
    }

    #[test]
    fn balloon_schedule_uses_the_resolved_initial_rate_and_preserves_its_residual() -> Result<()> {
        let market = market(reference(), 0.04, FixingStore::default());
        let maker = loan()?.with_repayment_structure(LoanRepaymentStructure::Balloon {
            residual_fraction: 0.25,
        });
        let resolved = maker.build_using(&market)?;
        let explicit = maker
            .with_start_date(reference())
            .with_maturity_date(reference() + p("2Y")?)
            .with_initial_amortization_rate(0.05)
            .build()?;
        let principal = |loan: &Loan<Recorded>| -> Result<Vec<f64>> {
            loan.contractual_leg()
                .cashflows()
                .iter()
                .filter_map(|flow| match flow {
                    CashflowType::Redemption(c) => Some(c.amount()),
                    _ => None,
                })
                .collect()
        };
        let amounts = principal(&resolved)?;
        assert!((amounts.iter().sum::<f64>() - 100_000.0).abs() < 1e-8);
        for (a, b) in amounts.iter().zip(principal(&explicit)?) {
            assert!((a - b).abs() < 1e-8);
        }
        Ok(())
    }
}
