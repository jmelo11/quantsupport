//! Loans own contractual cashflows; market observations and optional prepayment
//! are evaluated by the pricer.

use crate::{
    ad::scalar::Scalar,
    core::{
        collateral::Discountable,
        instrument::{AssetClass, Instrument},
        marketdatahandling::forwardraterequest::ForwardRateRequest,
        request::LegsProvider,
        trade::{Side, Trade},
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    instruments::{
        cashflows::{cashflow::Cashflow, cashflowtype::CashflowType, leg::Leg},
        fixedincome::loanrepaymentstructure::LoanRepaymentStructure,
    },
    math::compensatedsum::CompensatedSum,
    models::{
        prepaymentmodel::PrepaymentModel,
        prepaymentmodelconfiguration::PrepaymentModelConfiguration,
    },
    time::date::Date,
    utils::errors::{QSError, Result},
};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::sync::Arc;

/// A generic loan contract assembled from the library's existing cashflows.
///
/// Coupon notionals and redemptions store a contractual `f64` baseline.
/// French valuation recalculates projected principal at coupon resets. Prepayment
/// is a separate function evaluated by the pricer; it never modifies this leg.
/// Both the leg and the prepayment model use the scalar type `T`.
/// Schedule generation and repayment defaults belong to [`super::makeloan::MakeLoan`].
/// Serialization preserves the resolved leg and the exact rate observations.
/// A custom prepayment model must expose a portable configuration to be saved.
#[derive(Clone, Serialize)]
pub struct Loan<T: Scalar = f64> {
    identifier: String,
    notional: f64,
    leg: Leg<T>,
    observations: Vec<Option<ForwardRateRequest>>,
    #[serde(serialize_with = "serialize_prepayment")]
    prepayment: Arc<dyn PrepaymentModel<T>>,
    repayment: Option<LoanRepaymentStructure>,
    credit_index: Option<MarketIndex>,
    recovery: f64,
    initial_amortization_rate: Option<f64>,
}

fn serialize_prepayment<T: Scalar + Serialize, S: Serializer>(
    model: &Arc<dyn PrepaymentModel<T>>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    model
        .configuration()
        .ok_or_else(|| {
            serde::ser::Error::custom("Loan prepayment model has no portable configuration")
        })?
        .serialize(serializer)
}

impl<'de, T: Scalar + Deserialize<'de> + 'static> Deserialize<'de> for Loan<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Terms<T: Scalar> {
            identifier: String,
            notional: f64,
            leg: Leg<T>,
            observations: Vec<Option<ForwardRateRequest>>,
            prepayment: PrepaymentModelConfiguration<T>,
            repayment: Option<LoanRepaymentStructure>,
            credit_index: Option<MarketIndex>,
            recovery: f64,
            initial_amortization_rate: Option<f64>,
        }

        let terms = Terms::deserialize(deserializer)?;
        let loan = Self::new(
            terms.identifier,
            terms.notional,
            terms.leg,
            terms.observations,
            Arc::new(terms.prepayment),
            terms.repayment,
            terms.credit_index,
            terms.recovery,
        )
        .map_err(serde::de::Error::custom)?;
        match terms.initial_amortization_rate {
            Some(rate) if !rate.is_finite() => Err(serde::de::Error::custom(
                "Invalid initial amortization rate",
            )),
            Some(rate) => Ok(loan.with_initial_amortization_rate(rate)),
            None => Ok(loan),
        }
    }
}

