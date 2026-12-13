//! Builder and conversion utilities for [`ContingentClaim`](crate::xva::contigentclaim::ContingentClaim).
//!
//! * [`MakeContingentClaim`](crate::xva::makecontigentclaim::MakeContingentClaim) — step-by-step builder with validation.
//! * [`IntoContingentClaims`](crate::xva::makecontigentclaim::IntoContingentClaims) — trait for decomposing high-level
//!   structures (e.g. [`Leg`](crate::instruments::cashflows::leg::Leg)) into a flat list of claims.

use crate::{
    core::{collateral::Discountable, trade::Side},
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    instruments::cashflows::{
        cashflow::Cashflow,
        cashflowtype::CashflowType,
        coupons::{LinearCoupon, NonLinearCoupon},
        leg::Leg,
    },
    time::date::Date,
    utils::errors::{QSError, Result},
    xva::{claimevaluationstrategy::ClaimEvaluationStrategy, contigentclaim::ContingentClaim},
};

/// Builder for [`ContingentClaim`].
///
/// Uses the same `with_*` + `build()` pattern as [`MakeLeg`](crate::instruments::cashflows::makeleg::MakeLeg) and [`MakeSwap`](crate::instruments::rates::makeswap::MakeSwap).
///
/// ## Example
/// ```
/// use quantsupport::prelude::*;
/// use quantsupport::xva::claimevaluationstrategy::ClaimEvaluationStrategy;
/// use quantsupport::xva::makecontigentclaim::MakeContingentClaim;
///
/// let claim = MakeContingentClaim::default()
///     .with_trade_id("swap_1".into())
///     .with_leg_id(0)
///     .with_payment_date(Date::new(2025, 6, 15))
///     .with_currency(Currency::USD)
///     .with_notional(1_000_000.0)
///     .with_side(Side::LongReceive)
///     .with_evaluation_strategy(ClaimEvaluationStrategy::Deterministic { amount: 0.015 })
///     .build()
///     .expect("failed to build claim");
/// assert_eq!(claim.notional(), 1_000_000.0);
/// ```
#[derive(Default)]
pub struct MakeContingentClaim {
    trade_id: Option<String>,
    leg_id: Option<usize>,
    payment_date: Option<Date>,
    fixing_date: Option<Date>,
    accrual_start: Option<Date>,
    accrual_end: Option<Date>,
    currency: Option<Currency>,
    foreign_currency: Option<Currency>,
    notional: Option<f64>,
    side: Option<Side>,
    evaluation_strategy: Option<ClaimEvaluationStrategy>,
    index: Option<MarketIndex>,
}

impl MakeContingentClaim {
    /// Sets the trade identifier.
    #[must_use]
    pub fn with_trade_id(mut self, trade_id: String) -> Self {
        self.trade_id = Some(trade_id);
        self
    }

    /// Sets the leg identifier.
    #[must_use]
    pub const fn with_leg_id(mut self, leg_id: usize) -> Self {
        self.leg_id = Some(leg_id);
        self
    }

    /// Sets the payment date.
    #[must_use]
    pub const fn with_payment_date(mut self, payment_date: Date) -> Self {
        self.payment_date = Some(payment_date);
        self
    }

    /// Sets the fixing date.
    #[must_use]
    pub const fn with_fixing_date(mut self, fixing_date: Date) -> Self {
        self.fixing_date = Some(fixing_date);
        self
    }

    /// Sets the accrual start date.
    #[must_use]
    pub const fn with_accrual_start(mut self, accrual_start: Date) -> Self {
        self.accrual_start = Some(accrual_start);
        self
    }

    /// Sets the accrual end date.
    #[must_use]
    pub const fn with_accrual_end(mut self, accrual_end: Date) -> Self {
        self.accrual_end = Some(accrual_end);
        self
    }

    /// Sets the claim's payment currency.
    #[must_use]
    pub const fn with_currency(mut self, currency: Currency) -> Self {
        self.currency = Some(currency);
        self
    }

    /// Sets the foreign currency (for cross-currency claims).
    #[must_use]
    pub const fn with_foreign_currency(mut self, currency: Currency) -> Self {
        self.foreign_currency = Some(currency);
        self
    }

