//! Contractual loan schedules built with existing coupon and redemption types.

use std::{collections::HashSet, sync::Arc};

use crate::{
    ad::scalar::Scalar,
    core::{
        instrument::AssetClass,
        makeinstrument::{resolve_date, MakeInstrument},
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            forwardraterequest::ForwardRateRequest,
            marketdata::{MarketDataProvider, MarketDataRequest},
        },
        trade::Side,
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    instruments::{
        cashflows::{
            cashflow::SimpleCashflow, cashflowtype::CashflowType, coupons::LinearCoupon, leg::Leg,
        },
        fixedincome::{
            loan::Loan,
            loanrepaymentstructure::{level_installment, LoanRepaymentStructure},
        },
    },
    models::{
        prepaymentmodel::PrepaymentModel,
        prepaymentmodelconfiguration::PrepaymentModelConfiguration,
    },
    rates::compounding::Compounding,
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
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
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
    prepayment_tenors: Option<Vec<(Period, f64)>>,
    credit_index: Option<MarketIndex>,
    recovery: Option<f64>,
    fixing_lag: Option<i32>,
    index_tenor: Option<Period>,
    calendar: Option<Calendar>,
    business_day_convention: Option<BusinessDayConvention>,
    #[serde(
        skip_deserializing,
        skip_serializing_if = "Option::is_none",
        serialize_with = "reject_custom_prepayment"
    )]
    prepayment_function: Option<Arc<dyn PrepaymentModel<T>>>,
}

// Only invoked when a callback has replaced the portable prepayment assumption.
fn reject_custom_prepayment<T, S: serde::Serializer>(
    _: &T,
    _: S,
) -> std::result::Result<S::Ok, S::Error> {
    Err(serde::ser::Error::custom(
        "A custom prepayment function cannot be serialized",
    ))
}

impl<T: Scalar> MakeLoan<T> {
    /// Contract currency, when supplied.
    #[must_use]
    pub const fn currency(&self) -> Option<Currency> {
        self.currency
    }

    /// Relative interval from the valuation date to the contractual start, if specified.
    #[must_use]
    pub const fn start_tenor(&self) -> Option<Period> {
        self.start_tenor
    }

    /// Relative interval from the contractual start to maturity, if specified.
    #[must_use]
    pub const fn maturity_tenor(&self) -> Option<Period> {
        self.maturity_tenor
    }

    /// Absolute start date, available after resolving a relative start tenor.
    #[must_use]
    pub const fn start_date(&self) -> Option<Date> {
        self.start_date
    }

    /// Absolute maturity, available after resolving a relative maturity tenor.
    #[must_use]
    pub const fn maturity_date(&self) -> Option<Date> {
        self.maturity_date
    }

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