impl<T: Scalar> Loan<T> {
    /// Creates a contract from an existing leg and one observation per coupon.
    /// `None` observations correspond to fixed coupons. Repayment metadata is
    /// optional and is used only when a fair-rate solve rebuilds amortization.
    ///
    /// # Errors
    /// Rejects invalid principal, inconsistent coupon/redemption schedules,
    /// missing floating observations, invalid prepayment or credit terms, or a
    /// discount curve stored on the supplied leg.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        identifier: String,
        notional: f64,
        leg: Leg<T>,
        observations: Vec<Option<ForwardRateRequest>>,
        prepayment: Arc<dyn PrepaymentModel<T>>,
        repayment: Option<LoanRepaymentStructure>,
        credit_index: Option<MarketIndex>,
        recovery: f64,
    ) -> Result<Self> {
        if leg.discount_index().is_some() {
            return Err(QSError::InvalidValueErr(
                "Loan discount curves belong to the pricing policy".into(),
            ));
        }
        if identifier.trim().is_empty()
            || !notional.is_finite()
            || notional <= 0.0
            || !recovery.is_finite()
            || !(0.0..=1.0).contains(&recovery)
            || credit_index
                .as_ref()
                .is_some_and(|index| !matches!(index, MarketIndex::Credit(_)))
        {
            return Err(QSError::InvalidValueErr(
                "Invalid loan principal or credit terms".into(),
            ));
        }
        if let Some(repayment_terms) = &repayment {
            repayment_terms.validate_parameters()?;
        }
        prepayment.validate_parameters()?;
        validate_loan_cashflows(&leg, notional, &observations)?;
        Ok(Self {
            identifier,
            notional,
            leg: leg.with_side(Side::LongReceive),
            observations,
            prepayment,
            repayment,
            credit_index,
            recovery,
            initial_amortization_rate: None,
        })
    }

    /// Initial annual rate used to freeze builder-generated amortization.
    /// Directly assembled contracts may have no associated construction rate.
    #[must_use]
    pub const fn initial_amortization_rate(&self) -> Option<f64> {
        self.initial_amortization_rate
    }

    /// Records the construction rate associated with the existing principal schedule.
    #[must_use]
    pub const fn with_initial_amortization_rate(mut self, rate: f64) -> Self {
        self.initial_amortization_rate = Some(rate);
        self
    }

    /// Original contractual principal.
    #[must_use]
    pub const fn notional(&self) -> f64 {
        self.notional
    }

    /// Returns contractual principal after payments on `as_of` have settled.
    ///
    /// Sums remaining scheduled redemptions without market data, prepayments,
    /// defaults, position signs or notional overrides. Returns zero before the
    /// initial advance and after the final principal payment.
    ///
    /// # Errors
    /// Propagates invalid redemption amounts or a nonfinite sum.
    pub fn contractual_principal(&self, as_of: Date) -> Result<f64> {
        if as_of < self.start_date() {
            return Ok(0.0);
        }
        let mut principal = CompensatedSum::default();
        for cashflow in self.leg.cashflows() {
            if let CashflowType::Redemption(redemption) = cashflow {
                if redemption.payment_date() > as_of {
                    principal.add(redemption.amount()?)?;
                }
            }
        }
        Ok(principal.total())
    }
    /// Contractual cashflows, unaffected by prepayment or valuation.
    #[must_use]
    pub const fn contractual_leg(&self) -> &Leg<T> {
        &self.leg
    }
    /// One slot per coupon in payment order. Fixed rates have no request.
    /// Consecutive floating coupons may share an annual reset even if paid monthly.
    /// Principal exchanges do not consume a slot.
    #[must_use]
    pub fn coupon_rate_observations(&self) -> &[Option<ForwardRateRequest>] {
        &self.observations
    }
    /// The borrower's conditional repayment rule on contractual coupon dates.
    /// A portfolio can override this rule on its own review calendar while the
    /// signed loan keeps the original assumption for independent valuation.
    #[must_use]
    pub fn prepayment_model(&self) -> &dyn PrepaymentModel<T> {
        self.prepayment.as_ref()
    }

    /// Converts contractual cashflow scalars and installs a target-scalar prepayment model.
    ///
    /// An arbitrary prepayment model cannot be converted between scalar types.
    /// Supply an equivalent model for `U`, such as the same portable prepayment
    /// configuration or a custom model that retains the required AD dependencies.
    /// All other contract terms are preserved.
    ///
    /// # Errors
    /// Returns the target model's parameter error before converting the leg.
    pub fn into_scalar<U: Scalar>(self, prepayment: Arc<dyn PrepaymentModel<U>>) -> Result<Loan<U>>
    where
        Leg<U>: From<Leg<T>>,
    {
        prepayment.validate_parameters()?;
        Ok(Loan {
            identifier: self.identifier,
            notional: self.notional,
            leg: self.leg.into(),
            observations: self.observations,
            prepayment,
            repayment: self.repayment,
            credit_index: self.credit_index,
            recovery: self.recovery,
            initial_amortization_rate: self.initial_amortization_rate,
        })
    }
    /// Builder-provided structure for optional fair-rate schedule rebuilding.
    #[must_use]
    pub const fn repayment_structure(&self) -> Option<&LoanRepaymentStructure> {
        self.repayment.as_ref()
    }
    /// Optional survival curve.
    #[must_use]
    pub const fn credit_curve_index(&self) -> Option<&MarketIndex> {
        self.credit_index.as_ref()
    }
    /// Recovery fraction on default.
    #[must_use]
    pub const fn recovery_fraction(&self) -> f64 {
        self.recovery
    }
    /// Initial principal advance date.
    #[must_use]
    pub const fn start_date(&self) -> Date {
        self.leg.first_payment_date()
    }
    /// Last contractual payment date.
    #[must_use]
    pub const fn maturity_date(&self) -> Date {
        self.leg.last_payment_date()
    }
    /// Payment currency.
    #[must_use]
    pub fn currency(&self) -> Currency {
        self.leg.currency()
    }
}