    /// Sets the notional amount.
    #[must_use]
    pub const fn with_notional(mut self, notional: f64) -> Self {
        self.notional = Some(notional);
        self
    }

    /// Sets the trade side (pay or receive).
    #[must_use]
    pub const fn with_side(mut self, side: Side) -> Self {
        self.side = Some(side);
        self
    }

    /// Sets the evaluation strategy (deterministic, linear rate, etc.).
    #[must_use]
    pub fn with_evaluation_strategy(mut self, strategy: ClaimEvaluationStrategy) -> Self {
        self.evaluation_strategy = Some(strategy);
        self
    }

    /// Sets the market index for the underlying rate or asset.
    #[must_use]
    pub fn with_index(mut self, index: MarketIndex) -> Self {
        self.index = Some(index);
        self
    }

    /// Validates required fields and builds the [`ContingentClaim`].
    ///
    /// # Errors
    ///
    /// Returns [`QSError::InvalidValueErr`] if any required field
    /// (`trade_id`, `leg_id`, `payment_date`, `currency`, `notional`,
    /// `side`, `evaluation_strategy`) was not set.
    pub fn build(self) -> Result<ContingentClaim> {
        let trade_id = self
            .trade_id
            .ok_or_else(|| QSError::InvalidValueErr("trade_id is required".into()))?;
        let leg_id = self
            .leg_id
            .ok_or_else(|| QSError::InvalidValueErr("leg_id is required".into()))?;
        let payment_date = self
            .payment_date
            .ok_or_else(|| QSError::InvalidValueErr("payment_date is required".into()))?;
        let currency = self
            .currency
            .ok_or_else(|| QSError::InvalidValueErr("currency is required".into()))?;
        let notional = self
            .notional
            .ok_or_else(|| QSError::InvalidValueErr("notional is required".into()))?;
        let side = self
            .side
            .ok_or_else(|| QSError::InvalidValueErr("side is required".into()))?;
        let evaluation_strategy = self
            .evaluation_strategy
            .ok_or_else(|| QSError::InvalidValueErr("evaluation_strategy is required".into()))?;

        Ok(ContingentClaim::new(
            trade_id,
            leg_id,
            payment_date,
            self.fixing_date,
            self.accrual_start,
            self.accrual_end,
            currency,
            self.foreign_currency,
            notional,
            side,
            evaluation_strategy,
            self.index,
        ))
    }
}

/// Trait for types that can be decomposed into a flat list of [`ContingentClaim`]s.
///
/// Implemented for [`Leg<f64>`] (converts each cashflow into one claim)
/// and for `Vec<Leg<f64>>` (concatenates all legs).
pub trait IntoContingentClaims {
    /// Decomposes `self` into contingent claims, tagging each with `trade_id`.
    ///
    /// # Errors
    /// Returns an error if a cashflow cannot be converted into a contingent claim.
    #[allow(clippy::wrong_self_convention)]
    fn into_contingent_claims(&self, trade_id: &str) -> Result<Vec<ContingentClaim>>;
}

