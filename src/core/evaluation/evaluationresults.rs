//! Measures returned by a pricer for a position on its evaluation date.

use crate::{
    core::evaluation::{cashflowstable::CashflowsTable, sensitivitymap::SensitivityMap},
    time::date::Date,
};

/// Optional measures returned by a pricer for one position and evaluation date.
///
/// A field is populated only when the selected pricer supplies that measure.
/// `None` is not a zero result: the measure may not have been requested or may
/// not be supported. Pricers leave unsupported result fields absent, so callers
/// should check the relevant accessor.
///
/// Value currency, quotation units, and supported measures are pricer-specific.
/// The result does not itself carry a reporting currency. Built-in position
/// values are monetary present values, not necessarily clean bond prices or
/// prices normalized per 100 nominal.
pub struct EvaluationResults {
    /// Reference or as-of date of the results.
    evaluation_date: Date,
    /// Instrument name or identifier.
    identifier: String,
    /// Price or present value.
    price: Option<f64>,
    /// Yield to maturity.
    ytm: Option<f64>,
    /// Modified duration with respect to the bond's yield convention.
    modified_duration: Option<f64>,
    /// Continuously compounded zero-volatility spread over the discount curve.
    z_spread: Option<f64>,
    /// Option-adjusted spread.
    oas: Option<f64>,
    /// Sensitivities to market inputs.
    sensitivities: Option<SensitivityMap>,
    /// Cashflows of the instrument.
    cashflows: Option<CashflowsTable>,
    /// Fair (par / breakeven) rate.
    fair_rate: Option<f64>,
    /// Signed, undiscounted coupon interest for the requested date window.
    accrued_amount: Option<f64>,
}

impl EvaluationResults {
    /// Creates a new instance of [`EvaluationResults`].
    #[must_use]
    pub const fn new(evaluation_date: Date, identifier: String) -> Self {
        Self {
            evaluation_date,
            identifier,
            price: None,
            ytm: None,
            modified_duration: None,
            z_spread: None,
            oas: None,
            sensitivities: None,
            cashflows: None,
            fair_rate: None,
            accrued_amount: None,
        }
    }

    /// Returns the reference or as-of date of the evaluation.
    #[must_use]
    pub const fn evaluation_date(&self) -> Date {
        self.evaluation_date
    }

    /// Returns the evaluated instrument identifier.
    #[must_use]
    pub fn identifier(&self) -> &str {
        &self.identifier
    }

    /// Sets the price or present value.
    #[must_use]
    pub const fn with_price(mut self, price: f64) -> Self {
        self.price = Some(price);
        self
    }

    /// Returns the requested value in the selected pricer's value units.
    ///
    /// Do not assume that the context's base currency automatically converts
    /// every pricer's output; the instrument and discount policy determine it.
    #[must_use]
    pub const fn price(&self) -> Option<f64> {
        self.price
    }

    /// Returns yield to maturity as a decimal annual rate, if available.
    ///
    /// Built-in bond pricers use the trade's yield compounding, frequency, and
    /// day-count definition. `0.05` denotes 5%, not five basis points.
    #[must_use]
    pub const fn ytm(&self) -> Option<f64> {
        self.ytm
    }

    /// Returns modified duration `-(dP/dy)/P`, if available.
    ///
    /// The derivative is with respect to the bond's decimal yield under its
    /// yield convention, not a parallel market-curve shift.
    #[must_use]
    pub const fn modified_duration(&self) -> Option<f64> {
        self.modified_duration
    }

    /// Returns the continuously compounded Z-spread as an annual decimal rate.
    ///
    /// Built-in bond pricers apply the trade's spread day counter.
    #[must_use]
    pub const fn z_spread(&self) -> Option<f64> {
        self.z_spread
    }

    /// Returns the issuer-call bond's option-adjusted spread, if available.
    ///
    /// Built-in bond engines use a continuously compounded annual decimal
    /// spread under the trade's spread day counter, not a basis-point number.
    #[must_use]
    pub const fn oas(&self) -> Option<f64> {
        self.oas
    }

    /// Returns sensitivities if available.
    #[must_use]
    pub const fn sensitivities(&self) -> Option<&SensitivityMap> {
        self.sensitivities.as_ref()
    }

    /// Sets the sensitivities to market inputs.
    #[must_use]
    pub fn with_sensitivities(mut self, sensitivities: SensitivityMap) -> Self {
        self.sensitivities = Some(sensitivities);
        self
    }

    /// Sets the cashflows of the instrument.
    #[must_use]
    pub fn with_cashflows(mut self, cashflows: CashflowsTable) -> Self {
        self.cashflows = Some(cashflows);
        self
    }

    /// Returns cashflows if available.
    #[must_use]
    pub const fn cashflows(&self) -> Option<&CashflowsTable> {
        self.cashflows.as_ref()
    }

    /// Sets the reference or as-of date.
    #[must_use]
    pub const fn with_evaluation_date(mut self, evaluation_date: Date) -> Self {
        self.evaluation_date = evaluation_date;
        self
    }

    /// Sets the instrument name or identifier.
    #[must_use]
    pub fn with_identifier(mut self, identifier: String) -> Self {
        self.identifier = identifier;
        self
    }

    /// Sets the yield to maturity.
    #[must_use]
    pub const fn with_ytm(mut self, ytm: f64) -> Self {
        self.ytm = Some(ytm);
        self
    }

    /// Sets the modified duration.
    #[must_use]
    pub const fn with_modified_duration(mut self, modified_duration: f64) -> Self {
        self.modified_duration = Some(modified_duration);
        self
    }

    /// Sets the Z-spread.
    #[must_use]
    pub const fn with_z_spread(mut self, z_spread: f64) -> Self {
        self.z_spread = Some(z_spread);
        self
    }

    /// Sets the option-adjusted spread.
    #[must_use]
    pub const fn with_oas(mut self, oas: f64) -> Self {
        self.oas = Some(oas);
        self
    }

    /// Sets the fair (par / breakeven) rate.
    #[must_use]
    pub const fn with_fair_rate(mut self, fair_rate: f64) -> Self {
        self.fair_rate = Some(fair_rate);
        self
    }

    /// Sets earned coupon interest for `Request::AccruedAmount`.
    #[must_use]
    pub const fn with_accrued_amount(mut self, amount: f64) -> Self {
        self.accrued_amount = Some(amount);
        self
    }

    /// Returns signed, undiscounted interest for the requested accrual window.
    #[must_use]
    pub const fn accrued_amount(&self) -> Option<f64> {
        self.accrued_amount
    }

    /// Returns the par or breakeven quote, if available.
    ///
    /// Its meaning depends on the product: a swap coupon is an annual decimal
    /// rate, whereas an equity or FX forward returns a delivery price or
    /// exchange rate in the contract's quotation units.
    /// The target is selected by [`Request::FairRate`](crate::core::request::Request::FairRate).
    #[must_use]
    pub const fn fair_rate(&self) -> Option<f64> {
        self.fair_rate
    }
}