/// Checks coupon observations independently of principal/date reconciliation.
fn validate_loan_observation(
    index: Option<&MarketIndex>,
    observation: Option<&Option<ForwardRateRequest>>,
) -> Result<()> {
    let observation = observation
        .ok_or_else(|| QSError::InvalidValueErr("Missing loan coupon observation entry".into()))?;
    match (index, observation) {
        (None, None) => Ok(()),
        (Some(index), Some(request))
            if request.market_index() == *index
                && request
                    .start_date()
                    .zip(request.end_date())
                    .is_some_and(|(start, end)| end > start) =>
        {
            Ok(())
        }
        _ => Err(QSError::InvalidValueErr(
            "Invalid loan index observation".into(),
        )),
    }
}

/// Reconciles the ordered coupon/principal schedule in one pass.
fn validate_loan_cashflows<T: Scalar>(
    leg: &Leg<T>,
    notional: f64,
    observations: &[Option<ForwardRateRequest>],
) -> Result<()> {
    let mut outstanding_principal = notional;
    let mut coupon_count = 0;
    let mut previous_accrual_end = Some(leg.first_payment_date());
    let mut redemption_date = None;
    let mut advance_count = 0;
    for cashflow in leg.cashflows() {
        let (opening_principal, accrual_start, accrual_end, payment_date, coupon_index) =
            if let Some(coupon) = cashflow.linear_coupon() {
                (
                    coupon.notional(),
                    coupon.accrual_start_date(),
                    coupon.accrual_end_date(),
                    coupon.payment_date(),
                    coupon.index_reset().map(|(coupon_index, _)| coupon_index),
                )
            } else {
                match cashflow {
                    CashflowType::OptionEmbeddedCoupon(coupon) => (
                        coupon.notional(),
                        coupon.accrual_start_date(),
                        coupon.accrual_end_date(),
                        coupon.payment_date(),
                        Some(coupon.market_index()),
                    ),
                    CashflowType::Redemption(redemption) => {
                        let redemption_amount = redemption.amount()?;
                        if redemption_date != Some(redemption.payment_date())
                            || !redemption_amount.is_finite()
                            || redemption_amount < 0.0
                            || redemption_amount > notional.mul_add(1e-10, outstanding_principal)
                        {
                            return Err(QSError::InvalidValueErr(
                                "Invalid contractual loan redemption".into(),
                            ));
                        }
                        outstanding_principal =
                            (outstanding_principal - redemption_amount).max(0.0);
                        continue;
                    }
                    CashflowType::Disbursement(advance) => {
                        if coupon_count != 0
                            || advance_count != 0
                            || advance.payment_date() != leg.first_payment_date()
                            || (advance.amount()? - notional).abs() > notional * 1e-10
                        {
                            return Err(QSError::InvalidValueErr(
                                "Loan leg requires one initial principal advance".into(),
                            ));
                        }
                        advance_count += 1;
                        continue;
                    }
                    _ => {
                        return Err(QSError::InvalidValueErr(
                            "Loan legs require coupons, redemptions and an initial advance".into(),
                        ))
                    }
                }
            };
        cashflow.validate_coupon()?;
        validate_loan_observation(coupon_index, observations.get(coupon_count))?;
        validate_coupon_balance_and_accrual_dates(
            outstanding_principal,
            opening_principal,
            accrual_start,
            accrual_end,
            previous_accrual_end,
        )?;
        previous_accrual_end = Some(accrual_end);
        redemption_date = Some(payment_date);
        coupon_count += 1;
    }
    if advance_count != 1
        || coupon_count == 0
        || coupon_count != observations.len()
        || outstanding_principal > notional * 1e-10
    {
        return Err(QSError::InvalidValueErr(
            "Loan cashflows must repay the full original principal".into(),
        ));
    }
    Ok(())
}