impl IntoContingentClaims for Leg<f64> {
    #[allow(clippy::too_many_lines)]
    fn into_contingent_claims(&self, trade_id: &str) -> Result<Vec<ContingentClaim>> {
        let mut claims = Vec::with_capacity(self.cashflows().len());

        for cf in self.cashflows() {
            let base = MakeContingentClaim::default()
                .with_trade_id(trade_id.to_string())
                .with_leg_id(self.id())
                .with_currency(self.currency())
                .with_side(cf.payment_side(self.side()));

            let claim = match cf {
                CashflowType::FixedRateCoupon(coupon) => {
                    // Cashflow::amount() returns rate × τ × notional, but evaluate()
                    // multiplies by notional, so we normalise to rate × τ.
                    let amount = Cashflow::<f64>::amount(coupon)? / coupon.notional();
                    base.with_payment_date(Cashflow::<f64>::payment_date(coupon))
                        .with_accrual_start(coupon.accrual_start_date())
                        .with_accrual_end(coupon.accrual_end_date())
                        .with_notional(coupon.notional())
                        .with_evaluation_strategy(ClaimEvaluationStrategy::Deterministic { amount })
                        .build()?
                }
                CashflowType::FloatingRateCoupon(coupon) => {
                    if coupon.overnight_conventions().is_some_and(|conventions| *conventions != crate::instruments::rates::oisconventions::OvernightCouponConventions::default()) {
                        return Err(QSError::NotImplementedErr("Nonstandard overnight observation conventions are not supported by XVA claim conversion".into()));
                    }
                    let forward_index = self
                        .forward_index()
                        .cloned()
                        .unwrap_or_else(|| coupon.market_index().clone());
                    base.with_payment_date(Cashflow::<f64>::payment_date(coupon))
                        .with_fixing_date(coupon.accrual_start_date())
                        .with_accrual_start(coupon.accrual_start_date())
                        .with_accrual_end(coupon.accrual_end_date())
                        .with_notional(LinearCoupon::<f64>::notional(coupon))
                        .with_index(forward_index)
                        .with_evaluation_strategy(ClaimEvaluationStrategy::LinearRate {
                            spread: coupon.spread(),
                            day_counter: coupon.day_counter(),
                        })
                        .build()?
                }
                CashflowType::OptionEmbeddedCoupon(coupon) => {
                    let forward_index = self
                        .forward_index()
                        .cloned()
                        .unwrap_or_else(|| coupon.market_index().clone());
                    let day_counter = coupon
                        .market_index()
                        .rate_index_details()
                        .map_or(crate::time::daycounter::DayCounter::Actual360, |d| {
                            d.rate_definition().day_counter()
                        });
                    base.with_payment_date(NonLinearCoupon::<f64>::payment_date(coupon))
                        .with_fixing_date(NonLinearCoupon::<f64>::accrual_start_date(coupon))
                        .with_accrual_start(NonLinearCoupon::<f64>::accrual_start_date(coupon))
                        .with_accrual_end(NonLinearCoupon::<f64>::accrual_end_date(coupon))
                        .with_notional(NonLinearCoupon::<f64>::notional(coupon))
                        .with_index(forward_index)
                        .with_evaluation_strategy(ClaimEvaluationStrategy::NonLinearRate {
                            payoff_ops: coupon.payoff_ops().clone(),
                            spread: coupon.spread(),
                            strike: 0.0,
                            day_counter,
                        })
                        .build()?
                }
                CashflowType::Redemption(cf)
                | CashflowType::Disbursement(cf)
                | CashflowType::ConstantAmount(cf) => {
                    let amount = Cashflow::<f64>::amount(cf)?;
                    base.with_payment_date(cf.payment_date())
                        .with_notional(amount)
                        .with_evaluation_strategy(ClaimEvaluationStrategy::Deterministic {
                            amount: 1.0,
                        })
                        .build()?
                }
                CashflowType::OptionEmbeddedCashflow(cf) => {
                    let forward_index = self
                        .forward_index()
                        .cloned()
                        .unwrap_or_else(|| cf.market_index().clone());
                    base.with_payment_date(self.last_payment_date())
                        .with_notional(cf.value())
                        .with_index(forward_index)
                        .with_evaluation_strategy(ClaimEvaluationStrategy::SpotPayoff {
                            payoff_ops: cf.payoff_ops().clone(),
                            strike: 0.0,
                            observation_date: self.last_payment_date(),
                        })
                        .build()?
                }
            };
            claims.push(claim);
        }

        Ok(claims)
    }
}

impl IntoContingentClaims for Vec<Leg<f64>> {
    fn into_contingent_claims(&self, trade_id: &str) -> Result<Vec<ContingentClaim>> {
        self.as_slice().into_contingent_claims(trade_id)
    }
}

impl IntoContingentClaims for [Leg<f64>] {
    fn into_contingent_claims(&self, trade_id: &str) -> Result<Vec<ContingentClaim>> {
        let mut claims = Vec::new();
        for leg in self {
            claims.extend(leg.into_contingent_claims(trade_id)?);
        }
        Ok(claims)
    }
}