    /// Anchor an offer on its issue date and optionally replace the agreed tenor
    /// with a specific maturity, for example to match a principal receipt.
    /// The original template and its conventions stay unchanged.
    #[must_use]
    pub const fn with_issue_dates(self, issue_date: Date, maturity: Option<Date>) -> Self {
        let terms = self.with_start_date(issue_date);
        if let Some(date) = maturity {
            terms.with_maturity_date(date)
        } else {
            terms
        }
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

    /// Positional coupon terms before expansion. The last entry repeats through maturity.
    #[must_use]
    pub fn coupon_templates(&self) -> &[CashflowType<T>] {
        &self.coupons
    }

    /// Replaces the annual rate of a single repeating fixed coupon.
    /// An explicit initial amortization rate still governs the instalments.
    ///
    /// # Errors
    /// Rejects a nonfinite rate or a schedule without one simple fixed coupon.
    pub fn with_fixed_rate(mut self, rate: f64) -> Result<Self> {
        if !rate.is_finite() {
            return Err(QSError::InvalidValueErr("Nonfinite loan rate".into()));
        }
        let basis = self.fixed_coupon_basis()?;
        self.coupons[0] = CashflowType::fixed(rate, basis);
        Ok(self)
    }

    fn fixed_coupon_basis(&self) -> Result<DayCounter> {
        match self.coupons.as_slice() {
            [CashflowType::FixedRateCoupon(coupon)]
                if coupon.rate().compounding() == Compounding::Simple =>
            {
                Ok(coupon.rate().day_counter())
            }
            _ => Err(QSError::InvalidValueErr(
                "Expected one repeating simple fixed loan coupon".into(),
            )),
        }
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

    /// Whether this loan needs a refinancing observation for prepayments.
    /// The same custom model takes priority here and at construction.
    #[must_use]
    pub fn requires_refinancing_benchmark(&self) -> bool {
        if let Some(model) = &self.prepayment_function {
            return model.requires_refinancing_benchmark();
        }
        self.prepayment
            .as_ref()
            .is_some_and(PrepaymentModel::requires_refinancing_benchmark)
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
        self.prepayment_tenors = None;
        self
    }

    /// Apply a dated annual CPR curve measured from each new loan's start.
    ///
    /// For example, `0D` at 4% and `1Y` at 8% give a lower runoff assumption
    /// in the first year. Date resolution uses the loan calendar. The resulting
    /// curve must be nonempty, with strictly increasing dates and finite annual
    /// rates in `[0, 1]`. A custom prepayment function takes precedence.
    #[must_use]
    pub fn with_prepayment_tenors(mut self, points: Vec<(Period, f64)>) -> Self {
        self.prepayment_tenors = Some(points);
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
    /// Overrides the portable configuration. Makers carrying a custom function
    /// cannot be serialized because the callback cannot be reconstructed.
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
    if let Some(published) = observation.request_published_rate(market)? {
        return Ok(published);
    }
    let request = MarketDataRequest::default().with_constructed_elements_request(vec![
        ConstructedElementRequest::DiscountCurve {
            market_index: observation.market_index(),
        },
    ]);
    let data = market.handle_request(&request)?;
    Ok(observation
        .resolve_index_rate(&data, market.evaluation_date(), false)?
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
    repayment.validate_parameters()?;
    let Some(residual_fraction) = repayment.installment_residual_fraction() else {
        return Ok(vec![principal; period_rates.len()]);
    };
    let payment = level_installment(
        principal,
        principal * residual_fraction,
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

impl<T: Scalar + 'static> MakeInstrument for MakeLoan<T> {
    type Instrument = Loan<T>;

    fn is_resolved(&self) -> bool {
        self.start_tenor.is_none()
            && self.maturity_tenor.is_none()
            && self.first_coupon_tenor.is_none()
            && self.next_to_last_coupon_tenor.is_none()
            && (self.prepayment_tenors.is_none() || self.prepayment_function.is_some())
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
        let terms = self.resolve_contract_terms()?;
        let dates = self.payment_dates(&terms)?;
        let coupons = self.period_coupons(dates.len() - 1)?;
        let observations = self.coupon_observations(&terms, &dates, &coupons)?;
        let rate = self.initial_rate(coupons[0], &terms.repayment)?;
        let balances = Self::opening_balances(&terms, &dates, &coupons, rate, f64::mul_add)?;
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

        if let Some(tenor_rates) = resolved
            .prepayment_tenors
            .take()
            .filter(|_| self.prepayment_function.is_none())
        {
            let loan_start = require_loan_term(resolved.start_date, "Loan start date")?;
            let effective_rates = tenor_rates
                .into_iter()
                .map(|(tenor, annual_cpr)| {
                    let effective_date = date_calendar.advance(
                        loan_start,
                        tenor,
                        Some(date_convention),
                        date_end_of_month,
                    )?;
                    Ok((effective_date, annual_cpr))
                })
                .collect::<Result<Vec<_>>>()?;
            resolved.prepayment = Some(PrepaymentModelConfiguration::dated_cpr(effective_rates)?);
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

impl LoanBuildTerms {
    /// Convert consecutive opening balances to principal due on adjusted payment
    /// dates. A final redemption clears the remaining balance, including any balloon.
    fn redemptions<'a, N: Scalar>(
        &'a self,
        dates: &'a [Date],
        balances: &'a [N],
    ) -> impl Iterator<Item = (Date, N)> + 'a {
        balances.iter().enumerate().map(|(position, &balance)| {
            let payment = self
                .calendar
                .adjust(dates[position + 1], Some(self.convention));
            let remaining = balances.get(position + 1).copied().unwrap_or_else(N::zero);
            (payment, balance.sub_val(remaining))
        })
    }
}

impl<T: Scalar + 'static> MakeLoan<T> {
    /// Cash settlement dates and contractual year fractions for a level fixed rate.
    /// Only the settlement dates move when a business-day adjustment applies.
    /// Transfer pricing uses these dates before the loan is issued. Check the
    /// selected borrower model at this stage even if no volume is later booked.
    ///
    /// # Errors
    /// Rejects invalid prepayment or repayment terms, inconsistent dates,
    /// unsupported coupons and payments before accrual ends.
    pub fn fixed_payment_periods(&self) -> Result<Vec<(Date, f64)>> {
        self.fixed_coupon_basis()?;
        self.payment_periods()
    }

    /// Settlement dates and accrual fractions for a loan with resolved dates.
    ///
    /// Each instalment uses its own coupon's day count, including on either
    /// side of a fixed-to-floating switch. No index value is needed to plan
    /// payments before the customer rate or principal is known.
    ///
    /// # Errors
    /// Rejects inconsistent terms, invalid prepayment parameters and payments
    /// before the corresponding accrual end.
    pub fn payment_periods(&self) -> Result<Vec<(Date, f64)>> {
        if let Some(custom_model) = &self.prepayment_function {
            custom_model.validate_parameters()?;
        } else if let Some(assumption) = &self.prepayment {
            assumption.validate_parameters()?;
        }
        let terms = self.schedule_terms()?;
        let dates = self.payment_dates(&terms)?;
        let coupons = self.period_coupons(dates.len() - 1)?;
        dates
            .windows(2)
            .zip(coupons)
            .map(|(pair, coupon)| {
                let basis = coupon_basis(coupon)?;
                let date = terms.calendar.adjust(pair[1], Some(terms.convention));
                if date < pair[1] {
                    return Err(QSError::InvalidValueErr(
                        "Loan payment precedes its accrual end".into(),
                    ));
                }
                Ok((date, basis.year_fraction(pair[0], pair[1])))
            })
            .collect()
    }

    /// Contractual index request per payment, without building any cashflows.
    /// Fixed periods have no request. Monthly payments can share one annual reset.
    ///
    /// # Errors
    /// Rejects inconsistent dates, unsupported coupons and misaligned resets.
    pub fn coupon_rate_observations(&self) -> Result<Vec<Option<ForwardRateRequest>>> {
        let terms = self.schedule_terms()?;
        let dates = self.payment_dates(&terms)?;
        let coupons = self.period_coupons(dates.len() - 1)?;
        self.coupon_observations(&terms, &dates, &coupons)
    }

    /// A matched borrowing must return its entire principal at the matched date.
    #[must_use]
    pub const fn is_bullet(&self) -> bool {
        matches!(self.repayment, Some(LoanRepaymentStructure::Bullet))
    }

    /// Returns a trial-independent amortization rate when principal is fixed.
    #[must_use]
    pub const fn fixed_amortization_rate(&self) -> Option<f64> {
        match self.repayment {
            Some(LoanRepaymentStructure::Bullet) => Some(0.0),
            _ => self.amortization_rate,
        }
    }

    /// Prices the contractual principal schedule at a trial initial annual rate.
    ///
    /// The result contains one repayment in the loan currency per coupon date,
    /// including zero payments. The trial rate replaces the construction rate
    /// for this calculation. Its derivatives flow through the instalments.
    /// Later fixed coupon steps retain their contractual rates. Use this method
    /// to solve an offer before booking the fixed principal amounts with
    /// [`Self::build`].
    ///
    /// # Errors
    /// Rejects unresolved terms, invalid dates or coupons, nonfinite trial rates
    /// and amortization schedules with increasing or nonpositive balances.
    pub fn principal_payments_at_rate<N: Scalar>(&self, initial_rate: N) -> Result<Vec<(Date, N)>> {
        if !initial_rate.value().is_finite() {
            return Err(QSError::InvalidValueErr(
                "Nonfinite initial loan rate".into(),
            ));
        }
        let terms = self.schedule_terms()?;
        let dates = self.payment_dates(&terms)?;
        let coupons = self.period_coupons(dates.len() - 1)?;
        let balances = Self::opening_balances(
            &terms,
            &dates,
            &coupons,
            initial_rate,
            |balance, factor, adjustment| balance.mul_val(factor).add_val(adjustment),
        )?;
        Ok(terms.redemptions(&dates, &balances).collect())
    }

    /// Validates required contract inputs once, before allocating the schedule.
    fn resolve_contract_terms(&self) -> Result<LoanBuildTerms> {
        if !self.is_resolved() {
            return Err(QSError::UnresolvedProductErr(
                "MakeLoan has unresolved dates or initial floating rate; supply absolute dates and an initial amortization rate or call maker.build_using(&context)".into()));
        }
        self.schedule_terms()
    }

    // Future floating offers have no observed rate yet. Only the signed
    // contract needs it to determine the initial instalment.
    fn schedule_terms(&self) -> Result<LoanBuildTerms> {
        if self.start_tenor.is_some()
            || self.maturity_tenor.is_some()
            || self.first_coupon_tenor.is_some()
            || self.next_to_last_coupon_tenor.is_some()
        {
            return Err(QSError::UnresolvedProductErr(
                "Resolve loan dates before scheduling".into(),
            ));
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
        let repayment = self
            .repayment
            .clone()
            .unwrap_or(LoanRepaymentStructure::French);
        repayment.validate_parameters()?;
        Ok(LoanBuildTerms {
            identifier,
            start,
            end,
            notional,
            currency: require_loan_term(self.currency, "Loan currency")?,
            repayment,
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

    /// Recast at known coupon steps using the initial rate for floating periods.
    /// Booked loans use fused multiplication and addition. A trial schedule
    /// records both operations to preserve the derivative of the offer.
    fn opening_balances<N: Scalar>(
        terms: &LoanBuildTerms,
        dates: &[Date],
        coupons: &[&CashflowType<T>],
        initial_rate: N,
        mul_add: impl Fn(N, N, N) -> N,
    ) -> Result<Vec<N>> {
        let principal = N::scalar(terms.notional);
        let Some(residual_fraction) = terms.repayment.installment_residual_fraction() else {
            return Ok(vec![principal; coupons.len()]);
        };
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
        let residual = N::scalar(terms.notional * residual_fraction);
        let mut balances = Vec::with_capacity(coupons.len());
        let mut balance = principal;
        let mut payment = N::zero();
        let mut rate = initial_rate;
        for position in 0..coupons.len() {
            if position == 0 || quotes[position] != quotes[position - 1] {
                if position > 0 {
                    rate = quotes[position].map_or(initial_rate, N::scalar);
                }
                payment = level_installment(
                    balance,
                    residual,
                    fractions[position..]
                        .iter()
                        .map(|&fraction| rate.mul_val(N::scalar(fraction))),
                )?;
            }
            balances.push(balance);
            if position + 1 < coupons.len() {
                let factor = mul_add(rate, N::scalar(fractions[position]), N::one());
                let next = mul_add(balance, factor, payment.neg_val());
                if !next.value().is_finite()
                    || next <= 0.0
                    || next > terms.notional.mul_add(1e-10, balance.value())
                {
                    return Err(QSError::InvalidValueErr(
                        "Loan amortization must retain positive, nonincreasing principal".into(),
                    ));
                }
                balance = next.min_val(balance);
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
        let prepayment: Arc<dyn PrepaymentModel<T>> = match &self.prepayment_function {
            Some(custom_model) => Arc::clone(custom_model),
            None => Arc::new(
                self.prepayment
                    .as_ref()
                    .map_or(Ok(PrepaymentModelConfiguration::None), |configuration| {
                        configuration.map_parameters(|_, rate| T::scalar(rate))
                    })?,
            ),
        };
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
    if let CashflowType::OptionEmbeddedCoupon(option_coupon) = coupon {
        return option_coupon.day_counter();
    }
    coupon
        .linear_coupon()
        .map(LinearCoupon::day_counter)
        .ok_or_else(|| QSError::InvalidValueErr("Expected a loan coupon".into()))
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
    for (position, (payment, principal)) in terms.redemptions(dates, balances).enumerate() {
        let mut coupon = coupons[position].for_period(
            balances[position],
            dates[position],
            dates[position + 1],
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
        ad::{Recorded, Recording},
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
    fn portable_loan_preserves_contractual_payments_and_early_fixings() -> crate::TestResult {
        let start = Date::new(2026, 1, 15);
        let maker = default_loan_builder()
            .with_start_tenor(Period::new(0, TimeUnit::Days))
            .with_maturity_tenor(Period::new(2, TimeUnit::Years))
            .with_coupons(vec![
                CashflowType::fixed(0.035, DayCounter::Actual365),
                CashflowType::floating(MarketIndex::EURIBOR12m, 0.012, None, None)?,
            ])
            .with_fixing_lag_business_days(20)
            .with_coupon_reset_frequency(Frequency::Annual)
            .with_prepayment_configuration(PrepaymentModelConfiguration::constant_cpr(0.04)?)
            .with_initial_amortization_rate(0.035);
        let copy: MakeLoan = serde_json::from_value(serde_json::to_value(&maker)?)?;
        assert_eq!(copy.start_tenor(), maker.start_tenor());
        assert_eq!(copy.maturity_tenor(), maker.maturity_tenor());
        assert_eq!(copy.maturity_date(), None);
        let resolved = copy.resolve_dates(start)?;
        let loan = resolved.build()?;
        let observations = loan.coupon_rate_observations().to_vec();
        let first = observations[1].as_ref().ok_or("Missing annual reset")?;
        assert!(Some(first.fixing_date()) < first.start_date());
        assert_eq!(observations[1], observations[2]);
        let trade = LoanTrade::new(loan, start, Side::ShortPay);
        let encoded = serde_json::to_value(&trade)?;
        let restored: LoanTrade = serde_json::from_value(encoded.clone())?;
        assert_eq!(
            restored.instrument().coupon_rate_observations(),
            observations
        );
        assert_eq!(
            restored.instrument().initial_amortization_rate(),
            Some(0.035)
        );
        assert_eq!(restored.side(), Side::ShortPay);
        assert_eq!(serde_json::to_value(restored)?, encoded);

        let mut invalid = encoded;
        invalid["instrument"]["observations"][1] = serde_json::Value::Null;
        assert!(serde_json::from_value::<LoanTrade>(invalid).is_err());
        Ok(())
    }

    #[test]
    fn portable_loan_rejects_nonportable_callbacks_and_invalid_cpr() -> crate::TestResult {
        let maker = default_loan_builder()
            .with_custom_prepayment_model(|_: &PrepaymentModelState<f64>| Ok(0.01));
        assert!(serde_json::to_value(&maker).is_err());
        assert!(serde_json::to_value(maker.build()?).is_err());
        let mut invalid = serde_json::to_value(default_loan_builder().build()?)?;
        invalid["prepayment"] = serde_json::json!({"Cpr": 1.1});
        assert!(serde_json::from_value::<Loan>(invalid).is_err());
        Ok(())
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
        let recorded_loan: Loan<Recorded> = prepaying.into_scalar(Arc::new(
            PrepaymentModelConfiguration::constant_cpr(Recorded::scalar(1.0))?,
        ))?;
        assert_eq!(recorded_loan.notional(), 100_000.0);
        Ok(())
    }

    #[test]
    fn loan_templates_reject_invalid_runoff_before_quoting_or_issuing() {
        let pricing_date = Date::new(2026, 1, 1);
        let at_issue = Period::new(0, TimeUnit::Days);
        for tenor_rates in [
            vec![],
            vec![(at_issue, 0.05), (at_issue, 0.12)],
            vec![(at_issue, 1.1)],
        ] {
            let loan_template = default_loan_builder().with_prepayment_tenors(tenor_rates);
            assert!(loan_template.resolve_dates(pricing_date).is_err());
        }
        let invalid_cpr = default_loan_builder()
            .with_prepayment_configuration(PrepaymentModelConfiguration::CPR(-0.2));
        assert!(invalid_cpr.fixed_payment_periods().is_err());
        let invalid_balloon =
            default_loan_builder().with_repayment_structure(LoanRepaymentStructure::Balloon {
                residual_fraction: 1.1,
            });
        assert!(invalid_balloon.fixed_payment_periods().is_err());
    }

    #[test]
    fn only_the_effective_prepayment_implementation_validates_its_parameters() -> Result<()> {
        struct RejectedModel;
        impl PrepaymentModel<f64> for RejectedModel {
            fn validate_parameters(&self) -> Result<()> {
                Err(QSError::InvalidValueErr("Invalid retention floor".into()))
            }
            fn conditional_prepayment_probability(
                &self,
                _: &PrepaymentModelState<f64>,
            ) -> Result<f64> {
                panic!("Invalid assumptions must be rejected before the first payment")
            }
        }
        let rejected_builder = default_loan_builder().with_custom_prepayment_model(RejectedModel);
        assert!(rejected_builder.fixed_payment_periods().is_err());
        assert!(rejected_builder.build().is_err());
        let accepted = default_loan_builder()
            .with_prepayment_configuration(PrepaymentModelConfiguration::CPR(1.2))
            .with_custom_prepayment_model(|_: &PrepaymentModelState<f64>| Ok(0.05))
            .build()?;
        assert!(accepted
            .into_scalar::<f64>(Arc::new(RejectedModel))
            .is_err());
        Ok(())
    }

    #[test]
    fn refinancing_request_follows_the_effective_prepayment_model() {
        let terms = PrepaymentModelConfiguration::Refinancing {
            base_cpr: 0.02,
            incentive_multiplier: 1.0,
            maximum_cpr: 0.8,
        };
        let maker = default_loan_builder().with_prepayment_configuration(terms.clone());
        assert!(maker.requires_refinancing_benchmark());
        let dated = maker
            .clone()
            .with_prepayment_tenors(vec![(Period::new(1, TimeUnit::Years), 0.05)]);
        assert!(!dated.requires_refinancing_benchmark());
        assert!(dated
            .with_custom_prepayment_model(terms)
            .requires_refinancing_benchmark());
        let custom = maker.with_custom_prepayment_model(PrepaymentModelConfiguration::CPR(0.05));
        assert!(!custom.requires_refinancing_benchmark());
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
        let recorded_model = configuration.map_parameters(|_, rate| Recorded::scalar(rate))?;
        let converted = trade.into_scalar::<Recorded>(Arc::new(recorded_model))?;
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

        let roundtrip = converted.into_scalar::<f64>(Arc::new(configuration))?;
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
    fn initial_installment_uses_todays_capped_publication_unless_projection_only() -> Result<()> {
        let mut fixings = FixingStore::default();
        fixings.add_fixing(&MarketIndex::EURIBOR12m, reference(), 0.10);
        let market = market(reference(), 0.02, fixings);
        let maker = loan()?.with_coupons(vec![CashflowType::floating(
            MarketIndex::EURIBOR12m,
            0.01,
            Some(0.02),
            Some(0.06),
        )?]);
        // Published 10% + 1% hits the 6% cap. A 2% forecast plus margin gives 3%.
        for (anchor_fixings, expected_rate) in [(true, 0.06), (false, 0.03)] {
            let automatic =
                maker.build_using(&market.clone().with_anchor_fixings(anchor_fixings))?;
            let explicit = maker
                .clone()
                .with_start_date(reference())
                .with_maturity_date(reference() + p("2Y")?)
                .with_initial_amortization_rate(expected_rate)
                .build()?;
            assert_eq!(
                cashflows(automatic.contractual_leg())?,
                cashflows(explicit.contractual_leg())?
            );
        }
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