/// Checks opening balances and contiguous accrual dates to relative tolerance 1e-10.
fn validate_coupon_balance_and_accrual_dates(
    outstanding_principal: f64,
    coupon_notional: f64,
    accrual_start: Date,
    accrual_end: Date,
    previous_accrual_end: Option<Date>,
) -> Result<()> {
    if !coupon_notional.is_finite()
        || coupon_notional <= 0.0
        || (outstanding_principal - coupon_notional).abs() > outstanding_principal.max(1.0) * 1e-10
        || accrual_start >= accrual_end
        || previous_accrual_end.is_some_and(|previous| previous != accrual_start)
    {
        return Err(QSError::InvalidValueErr("Loan coupons must use the contractual outstanding principal and contiguous accrual periods".into()));
    }
    Ok(())
}

impl<T: Scalar> Instrument for Loan<T> {
    /// Returns an owned copy of the contract identifier.
    fn identifier(&self) -> String {
        self.identifier.clone()
    }
}
impl<T: Scalar> LegsProvider<T> for Loan<T> {
    /// Returns the single contractual leg, including the initial advance.
    fn legs(&self) -> &[Leg<T>] {
        std::slice::from_ref(&self.leg)
    }
}
impl<T: Scalar> Discountable for Loan<T> {
    /// Classifies the loan as fixed income for discount-policy selection.
    fn asset_class(&self) -> AssetClass {
        AssetClass::FixedIncome
    }
    /// Returns the payment currency of the contractual leg.
    fn currency(&self) -> Currency {
        self.leg.currency()
    }
}

/// A signed position in a loan contract.
#[derive(Clone, Serialize, Deserialize)]
#[serde(bound(deserialize = "Loan<T>: Deserialize<'de>"))]
pub struct LoanTrade<T: Scalar = f64> {
    instrument: Loan<T>,
    trade_date: Date,
    side: Side,
}
impl<T: Scalar> LoanTrade<T> {
    /// Creates a loan position.
    ///
    /// `trade_date` records the position's execution date; the market provider
    /// supplies the valuation date. `side` signs projected receipts without
    /// changing the contract's principal or cashflows.
    #[must_use]
    pub const fn new(instrument: Loan<T>, trade_date: Date, side: Side) -> Self {
        Self {
            instrument,
            trade_date,
            side,
        }
    }

    /// Converts the loan using an explicit target-scalar prepayment model.
    ///
    /// Preserves the trade date and side. See [`Loan::into_scalar`] for model
    /// conversion requirements.
    ///
    /// # Errors
    /// Returns the target prepayment model's parameter error.
    pub fn into_scalar<U: Scalar>(
        self,
        prepayment: Arc<dyn PrepaymentModel<U>>,
    ) -> Result<LoanTrade<U>>
    where
        Leg<U>: From<Leg<T>>,
    {
        Ok(LoanTrade::new(
            self.instrument.into_scalar(prepayment)?,
            self.trade_date,
            self.side,
        ))
    }
}
impl<T: Scalar> Trade<Loan<T>> for LoanTrade<T> {
    /// Returns the underlying loan contract.
    fn instrument(&self) -> &Loan<T> {
        &self.instrument
    }
    /// Returns the position's execution date.
    fn trade_date(&self) -> Date {
        self.trade_date
    }
    /// Returns the direction used to sign the loan's projected receipts.
    fn side(&self) -> Side {
        self.side
    }
}
impl<T: Scalar> LegsProvider<T> for LoanTrade<T> {
    /// Exposes contractual cashflows; projected receipts belong to pricing state.
    fn legs(&self) -> &[Leg<T>] {
        self.instrument.legs()
    }
}
