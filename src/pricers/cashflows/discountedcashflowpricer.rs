use crate::{
    ad::{Recorded, Recording, RecordingScope},
    core::{
        collateral::{DiscountPolicy, Discountable},
        evaluationresults::{EvaluationResults, SensitivityMap},
        instrument::Instrument,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            fixingrequest::FixingRequest,
            fxrequest::FxRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
        },
        pricer::Pricer,
        pricerstate::PricerState,
        request::{
            accrued_amount, HandleAccruedAmount, HandleCashflows, HandleFairRate,
            HandleSensitivities, HandleValue, LegsProvider, Request,
        },
        trade::Trade,
    },
    indices::marketindex::MarketIndex,
    instruments::cashflows::{
        cashflow::Cashflow, cashflowtype::CashflowType, floatingratecoupon::FloatingRateCoupon,
        leg::Leg,
    },
    rates::interestrate::InterestRate,
    time::date::Date,
    utils::errors::{QSError, Result},
};
use std::{borrow::Cow, collections::HashSet, marker::PhantomData};

/// Only floating coupons have per-valuation fixing slots. Their clone creates
/// a separate lock so the shared trade never holds another capture's projection.
fn valuation_legs(legs: &[Leg<Recorded>]) -> Cow<'_, [Leg<Recorded>]> {
    if legs
        .iter()
        .flat_map(Leg::cashflows)
        .any(|flow| matches!(flow, CashflowType::FloatingRateCoupon(_)))
    {
        Cow::Owned(legs.to_vec())
    } else {
        Cow::Borrowed(legs)
    }
}

/// State for cashflow discounting, holding market data and intermediate values.
struct DCFState<'a> {
    /// The computed DCF value.
    value: Option<Recorded>,
    /// Market data response for discount curves.
    md_response: Option<MarketData>,
    /// Resolved legs used by default cashflows handling.
    legs: &'a [Leg<Recorded>],
    /// The evaluation date, used to determine if a fixing is in the past.
    eval_date: Date,
}

impl PricerState for DCFState<'_> {
    fn get_market_data_reponse(&self) -> Option<&MarketData> {
        self.md_response.as_ref()
    }

    fn get_market_data_reponse_mut(&mut self) -> Option<&mut MarketData> {
        self.md_response.as_mut()
    }
}

/// Discounts resolved linear cashflows with each leg's direction.
///
/// Supports fixed and floating coupons, constant amounts and principal exchanges.
/// Embedded options and other nonlinear cashflows are rejected. Historical observations
/// resolve started coupons, while future coupons use their forwarding curves.
/// Resolved fixings live only in this evaluation. Request cashflows to inspect them.
/// A discount policy can select separate collateral curves. Cross-currency
/// collateral discounting converts leg amounts at spot into collateral currency.
/// The context supplies the base currency for monetary values and sensitivities,
/// including spot FX risk.
///
/// Valuation excludes payments strictly before the evaluation date and includes
/// same-day payments. Contractual accrual dates are retained, including for
/// deposits whose initial advance has settled. Default cashflow reports are
/// undiscounted and apply the same leg and disbursement signs used in NPV;
/// their requested reporting window does not change valuation payment selection.
///
/// Supported requests are value, sensitivities, cashflows, fair rate and accrued amount.
/// Other requests leave their result fields absent. `FairRate(index)` selects a
/// zero-based leg and solves its fixed coupon or floating spread to zero total
/// trade PV, including principal exchanges and each leg's curves and direction.
/// Selected spreads compounded daily are rejected because their quote exposure
/// is nonlinear. Missing or ambiguous curve selection, missing required fixings, and
/// unsupported payoffs produce errors.
///
/// ## Example
/// ```rust
/// use quantsupport::prelude::*;
///
/// // Create the pricer for a FixedRateBond/Trade pair
/// let pricer: DiscountedCashflowPricer<FixedRateBond<Recorded>, FixedRateBondTrade<Recorded>> =
///     DiscountedCashflowPricer::new();
///
/// // Or use it for a FloatingRateNote:
/// let frn_pricer: DiscountedCashflowPricer<FloatingRateNote<Recorded>, FloatingRateNoteTrade<Recorded>> =
///     DiscountedCashflowPricer::new();
///
/// // Evaluation requires a MarketDataProvider. The typical flow is:
/// //   let results = pricer.evaluate(&trade, &[Request::Value, Request::Sensitivities], &ctx);
/// ```
pub struct DiscountedCashflowPricer<I, T> {
    _phantom: PhantomData<fn() -> (I, T)>,
    discount_policy: Option<Box<dyn DiscountPolicy>>,
}

impl<I, T> DiscountedCashflowPricer<I, T> {
    /// Creates a new [`DiscountedCashflowPricer`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            _phantom: PhantomData,
            discount_policy: None,
        }
    }
}

impl LegsProvider<Recorded> for DCFState<'_> {
    /// Returns the trade legs used by the existing cashflow valuation.
    fn legs(&self) -> &[Leg<Recorded>] {
        self.legs
    }
}

impl<I, T> HandleCashflows<T, DCFState<'_>> for DiscountedCashflowPricer<I, T>
where
    I: Instrument,
    T: LegsProvider<Recorded> + Trade<I>,
{
}

impl<I, T> Default for DiscountedCashflowPricer<I, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<I, T> HandleSensitivities<T, DCFState<'_>> for DiscountedCashflowPricer<I, T>
where
    I: Instrument,
    T: LegsProvider<Recorded> + Trade<I>,
{
    fn handle_sensitivities(&self, trade: &T, state: &mut DCFState<'_>) -> Result<SensitivityMap> {
        let price = if let Some(p) = state.value {
            p
        } else {
            let _ = self.handle_value(trade, state)?;
            state
                .value
                .ok_or_else(|| QSError::NotFoundErr("Missing state.".into()))?
        };

        // Cached values retain their graph across requests, including prior adjoints.
        Recording::reset_derivatives();
        let () = price.differentiate_accumulating()?;

        // Collect sensitivities from all unique discount curves used in valuation
        let mut all_ids = Vec::new();
        let mut all_exposures = Vec::new();
        let mut seen_indices = HashSet::new();

        let mut collect_curve = |index: &MarketIndex| -> Result<()> {
            if seen_indices.insert(index.clone()) {
                let curve = state.get_discount_curve_element(index)?.curve();
                for (label, pillar) in curve.pillars().unwrap_or_default() {
                    all_ids.push(label);
                    all_exposures.push(pillar.derivative()?.value());
                }
            }
            Ok(())
        };
        for leg in state.legs {
            if let Some(index) = leg.forward_index() {
                collect_curve(index)?;
            }
            if let Some(index) = leg.discount_index() {
                collect_curve(&index)?;
            }
        }
        if let Some(policy) = &self.discount_policy {
            for leg in state.legs {
                collect_curve(&policy.accept(leg)?)?;
            }
        }

        for (label, exposure) in state.get_fx_sensitivities()? {
            all_ids.push(label);
            all_exposures.push(exposure);
        }

        SensitivityMap::default()
            .with_instrument_keys(&all_ids)
            .with_exposure(&all_exposures)
            .aggregate()
    }
}

impl<I, T> DiscountedCashflowPricer<I, T> {
    /// Returns spot conversion from leg currency to the context base currency.
    /// Returns one when no currency conversion is needed.
    fn conversion_factor(
        leg: &Leg<Recorded>,
        index: &MarketIndex,
        state: &DCFState<'_>,
    ) -> Result<Recorded> {
        let target = state
            .get_market_data_reponse()
            .and_then(MarketData::base_currency)
            .or(match index {
                MarketIndex::Collateral(_, currency) => Some(*currency),
                _ => None,
            });
        target
            .filter(|target| *target != leg.currency())
            .map_or_else(
                || Ok(Recorded::one()),
                |target| state.get_exchange_rate(leg.currency(), target),
            )
    }

    /// Selects a policy or leg discount index, falling back to an unambiguous currency curve.
    fn select_discount_index(
        &self,
        leg: &Leg<Recorded>,
        state: &DCFState<'_>,
    ) -> Result<MarketIndex> {
        let leg_currency = leg.currency();
        let leg_has_floating = leg
            .cashflows()
            .iter()
            .any(|cf| matches!(cf, CashflowType::FloatingRateCoupon(_)));
        let index = if let Some(policy) = &self.discount_policy {
            policy.accept(leg)?
        } else if leg_has_floating {
            let mut matching = state
                .get_market_data_reponse()
                .ok_or_else(|| QSError::NotFoundErr("MarketDataResponse not available.".into()))?
                .constructed_elements()
                .discount_curves()
                .iter()
                .filter(|(idx, _)| {
                    idx.rate_index_details()
                        .is_ok_and(|d| d.currency() == leg_currency)
                })
                .map(|(index, _)| index.clone());

            let first = matching.next().ok_or_else(|| {
                    QSError::NotFoundErr(format!(
                        "No discount curve found for currency {leg_currency}. For derivative legs without CSA this curve is required as risk-free discounting curve."
                    ))
                })?;

            if matching.next().is_some() {
                return Err(QSError::InvalidValueErr(format!(
                        "Multiple discount curves found for currency {leg_currency}. Set a leg market index or a discount policy to disambiguate discounting."
                    )));
            }

            first
        } else if let Some(index) = leg.discount_index() {
            index
        } else if let Some(index) = leg.forward_index() {
            index.clone()
        } else {
            let mut matching = state
                .get_market_data_reponse()
                .ok_or_else(|| QSError::NotFoundErr("MarketDataResponse not available.".into()))?
                .constructed_elements()
                .discount_curves()
                .iter()
                .filter(|(idx, _)| {
                    idx.rate_index_details()
                        .is_ok_and(|d| d.currency() == leg_currency)
                })
                .map(|(index, _)| index.clone());

            let first = matching.next().ok_or_else(|| {
                    QSError::NotFoundErr(format!(
                        "No discount curve found for currency {leg_currency}. Provide a leg market index or load a risk-free curve for this currency."
                    ))
                })?;

            if matching.next().is_some() {
                return Err(QSError::InvalidValueErr(format!(
                        "Multiple discount curves found for currency {leg_currency}. Set leg market index to select discount curve explicitly."
                    )));
            }

            first
        };
        Ok(index)
    }
}

impl<I, T> DiscountedCashflowPricer<I, T>
where
    T: LegsProvider<Recorded>,
{
    /// Collects historical observations for the coupons needed by this evaluation.
    fn fixing_requests(
        trade: &T,
        evaluation_date: Date,
        anchor_fixings: bool,
        window: Option<(Date, Date)>,
    ) -> Result<Vec<FixingRequest>> {
        let mut fixing_requests = Vec::new();
        for leg in trade.legs() {
            for cashflow in leg.cashflows() {
                if let CashflowType::FloatingRateCoupon(coupon) = cashflow {
                    if window.is_some_and(|(start, end)| {
                        end <= coupon.accrual_start_date()
                            || start >= coupon.accrual_end_date()
                            || start == end
                    }) {
                        continue;
                    }
                    if !anchor_fixings {
                        continue;
                    }
                    let index = leg.forward_index().unwrap_or_else(|| coupon.market_index());
                    if coupon.overnight_conventions().is_some() {
                        for date in coupon.overnight_fixing_dates(evaluation_date)? {
                            if date < evaluation_date {
                                fixing_requests.push(FixingRequest::new(index.clone(), date));
                            }
                        }
                    } else if coupon.fixing_date() < evaluation_date {
                        fixing_requests
                            .push(FixingRequest::new(index.clone(), coupon.fixing_date()));
                    }
                }
            }
        }

        Ok(fixing_requests)
    }

    /// Resolve observations independently of discounting principal advances.
    fn resolve_coupons(state: &DCFState<'_>, window: Option<(Date, Date)>) -> Result<()> {
        for leg in state.legs {
            if !leg.is_linear() {
                return Err(QSError::NotImplementedErr(format!(
                    "Nonlinear payoff in leg {}",
                    leg.id()
                )));
            }
            for cashflow in leg.cashflows() {
                if !matches!(
                    cashflow,
                    CashflowType::FixedRateCoupon(_)
                        | CashflowType::FloatingRateCoupon(_)
                        | CashflowType::Redemption(_)
                        | CashflowType::ConstantAmount(_)
                        | CashflowType::Disbursement(_)
                ) {
                    return Err(QSError::NotImplementedErr(format!(
                        "Option-embedded cashflow in leg {}",
                        leg.id()
                    )));
                }
                let CashflowType::FloatingRateCoupon(coupon) = cashflow else {
                    continue;
                };
                if window.is_some_and(|(start, end)| {
                    end <= coupon.accrual_start_date()
                        || start >= coupon.accrual_end_date()
                        || start == end
                }) {
                    continue;
                }
                let forward_index = leg.forward_index().ok_or_else(|| {
                    QSError::NotFoundErr(
                        "A market index must be set to price floating rate coupons.".to_string(),
                    )
                })?;

                coupon.set_fixing(Self::coupon_rate(coupon, forward_index, state)?);
            }
        }
        Ok(())
    }

    fn coupon_rate(
        coupon: &FloatingRateCoupon<Recorded>,
        forward_index: &MarketIndex,
        state: &DCFState<'_>,
    ) -> Result<Recorded> {
        if coupon.overnight_conventions().is_some() {
            let curve = state.get_discount_curve_element(forward_index)?.curve();
            let response = state
                .get_market_data_reponse()
                .ok_or_else(|| QSError::NotFoundErr("MarketDataResponse not available".into()))?;
            return coupon.overnight_rate_with_fixing_policy(
                state.eval_date,
                response.anchor_fixings(),
                |date| curve.discount_factor(date),
                |date| {
                    Ok(response.fixings().get(forward_index).and_then(|values| {
                        (date < state.eval_date)
                            .then(|| values.get(&date).copied())
                            .flatten()
                    }))
                },
            );
        }
        if state
            .get_market_data_reponse()
            .is_none_or(MarketData::anchor_fixings)
            && coupon.fixing_date() < state.eval_date
        {
            return state
                .get_fixing(forward_index, coupon.fixing_date())
                .map(Recorded::new);
        }

        let forward_curve = state.get_discount_curve_element(forward_index)?.curve();
        let convention = coupon
            .market_index()
            .rate_index_details()?
            .rate_definition();
        let growth: Recorded = forward_curve.discount_factor(coupon.accrual_start_date())?
            / forward_curve.discount_factor(coupon.accrual_end_date())?;
        let accrual = convention
            .day_counter()
            .year_fraction(coupon.accrual_start_date(), coupon.accrual_end_date());
        Ok(InterestRate::<Recorded>::implied_rate(
            growth,
            convention.day_counter(),
            convention.compounding(),
            convention.frequency(),
            accrual,
        )?
        .rate())
    }
}

impl<I, T> HandleAccruedAmount<T, DCFState<'_>> for DiscountedCashflowPricer<I, T>
where
    T: LegsProvider<Recorded>,
{
    fn handle_accrued_amount(
        &self,
        _trade: &T,
        state: &mut DCFState<'_>,
        start: Date,
        end: Date,
    ) -> Result<f64> {
        let legs: Vec<Leg<f64>> = state.legs.iter().cloned().map(Into::into).collect();
        accrued_amount(&legs, state.get_market_data_reponse(), start, end)
    }
}

impl<I, T> HandleValue<T, DCFState<'_>> for DiscountedCashflowPricer<I, T>
where
    I: Instrument,
    T: LegsProvider<Recorded> + Trade<I>,
{
    #[allow(clippy::too_many_lines)]
    fn handle_value(&self, _trade: &T, state: &mut DCFState<'_>) -> Result<f64> {
        Recording::start();
        Recording::checkpoint();

        let mut pv = Recorded::new(0.0);

        // Put pillars on capture for sensitivity calculation
        state.register_pillars()?;
        Self::resolve_coupons(state, None)?;

        // Iterate through all legs
        for leg in state.legs {
            let leg_discount_index = self.select_discount_index(leg, state)?;

            let side = leg.side().sign();
            let fx = Self::conversion_factor(leg, &leg_discount_index, state)?;

            // Iterate through cashflows in this leg
            for cashflow in leg.cashflows() {
                // 1. Extract amount and payment date
                let (amount, payment_date) = match cashflow {
                    CashflowType::FixedRateCoupon(coupon) => {
                        (coupon.amount()?, coupon.payment_date())
                    }
                    CashflowType::FloatingRateCoupon(coupon) => {
                        (coupon.amount()?, coupon.payment_date())
                    }
                    CashflowType::Redemption(payment) | CashflowType::ConstantAmount(payment) => {
                        (Recorded::from(payment.amount()?), payment.payment_date())
                    }
                    CashflowType::Disbursement(payment) => {
                        (Recorded::from(-payment.amount()?), payment.payment_date())
                    }
                    CashflowType::OptionEmbeddedCoupon(_)
                    | CashflowType::OptionEmbeddedCashflow(_) => {
                        return Err(QSError::NotImplementedErr(format!(
                            "Option-embedded cashflow in leg {}",
                            leg.id()
                        )));
                    }
                };

                if payment_date < state.eval_date {
                    continue;
                }
                let df = state
                    .get_discount_curve_element(&leg_discount_index)?
                    .curve()
                    .discount_factor(payment_date)?;
                let cf_pv: Recorded = amount * fx * df;

                pv += cf_pv * side;
            }
        }

        state.value = Some(pv);

        Recording::stop();
        Ok(state
            .value
            .ok_or_else(|| QSError::ValueNotSetErr("PV value".into()))?
            .value())
    }
}

impl<I, T> HandleFairRate<T, DCFState<'_>> for DiscountedCashflowPricer<I, T>
where
    I: Instrument,
    T: LegsProvider<Recorded> + Trade<I>,
{
    fn handle_fair_rate(&self, trade: &T, state: &mut DCFState<'_>, target: usize) -> Result<f64> {
        let leg = state.legs.get(target).ok_or_else(|| {
            QSError::InvalidValueErr(format!(
                "Fair-rate leg {target} is out of range for {} legs (zero-based)",
                state.legs.len()
            ))
        })?;
        let value = match state.value {
            Some(value) => value.value(),
            None => self.handle_value(trade, state)?,
        };
        let index = self.select_discount_index(leg, state)?;
        let curve = state.get_discount_curve_element(&index)?.curve();
        let fx = Self::conversion_factor(leg, &index, state)?.value();
        let mut annuity = 0.0;
        let mut quote_pv = 0.0;
        let mut floating = None;
        for cashflow in leg.cashflows() {
            let (is_floating, notional, accrual, payment, quote) = match cashflow {
                CashflowType::FixedRateCoupon(coupon) => (
                    false,
                    coupon.notional(),
                    coupon
                        .rate()
                        .day_counter()
                        .year_fraction(coupon.accrual_start_date(), coupon.accrual_end_date()),
                    coupon.payment_date(),
                    coupon.rate().rate().value(),
                ),
                CashflowType::FloatingRateCoupon(coupon) => {
                    if coupon
                        .overnight_conventions()
                        .is_some_and(crate::instruments::rates::oisconventions::OvernightCouponConventions::compound_spread_daily)
                    {
                        return Err(QSError::InvalidValueErr("Fair spread does not support daily spread compounding on the selected leg".into()));
                    }
                    (
                        true,
                        coupon.notional(),
                        coupon
                            .day_counter()
                            .year_fraction(coupon.accrual_start_date(), coupon.accrual_end_date()),
                        coupon.payment_date(),
                        coupon.spread().value(),
                    )
                }
                _ => continue,
            };
            if payment < state.eval_date {
                continue;
            }
            if floating.is_some_and(|previous| previous != is_floating) {
                return Err(QSError::InvalidValueErr(
                    "Selected fair-rate leg mixes fixed and floating coupons".into(),
                ));
            }
            floating = Some(is_floating);
            let weight = notional
                * accrual
                * curve.discount_factor(payment)?.value()
                * fx
                * leg.side().sign();
            annuity += weight;
            quote_pv = quote.mul_add(weight, quote_pv);
        }
        if annuity.abs() < 1e-16 {
            return Err(QSError::InvalidValueErr(
                "Selected fair-rate leg has no identifiable coupon exposure".into(),
            ));
        }
        // Replacing the selected leg's coupon/spread by a common quote changes
        // total PV by quote * annuity - quote_pv. Principal and other legs stay fixed.
        Ok((quote_pv - value) / annuity)
    }
}

impl<I, T> Pricer for DiscountedCashflowPricer<I, T>
where
    I: Instrument,
    T: LegsProvider<Recorded> + Trade<I> + Send + Sync,
{
    type Item = T;
    type Policy = dyn DiscountPolicy;

    fn evaluate(
        &self,
        trade: &T,
        requests: &[Request],
        ctx: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        let _capture = RecordingScope::new();
        let supported: Vec<Request> = Request::distinct(requests)
            .copied()
            .filter(|request| {
                matches!(
                    request,
                    Request::Value
                        | Request::Sensitivities
                        | Request::Cashflows(_)
                        | Request::FairRate(_)
                        | Request::AccruedAmount(_, _)
                )
            })
            .collect();
        let requests = supported.as_slice();
        Request::validate(requests)?;
        if requests.is_empty() {
            return Ok(EvaluationResults::new(
                ctx.evaluation_date(),
                trade.instrument().identifier(),
            ));
        }
        let eval_date = ctx.evaluation_date();
        let identifier = trade.instrument().identifier();
        let accrual_only = if let [Request::AccruedAmount(start, end)] = requests {
            Some((*start, *end))
        } else {
            None
        };

        let mut md_request = self
            .market_data_request(trade)
            .ok_or_else(|| QSError::InvalidValueErr("Missing market data request".into()))?;

        let fixing_requests =
            Self::fixing_requests(trade, eval_date, ctx.anchor_fixings(), accrual_only)?;

        if !fixing_requests.is_empty() {
            md_request = md_request.with_fixings_request(fixing_requests);
        }

        let mut results = EvaluationResults::new(eval_date, identifier);
        let legs = valuation_legs(trade.legs());
        let mut state = DCFState {
            value: None,
            md_response: Some(
                ctx.handle_request(&md_request)?
                    .with_anchor_fixings(ctx.anchor_fixings()),
            ),
            legs: &legs,
            eval_date,
        };

        // Only price-dependent requests need a PV and its differentiation capture.
        let needs_value = requests.iter().any(|r| {
            matches!(
                r,
                Request::Value | Request::Sensitivities | Request::FairRate(_)
            )
        });
        let wants_price = requests.iter().any(|r| matches!(r, Request::Value));

        if needs_value {
            let price = self.handle_value(trade, &mut state)?;
            if wants_price {
                results = results.with_price(price);
            }
        } else {
            // Reporting-only requests still need the same valuation-local observations.
            Self::resolve_coupons(&state, accrual_only)?;
        }
        for request in requests {
            match request {
                Request::AccruedAmount(start, end) => {
                    results = results.with_accrued_amount(
                        self.handle_accrued_amount(trade, &mut state, *start, *end)?,
                    );
                }
                Request::Sensitivities => {
                    let sensitivities = self.handle_sensitivities(trade, &mut state)?;
                    results = results.with_sensitivities(sensitivities);
                }
                Request::Cashflows(from_evaluation_date) => {
                    let cashflows = <Self as HandleCashflows<T, DCFState<'_>>>::handle_cashflows(
                        self, trade, &mut state,
                    )?;
                    results = results.with_cashflows(
                        cashflows.with_payment_cutoff(from_evaluation_date.then_some(eval_date)),
                    );
                }
                Request::FairRate(target) => {
                    let fair_rate = self.handle_fair_rate(trade, &mut state, *target)?;
                    results = results.with_fair_rate(fair_rate);
                }
                _ => {}
            }
        }

        Ok(results)
    }

    fn market_data_request(&self, trade: &T) -> Option<MarketDataRequest> {
        let legs = trade.legs();
        let mut constructed_elements = Vec::new();
        let mut seen_indices = HashSet::new();

        // Always request forward / discount curves for each leg
        for leg in legs {
            if let Some(index) = leg.forward_index() {
                if seen_indices.insert(index.clone()) {
                    constructed_elements.push(ConstructedElementRequest::DiscountCurve {
                        market_index: index.clone(),
                    });
                }
            }
            if let Some(index) = Discountable::discount_index(leg) {
                if seen_indices.insert(index.clone()) {
                    constructed_elements.push(ConstructedElementRequest::DiscountCurve {
                        market_index: index,
                    });
                }
            }
        }

        // When a CSA discount policy is set, also request:
        //  1. The collateral currency's OIS discount curve(s) per leg
        //  2. Exchange rates (via FxRequest) for forward FX computation
        let mut fx_requests: Vec<_> = legs
            .iter()
            .map(|leg| FxRequest::single(leg.currency()))
            .collect();
        if let Some(policy) = &self.discount_policy {
            for leg in legs {
                if let Ok(csa_index) = policy.accept(leg) {
                    if let MarketIndex::Collateral(_, coll_ccy) = &csa_index {
                        fx_requests.push(FxRequest::pair(leg.currency(), *coll_ccy));
                    }
                    if seen_indices.insert(csa_index.clone()) {
                        constructed_elements.push(ConstructedElementRequest::DiscountCurve {
                            market_index: csa_index,
                        });
                    }
                }
            }
        }

        let mut request =
            MarketDataRequest::default().with_constructed_elements_request(constructed_elements);
        if !fx_requests.is_empty() {
            request = request.with_fx_request(fx_requests);
        }
        Some(request)
    }

    fn set_discount_policy(&mut self, policy: Box<Self::Policy>) {
        self.discount_policy = Some(policy);
    }

    fn discount_policy(&self) -> Option<&Self::Policy> {
        self.discount_policy.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        core::{
            collateral::SingleCurveCSADiscountPolicy,
            elements::curveelement::DiscountCurveElement,
            makeinstrument::MakeInstrument,
            marketdatahandling::{
                constructedelementstore::ConstructedElementStore,
                marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            },
            pricer::Pricer,
            request::Request,
            trade::Side,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::{
            fixedincome::{
                fixedratedeposit::{FixedRateDeposit, FixedRateDepositTrade},
                makefixedratedeposit::MakeFixedRateDeposit,
            },
            rates::{
                fixfloatcrosscurrencyswap::{
                    FixFloatCrossCurrencySwap, FixFloatCrossCurrencySwapTrade,
                },
                makefixfloatcrosscurrencyswap::MakeFixFloatCrossCurrencySwap,
                makeswap::MakeSwap,
                swap::{Swap, SwapTrade},
            },
        },
        prelude::CashflowKind,
        quotes::fxstore::FxStore,
        rates::{
            compounding::Compounding, interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
    };
    use std::{cell::RefCell, collections::HashMap, rc::Rc};

    #[test]
    fn test_fixed_rate_deposit_pricing_with_discounting_pricer() {
        struct TestMarketDataProvider {
            evaluation_date: Date,
            market_data: MarketData,
        }

        impl MarketDataProvider for TestMarketDataProvider {
            /// Returns the prepared market data used by this test provider.
            fn handle_request(
                &self,
                _request: &MarketDataRequest,
            ) -> crate::utils::errors::Result<MarketData> {
                Ok(MarketData::new(
                    self.market_data.fixings().clone(),
                    self.market_data.constructed_elements().clone(),
                ))
            }

            /// Returns the reference date of the test market.
            fn evaluation_date(&self) -> Date {
                self.evaluation_date
            }
        }

        // --- Parameters ---
        let trade_date = Date::new(2024, 1, 1);
        let maturity_date = Date::new(2024, 7, 1);
        let notional = 100_000.0;
        let deposit_rate = 0.05;
        let discount_rate = 0.03;

        let rate_definition = RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Annual,
        );

        // --- 1. Build the deposit trade ---
        let deposit = MakeFixedRateDeposit::<Recorded>::default()
            .with_identifier("TEST_DEPOSIT".to_string())
            .with_start_date(trade_date)
            .with_maturity_date(maturity_date)
            .with_notional(notional)
            .with_rate(deposit_rate)
            .with_rate_definition(rate_definition)
            .with_currency(Currency::USD)
            .with_side(Side::LongReceive)
            .with_discount_index(Some(MarketIndex::SOFR))
            .build()
            .expect("Failed to build deposit");
        let trade = FixedRateDepositTrade::new(deposit, trade_date, notional, Side::LongReceive);

        // --- 2. Set up market data: flat 3% discount curve ---
        let discount_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(discount_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("SOFR_flat".to_string());

        let mut constructed_elements = ConstructedElementStore::default();
        constructed_elements.discount_curves_mut().insert(
            MarketIndex::SOFR,
            DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(discount_curve))),
        );
        let market_data = MarketData::new(HashMap::new(), constructed_elements);

        let provider = TestMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        // --- 3. Price using the Pricer trait ---
        let pricer = DiscountedCashflowPricer::<
            FixedRateDeposit<Recorded>,
            FixedRateDepositTrade<Recorded>,
        >::new();
        let results = pricer
            .evaluate(&trade, &[Request::Value, Request::Sensitivities], &provider)
            .expect("Pricing failed");

        // --- 4. Verify PV ---
        // The deposit leg has:
        //   - Disbursement(100k) at start_date (initial funding)
        //   - FixedRateCoupon at maturity (interest accrued)
        //   - Redemption(100k) at maturity (principal repayment)
        // All cashflows are discounted and summed.
        let pv = results.price().expect("Missing price in results");
        assert!(pv > 0.0, "PV should be positive, got {pv}");
        println!("Deposit PV = {pv:.4}");

        // --- 5. Verify sensitivities ---
        let sensitivities = results
            .sensitivities()
            .expect("Missing sensitivities in results");

        let keys = sensitivities.instrument_keys();
        let exposures = sensitivities.exposure();

        // With a flat curve, there should be exactly one pillar
        assert!(!keys.is_empty(), "Sensitivities should have pillar keys");
        assert_eq!(keys.len(), 1, "Expected 1 pillar, got {}", keys.len());
        assert_eq!(keys[0], "SOFR_flat", "Pillar label should be SOFR_flat");

        // Exposure should be negative (higher rate -> lower PV)
        assert!(
            exposures[0] < 0.0,
            "dPV/dr should be negative, got {}",
            exposures[0]
        );
        println!("Sensitivity to {}: {:.4}", keys[0], exposures[0]);
    }

    #[test]
    fn ois_context_prices_historical_and_future_observations() {
        use crate::prelude::{
            CurveConfiguration, FixingStore, Interpolator, MakeOvernightIndexSwap,
            OvernightIndexSwap, OvernightIndexSwapTrade, Period, PricingContext, Quote,
            QuoteLevels, QuoteStore, TimeUnit,
        };

        let reference = Date::new(2026, 1, 5);
        let mut store = QuoteStore::new(reference);
        let maturity = reference + Period::new(1, TimeUnit::Years);
        let deposit_rate =
            (0.04_f64.exp() - 1.0) / DayCounter::Actual360.year_fraction(reference, maturity);
        store.add_quote(Quote::new(
            "FixedRateDeposit_USD_SOFR_1Y".parse().unwrap(),
            QuoteLevels::with_mid(deposit_rate),
        ));
        let config = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual365,
            Interpolator::LogLinear,
            true,
            vec!["FixedRateDeposit_USD_SOFR_1Y".into()],
        );
        let mut fixings = FixingStore::default();
        fixings.add_fixing(&MarketIndex::SOFR, Date::new(2026, 1, 2), 0.03);
        let mut context = PricingContext::new()
            .with_quote_store(store)
            .with_curve_configurations(vec![config])
            .with_fixing_store(fixings);
        context.initialize().unwrap();
        let start = Date::new(2026, 1, 2);
        let end = Date::new(2026, 1, 7);
        let instrument = MakeOvernightIndexSwap::<Recorded>::new(
            MarketIndex::SOFR,
            reference,
            Period::new(1, TimeUnit::Years),
            0.0,
        )
        .with_start_date(start)
        .with_maturity_date(end)
        .build()
        .unwrap();
        let payment = instrument.floating_leg().last_payment_date();
        let trade = OvernightIndexSwapTrade::new(instrument, reference, 1.0, Side::LongReceive);
        let pricer = DiscountedCashflowPricer::<
            OvernightIndexSwap<Recorded>,
            OvernightIndexSwapTrade<Recorded>,
        >::new();
        let results = pricer
            .evaluate(&trade, &[Request::Value, Request::FairRate(0)], &context)
            .unwrap();
        let discount = |date| (-0.04 * DayCounter::Actual365.year_fraction(reference, date)).exp();
        let growth = (1.0 + 0.03 * 3.0 / 360.0) / discount(end) - 1.0;
        assert!((results.price().unwrap() + growth * discount(payment)).abs() < 1e-12);
        assert!((results.fair_rate().unwrap() - growth / (5.0 / 360.0)).abs() < 1e-12);
    }

    #[test]
    fn test_vanilla_swap_cashflows() -> Result<()> {
        let start_date = Date::new(2024, 1, 1);
        let maturity_date = Date::new(2025, 1, 1);
        let notional = 1_000_000.0;

        let rate_definition = RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Annual,
        );

        let swap = MakeSwap::<Recorded>::default()
            .with_identifier("VANILLA_SWAP_CF_TEST".to_string())
            .with_start_date(start_date)
            .with_maturity_date(maturity_date)
            .with_fixed_rate(0.03)
            .with_notional(notional)
            .with_rate_definition(rate_definition)
            .with_currency(Currency::USD)
            .with_market_index(MarketIndex::SOFR)
            .with_side(Side::LongReceive)
            .with_fixed_leg_frequency(Frequency::Semiannual)
            .with_floating_leg_frequency(Frequency::Quarterly)
            .build()
            .expect("Failed to build vanilla swap");

        let trade = SwapTrade::new(swap, start_date, notional, Side::LongReceive);

        struct VanillaSwapMarketDataProvider {
            evaluation_date: Date,
            market_data: MarketData,
        }

        impl MarketDataProvider for VanillaSwapMarketDataProvider {
            /// Returns the prepared market data used by this test provider.
            fn handle_request(&self, _request: &MarketDataRequest) -> Result<MarketData> {
                Ok(MarketData::new(
                    self.market_data.fixings().clone(),
                    self.market_data.constructed_elements().clone(),
                ))
            }

            /// Returns the reference date of the test market.
            fn evaluation_date(&self) -> Date {
                self.evaluation_date
            }
        }

        let discount_curve = FlatForwardTermStructure::new(
            start_date,
            Recorded::from(0.031),
            RateDefinition::default(),
        )
        .with_pillar_label("SOFR_flat".to_string());

        let mut constructed_elements = ConstructedElementStore::default();
        constructed_elements.discount_curves_mut().insert(
            MarketIndex::SOFR,
            DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(discount_curve))),
        );
        let market_data = MarketData::new(HashMap::new(), constructed_elements);
        let provider = VanillaSwapMarketDataProvider {
            evaluation_date: start_date,
            market_data,
        };

        let pricer = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new();
        let results = pricer.evaluate(
            &trade,
            &[Request::Cashflows(true), Request::Value],
            &provider,
        )?;

        let cashflows = results
            .cashflows()
            .expect("Missing cashflows in evaluation results");

        let payment_dates = cashflows.payment_dates();
        let cashflow_types = cashflows.cashflow_types();
        let amounts = cashflows.amounts();
        let fixings = cashflows.fixing();
        let accrual_periods = cashflows.accrual_periods();
        let currencies = cashflows.currencies();
        let floorlet_strikes = cashflows.floorlet_strikes();
        let caplet_strikes = cashflows.caplet_strikes();

        let curve = provider
            .market_data
            .constructed_elements()
            .discount_curve(&MarketIndex::SOFR)
            .ok_or_else(|| QSError::NotFoundErr("Missing discount curve".into()))?
            .curve();
        let mut reported_pv = 0.0;
        for i in 0..amounts.len() {
            let receipt = (cashflows.leg_indices()[i] == 0)
                != (matches!(cashflow_types[i], CashflowKind::Disbursement));
            assert_eq!(amounts[i] > 0.0, receipt);
            reported_pv = amounts[i].mul_add(
                curve.discount_factor(payment_dates[i])?.value(),
                reported_pv,
            );
        }
        let price = results
            .price()
            .ok_or_else(|| QSError::ValueNotSetErr("Missing PV".into()))?;
        assert!((reported_pv - price).abs() < 1e-8);

        println!("Vanilla swap cashflows table (from EvaluationResults.cashflows):");
        println!(
            "| {:<4} | {:<20} | {:<10} | {:<14} | {:<12} | {:<12} | {:<10} | {:<14} |",
            "row", "type", "payment", "amount", "fixing", "accrual", "currency", "floor/cap"
        );
        println!("{}", "-".repeat(118));

        let mut fixed_coupon_count = 0usize;
        let mut floating_coupon_count = 0usize;
        let mut option_embedded_count = 0usize;
        let mut missing_floating_fixing_count = 0usize;

        for i in 0..payment_dates.len() {
            let ctype = &cashflow_types[i];
            if matches!(ctype, CashflowKind::FixedRateCoupon) {
                fixed_coupon_count += 1;
            } else if matches!(ctype, CashflowKind::FloatingRateCoupon) {
                floating_coupon_count += 1;
                if fixings[i].is_none() {
                    missing_floating_fixing_count += 1;
                }
            } else if matches!(ctype, CashflowKind::OptionEmbeddedCoupon) {
                option_embedded_count += 1;
            }

            let fixing_str = fixings[i]
                .map(|v| format!("{v:.8}"))
                .unwrap_or_else(|| "-".to_string());
            let floor_cap = format!(
                "{}/{}",
                floorlet_strikes[i]
                    .map(|v| format!("{v:.6}"))
                    .unwrap_or_else(|| "-".to_string()),
                caplet_strikes[i]
                    .map(|v| format!("{v:.6}"))
                    .unwrap_or_else(|| "-".to_string())
            );

            println!(
                "| {:<4} | {:<20} | {:<10} | {:<14.8} | {:<12} | {:<12.8} | {:<10} | {:<14} |",
                i,
                ctype,
                payment_dates[i],
                amounts[i],
                fixing_str,
                accrual_periods[i],
                currencies[i],
                floor_cap
            );
        }

        assert!(
            fixed_coupon_count > 0,
            "Expected fixed coupons in cashflows table"
        );
        assert!(
            floating_coupon_count > 0,
            "Expected floating coupons in cashflows table"
        );
        assert_eq!(
            missing_floating_fixing_count, 0,
            "Floating coupon fixings should be resolved by pricer before building cashflows table"
        );
        assert_eq!(
            option_embedded_count, 0,
            "Vanilla swap should not contain option-embedded coupons"
        );
        Ok(())
    }

    #[test]
    fn test_csa_discounting_with_fx_conversion() {
        // Cross-currency swap (EUR fixed vs USD floating) with EUR CSA collateral.
        //
        // Under CSA:
        //   - EUR leg (collateral currency): discounted with DF_ESTR directly
        //   - USD leg (foreign currency):
        //       FX_fwd(t) = FX_spot × DF_SOFR(t) / DF_ESTR(t)
        //       PV_EUR    = CF_USD(t) × FX_fwd(t) × DF_ESTR(t)
        //                 = CF_USD(t) × FX_spot × DF_SOFR(t)
        //
        // Sensitivities: ESTR (from EUR leg), SOFR (from USD leg), FX spot (from USD leg).

        struct CsaMarketDataProvider {
            evaluation_date: Date,
            market_data: MarketData,
        }

        impl MarketDataProvider for CsaMarketDataProvider {
            /// Returns the prepared market data used by this test provider.
            fn handle_request(&self, _request: &MarketDataRequest) -> Result<MarketData> {
                let mut md = MarketData::new(
                    self.market_data.fixings().clone(),
                    self.market_data.constructed_elements().clone(),
                );
                if let Some(store) = self.market_data.fx_store() {
                    md = md.with_fx_store(store.clone());
                }
                Ok(md)
            }

            /// Returns the reference date of the test market.
            fn evaluation_date(&self) -> Date {
                self.evaluation_date
            }
        }

        // --- Parameters ---
        let trade_date = Date::new(2024, 1, 1);
        let maturity_date = Date::new(2025, 1, 1); // 1Y swap
        let eur_notional = 100_000.0;
        let usd_notional = 108_700.0; // ~1/0.92
        let fixed_rate = 0.025; // 2.5% EUR fixed
        let sofr_rate = 0.03; // SOFR (USD leg curve)
        let estr_rate = 0.02; // ESTR (CSA collateral / EUR OIS)
        let fx_usd_eur = 0.92; // 1 USD = 0.92 EUR

        let estr_index = MarketIndex::Other("ESTR".to_string());

        let rate_definition = RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Annual,
        );

        // --- 1. Build the cross-currency swap ---
        // Domestic = EUR (fixed, receive), Foreign = USD (floating SOFR, pay)
        let xccy_swap = MakeFixFloatCrossCurrencySwap::<Recorded>::default()
            .with_identifier("XCCY_EUR_USD".to_string())
            .with_start_date(trade_date)
            .with_maturity_date(maturity_date)
            .with_domestic_notional(eur_notional)
            .with_foreign_notional(usd_notional)
            .with_fixed_rate(fixed_rate)
            .with_spread(0.01) // 100 bps spread breaks par on USD floating leg
            .with_rate_definition(rate_definition)
            .with_domestic_currency(Currency::EUR)
            .with_foreign_currency(Currency::USD)
            .with_floating_index(MarketIndex::SOFR)
            .with_side(Side::LongReceive) // receive EUR fixed, pay USD floating
            .with_domestic_leg_frequency(Frequency::Semiannual)
            .with_foreign_leg_frequency(Frequency::Quarterly)
            .build()
            .expect("Failed to build cross-currency swap");

        let trade = FixFloatCrossCurrencySwapTrade::new(
            xccy_swap,
            trade_date,
            eur_notional,
            usd_notional,
            Side::LongReceive,
        );

        // --- 2. Set up market data ---
        // SOFR curve (USD floating leg projection + forward FX)
        let sofr_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(sofr_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("SOFR_flat".to_string());

        // ESTR curve (EUR leg discount + CSA collateral OIS)
        let estr_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(estr_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("ESTR_flat".to_string());

        // Collateral curve for USD cashflows under EUR CSA (same underlying rate as ESTR)
        let collateral_usd_eur_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(estr_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("ESTR_flat".to_string());

        let mut constructed_elements = ConstructedElementStore::default();
        constructed_elements.discount_curves_mut().insert(
            MarketIndex::SOFR,
            DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(sofr_curve))),
        );
        constructed_elements.discount_curves_mut().insert(
            estr_index.clone(),
            DiscountCurveElement::new(estr_index.clone(), Rc::new(RefCell::new(estr_curve))),
        );
        constructed_elements.discount_curves_mut().insert(
            MarketIndex::Collateral(Currency::USD, Currency::EUR),
            DiscountCurveElement::new(
                MarketIndex::Collateral(Currency::USD, Currency::EUR),
                Rc::new(RefCell::new(collateral_usd_eur_curve)),
            ),
        );

        // FX spot rate
        let mut fx_store = FxStore::new();
        fx_store.add_fx_rate(Currency::USD, Currency::EUR, Recorded::from(fx_usd_eur));

        let market_data =
            MarketData::new(HashMap::new(), constructed_elements).with_fx_store(fx_store);

        let provider = CsaMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        // --- 3. Price with CSA ---
        let mut pricer = DiscountedCashflowPricer::<
            FixFloatCrossCurrencySwap<Recorded>,
            FixFloatCrossCurrencySwapTrade<Recorded>,
        >::new();
        pricer.set_discount_policy(Box::new(SingleCurveCSADiscountPolicy::new(
            estr_index.clone(),
            Currency::EUR,
        )));
        let results = pricer
            .evaluate(&trade, &[Request::Value, Request::Sensitivities], &provider)
            .expect("Pricing with CSA failed");
        let pv = results.price().expect("Missing CSA price");
        println!("PV with CSA = {pv:.4}");

        // --- 4. Verify sensitivities ---
        let sensitivities = results
            .sensitivities()
            .expect("Missing sensitivities in CSA results");
        let keys = sensitivities.instrument_keys();
        let exposures = sensitivities.exposure();
        println!("Sensitivities: {:?}", sensitivities);

        // ESTR: non-zero (EUR leg is discounted directly with ESTR)
        assert!(
            keys.iter().any(|k| k == "ESTR_flat"),
            "Should have ESTR sensitivity, got {keys:?}"
        );
        let estr_idx = keys.iter().position(|k| k == "ESTR_flat").unwrap();
        assert!(
            exposures[estr_idx].abs() > 1e-6,
            "ESTR sensitivity must be non-zero (EUR leg), got {}",
            exposures[estr_idx]
        );

        // SOFR: non-zero (USD leg forward projection + forward FX)
        assert!(
            keys.iter().any(|k| k == "SOFR_flat"),
            "Should have SOFR sensitivity, got {keys:?}"
        );
        let sofr_idx = keys.iter().position(|k| k == "SOFR_flat").unwrap();
        assert!(
            exposures[sofr_idx].abs() > 1e-6,
            "SOFR sensitivity must be non-zero (USD leg), got {}",
            exposures[sofr_idx]
        );

        // FX spot: non-zero (USD leg FX conversion)
        assert!(
            keys.iter().any(|k| k == "USD/EUR"),
            "Should have FX USD/EUR sensitivity, got {keys:?}"
        );
        let fx_idx = keys.iter().position(|k| k == "USD/EUR").unwrap();
        assert!(
            exposures[fx_idx].abs() > 1e-6,
            "FX sensitivity must be non-zero (USD leg), got {}",
            exposures[fx_idx]
        );
    }

    #[test]
    fn test_fair_rate_vanilla_swap() {
        // The fair rate of a vanilla swap on a flat curve should approximately
        // equal the flat forward rate (small day-count mismatch is expected).
        // Re-pricing the swap at the fair rate should give ~zero NPV.

        struct FairRateMarketDataProvider {
            evaluation_date: Date,
            market_data: MarketData,
        }

        impl MarketDataProvider for FairRateMarketDataProvider {
            /// Returns the prepared market data used by this test provider.
            fn handle_request(&self, _request: &MarketDataRequest) -> Result<MarketData> {
                Ok(MarketData::new(
                    self.market_data.fixings().clone(),
                    self.market_data.constructed_elements().clone(),
                ))
            }

            /// Returns the reference date of the test market.
            fn evaluation_date(&self) -> Date {
                self.evaluation_date
            }
        }

        let start_date = Date::new(2024, 1, 1);
        let maturity_date = Date::new(2026, 1, 1); // 2Y swap
        let notional = 1_000_000.0;
        let flat_rate = 0.04;

        let rate_definition = RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Annual,
        );

        // Build swap with an arbitrary fixed rate (not at par).
        let swap = MakeSwap::<Recorded>::default()
            .with_identifier("FAIR_RATE_TEST".to_string())
            .with_start_date(start_date)
            .with_maturity_date(maturity_date)
            .with_fixed_rate(0.03) // intentionally off-market
            .with_notional(notional)
            .with_rate_definition(rate_definition)
            .with_currency(Currency::USD)
            .with_market_index(MarketIndex::SOFR)
            .with_side(Side::LongReceive)
            .with_fixed_leg_frequency(Frequency::Semiannual)
            .with_floating_leg_frequency(Frequency::Quarterly)
            .build()
            .expect("Failed to build swap");

        let trade = SwapTrade::new(swap, start_date, notional, Side::LongReceive);

        // Flat 4% SOFR curve.
        let discount_curve = FlatForwardTermStructure::new(
            start_date,
            Recorded::from(flat_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("SOFR_flat".to_string());

        let mut constructed_elements = ConstructedElementStore::default();
        constructed_elements.discount_curves_mut().insert(
            MarketIndex::SOFR,
            DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(discount_curve))),
        );
        let market_data = MarketData::new(HashMap::new(), constructed_elements);
        let provider = FairRateMarketDataProvider {
            evaluation_date: start_date,
            market_data,
        };

        // Evaluate fair rate.
        let pricer = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new();
        let results = pricer
            .evaluate(&trade, &[Request::FairRate(0)], &provider)
            .expect("Fair rate evaluation failed");

        let fair_rate = results.fair_rate().expect("Missing fair rate in results");

        // Fair rate should be close to the flat forward rate.
        assert!(
            (fair_rate - flat_rate).abs() < 0.005,
            "Fair rate {fair_rate:.6} should be near flat rate {flat_rate}"
        );
        println!("Fair rate = {fair_rate:.8}, flat rate = {flat_rate}");

        // Re-price the swap at the fair rate: NPV should be ~0.
        let swap_at_par = MakeSwap::<Recorded>::default()
            .with_identifier("FAIR_RATE_REPRICE".to_string())
            .with_start_date(start_date)
            .with_maturity_date(maturity_date)
            .with_fixed_rate(fair_rate)
            .with_notional(notional)
            .with_rate_definition(rate_definition)
            .with_currency(Currency::USD)
            .with_market_index(MarketIndex::SOFR)
            .with_side(Side::LongReceive)
            .with_fixed_leg_frequency(Frequency::Semiannual)
            .with_floating_leg_frequency(Frequency::Quarterly)
            .build()
            .expect("Failed to build par swap");

        let par_trade = SwapTrade::new(swap_at_par, start_date, notional, Side::LongReceive);

        // Rebuild market data (capture state is consumed by previous eval).
        let discount_curve2 = FlatForwardTermStructure::new(
            start_date,
            Recorded::from(flat_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("SOFR_flat".to_string());

        let mut constructed_elements2 = ConstructedElementStore::default();
        constructed_elements2.discount_curves_mut().insert(
            MarketIndex::SOFR,
            DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(discount_curve2))),
        );
        let market_data2 = MarketData::new(HashMap::new(), constructed_elements2);
        let provider2 = FairRateMarketDataProvider {
            evaluation_date: start_date,
            market_data: market_data2,
        };

        let results2 = pricer
            .evaluate(&par_trade, &[Request::Value], &provider2)
            .expect("Re-pricing at fair rate failed");

        let pv_at_par = results2.price().expect("Missing price");
        assert!(
            pv_at_par.abs() < 1.0,
            "PV at fair rate should be near zero, got {pv_at_par:.4}"
        );
        println!("PV at fair rate = {pv_at_par:.8}");
    }

    #[test]
    fn test_fair_rate_clp_swap_with_usd_csa() {
        // CLP ICP swap with USD CSA collateral.
        // The fixed leg (CLP) is discounted via Collateral(CLP, USD), and
        // floating leg forwards are projected from ICP.  The fair rate
        // should still be close to the flat ICP rate and re-pricing at par
        // should produce ~zero NPV.

        struct CsaFairRateProvider {
            evaluation_date: Date,
            market_data: MarketData,
        }

        impl MarketDataProvider for CsaFairRateProvider {
            /// Returns the prepared market data used by this test provider.
            fn handle_request(&self, _request: &MarketDataRequest) -> Result<MarketData> {
                let mut md = MarketData::new(
                    self.market_data.fixings().clone(),
                    self.market_data.constructed_elements().clone(),
                );
                if let Some(store) = self.market_data.fx_store() {
                    md = md.with_fx_store(store.clone());
                }
                Ok(md)
            }

            /// Returns the reference date of the test market.
            fn evaluation_date(&self) -> Date {
                self.evaluation_date
            }
        }

        let start_date = Date::new(2024, 1, 1);
        let maturity_date = Date::new(2026, 1, 1); // 2Y
        let notional = 1_000_000_000.0; // 1bn CLP
        let icp_rate = 0.06;
        let collateral_rate = 0.05; // USD-collateralised CLP discount
        let fx_clp_usd = 0.001; // 1 CLP = 0.001 USD (i.e. 1000 CLP/USD)

        let rate_definition = RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Annual,
        );

        // Build CLP ICP swap with an off-market fixed rate.
        let swap = MakeSwap::<Recorded>::default()
            .with_identifier("CLP_ICP_FAIR_RATE".to_string())
            .with_start_date(start_date)
            .with_maturity_date(maturity_date)
            .with_fixed_rate(0.04) // intentionally off-market
            .with_notional(notional)
            .with_rate_definition(rate_definition)
            .with_currency(Currency::CLP)
            .with_market_index(MarketIndex::ICP)
            .with_side(Side::LongReceive)
            .with_fixed_leg_frequency(Frequency::Semiannual)
            .with_floating_leg_frequency(Frequency::Semiannual)
            .build()
            .expect("Failed to build CLP swap");

        let trade = SwapTrade::new(swap, start_date, notional, Side::LongReceive);

        // ICP curve (CLP forward projection).
        let icp_curve = FlatForwardTermStructure::new(
            start_date,
            Recorded::from(icp_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("ICP_flat".to_string());

        // Collateral(CLP, USD): CLP discount under USD CSA.
        let collateral_curve = FlatForwardTermStructure::new(
            start_date,
            Recorded::from(collateral_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("Collateral_CLP_USD_flat".to_string());

        let mut constructed_elements = ConstructedElementStore::default();
        constructed_elements.discount_curves_mut().insert(
            MarketIndex::ICP,
            DiscountCurveElement::new(MarketIndex::ICP, Rc::new(RefCell::new(icp_curve))),
        );
        constructed_elements.discount_curves_mut().insert(
            MarketIndex::Collateral(Currency::CLP, Currency::USD),
            DiscountCurveElement::new(
                MarketIndex::Collateral(Currency::CLP, Currency::USD),
                Rc::new(RefCell::new(collateral_curve)),
            ),
        );

        let mut fx_store = FxStore::new();
        fx_store.add_fx_rate(Currency::CLP, Currency::USD, Recorded::from(fx_clp_usd));

        let market_data =
            MarketData::new(HashMap::new(), constructed_elements).with_fx_store(fx_store);
        let provider = CsaFairRateProvider {
            evaluation_date: start_date,
            market_data,
        };

        // Evaluate fair rate with USD CSA policy.
        let mut pricer = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new();
        pricer.set_discount_policy(Box::new(SingleCurveCSADiscountPolicy::new(
            MarketIndex::SOFR,
            Currency::USD,
        )));
        let results = pricer
            .evaluate(&trade, &[Request::FairRate(0)], &provider)
            .expect("CLP fair rate evaluation failed");

        let fair_rate = results.fair_rate().expect("Missing fair rate");
        println!(
            "CLP fair rate (USD CSA) = {fair_rate:.8}, ICP flat = {icp_rate}, collateral flat = {collateral_rate}"
        );

        // Fair rate should differ from the ICP flat rate because discounting
        // uses a different curve (collateral), but should still be reasonable.
        assert!(
            fair_rate > 0.0 && fair_rate < 0.15,
            "Fair rate {fair_rate:.6} should be positive and reasonable"
        );

        // Re-price at the fair rate: NPV should be ~zero.
        let swap_at_par = MakeSwap::<Recorded>::default()
            .with_identifier("CLP_ICP_REPRICE".to_string())
            .with_start_date(start_date)
            .with_maturity_date(maturity_date)
            .with_fixed_rate(fair_rate)
            .with_notional(notional)
            .with_rate_definition(rate_definition)
            .with_currency(Currency::CLP)
            .with_market_index(MarketIndex::ICP)
            .with_side(Side::LongReceive)
            .with_fixed_leg_frequency(Frequency::Semiannual)
            .with_floating_leg_frequency(Frequency::Semiannual)
            .build()
            .expect("Failed to build CLP par swap");

        let par_trade = SwapTrade::new(swap_at_par, start_date, notional, Side::LongReceive);

        // Rebuild market data.
        let icp_curve2 = FlatForwardTermStructure::new(
            start_date,
            Recorded::from(icp_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("ICP_flat".to_string());

        let collateral_curve2 = FlatForwardTermStructure::new(
            start_date,
            Recorded::from(collateral_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("Collateral_CLP_USD_flat".to_string());

        let mut constructed_elements2 = ConstructedElementStore::default();
        constructed_elements2.discount_curves_mut().insert(
            MarketIndex::ICP,
            DiscountCurveElement::new(MarketIndex::ICP, Rc::new(RefCell::new(icp_curve2))),
        );
        constructed_elements2.discount_curves_mut().insert(
            MarketIndex::Collateral(Currency::CLP, Currency::USD),
            DiscountCurveElement::new(
                MarketIndex::Collateral(Currency::CLP, Currency::USD),
                Rc::new(RefCell::new(collateral_curve2)),
            ),
        );

        let mut fx_store2 = FxStore::new();
        fx_store2.add_fx_rate(Currency::CLP, Currency::USD, Recorded::from(fx_clp_usd));

        let market_data2 =
            MarketData::new(HashMap::new(), constructed_elements2).with_fx_store(fx_store2);
        let provider2 = CsaFairRateProvider {
            evaluation_date: start_date,
            market_data: market_data2,
        };

        let results2 = pricer
            .evaluate(&par_trade, &[Request::Value], &provider2)
            .expect("Re-pricing CLP swap at fair rate failed");

        let pv_at_par = results2.price().expect("Missing price");
        assert!(
            pv_at_par.abs() < 1.0,
            "PV at fair rate should be near zero, got {pv_at_par:.4}"
        );
        println!("CLP PV at fair rate = {pv_at_par:.8}");
    }
}

#[cfg(test)]
mod reporting_tests {
    use crate::{
        core::{
            evaluator::Evaluator, marketdatahandling::fxrequest::FxRequest, pricer::ErasedPricer,
        },
        prelude::*,
        utils::errors::{QSError, Result},
    };
    use std::{any::TypeId, cell::RefCell, collections::HashMap, rc::Rc};

    /// Builds an ESTR deposit market with the selected base currency and original FX observations.
    fn context(base: Currency, fx: FxStore) -> PricingContext {
        let date = Date::new(2026, 2, 24);
        let curve = FlatForwardTermStructure::new(
            date,
            Recorded::new(0.03),
            RateDefinition::new(
                DayCounter::Actual365,
                Compounding::Continuous,
                Frequency::Annual,
            ),
        )
        .with_pillar_label("ESTR_ZERO".into());
        let mut elements = ConstructedElementStore::default();
        elements.discount_curves_mut().insert(
            MarketIndex::ESTR,
            DiscountCurveElement::new(MarketIndex::ESTR, Rc::new(RefCell::new(curve))),
        );
        PricingContext::new()
            .with_quote_store(QuoteStore::new(date))
            .with_base_currency(base)
            .with_constructed_elements(elements)
            .with_fx_store(fx)
    }

    /// Builds a fixed EUR deposit with contract terms detached from any previous AD capture.
    fn trade() -> Result<FixedRateDepositTrade<Recorded>> {
        dated_trade(
            Date::new(2026, 2, 24),
            Date::new(2027, 2, 24),
            Side::LongReceive,
        )
    }

    /// Builds a signed deposit with explicit contractual dates and Actual365 simple interest.
    fn dated_trade(
        start: Date,
        maturity: Date,
        side: Side,
    ) -> Result<FixedRateDepositTrade<Recorded>> {
        Recording::stop();
        let deposit = MakeFixedRateDeposit::<Recorded>::default()
            .with_identifier("EUR-DEPOSIT".into())
            .with_start_date(start)
            .with_maturity_date(maturity)
            .with_notional(100_000.0)
            .with_rate(0.04)
            .with_side(side)
            .with_currency(Currency::EUR)
            .with_discount_index(Some(MarketIndex::ESTR))
            .with_rate_definition(RateDefinition::new(
                DayCounter::Actual365,
                Compounding::Simple,
                Frequency::Annual,
            ))
            .build()?;
        Ok(FixedRateDepositTrade::new(deposit, start, 100_000.0, side))
    }

    /// Builds a deposit pricer that uses the instrument discount curve.
    fn pricer(
    ) -> DiscountedCashflowPricer<FixedRateDeposit<Recorded>, FixedRateDepositTrade<Recorded>> {
        let mut pricer = DiscountedCashflowPricer::new();
        pricer.set_discount_policy(Box::new(FixedIncomeDiscountPolicy::new(true)));
        pricer
    }

    /// Finds the raw exposure associated with a required sensitivity label.
    fn sensitivity(result: &EvaluationResults, label: &str) -> Result<f64> {
        let risk = result
            .sensitivities()
            .ok_or_else(|| QSError::ValueNotSetErr("Risk".into()))?;
        risk.instrument_keys()
            .iter()
            .zip(risk.exposure())
            .find_map(|(key, value)| (key == label).then_some(*value))
            .ok_or_else(|| QSError::ValueNotSetErr(label.into()))
    }

    #[test]
    fn fee_and_unsupported_payoff_have_consistent_value_and_report_semantics() -> Result<()> {
        use crate::instruments::cashflows::{
            optionembeddedcashflow::OptionEmbeddedCashflow, payoffops::PayoffOps,
        };
        let market = context(Currency::EUR, FxStore::new());
        let today = market.evaluation_date();
        let maturity = Date::new(2027, 2, 24);
        let make_trade = |payment, linear| {
            let leg = Leg::new(
                0,
                vec![payment],
                Currency::EUR,
                Some(MarketIndex::ESTR),
                None,
                None,
                None,
                Side::PayShort,
                linear,
                AssetClass::FixedIncome,
                today,
                maturity,
            );
            let instrument = FixedRateDeposit::new(
                "deposit-fee".into(),
                1.0,
                leg,
                Some(MarketIndex::ESTR),
                today,
                maturity,
                Currency::EUR,
            );
            FixedRateDepositTrade::new(instrument, today, 1.0, Side::PayShort)
        };
        let fee = make_trade(
            CashflowType::ConstantAmount(SimpleCashflow::new(25.0, maturity)),
            true,
        );
        let requests = [
            Request::Value,
            Request::Cashflows(false),
            Request::Sensitivities,
        ];
        let result = pricer().evaluate(&fee, &requests, &market)?;
        assert!((result.price().unwrap() + 25.0 * (-0.03_f64).exp()).abs() < 1e-10);
        let report = result.cashflows().unwrap();
        assert_eq!(report.cashflow_types(), &[CashflowKind::ConstantAmount]);
        assert_eq!(report.amounts(), &[-25.0]);

        let unsupported = make_trade(
            CashflowType::OptionEmbeddedCashflow(OptionEmbeddedCashflow::new(
                PayoffOps::Index,
                MarketIndex::ESTR,
                Recorded::from(1.0),
            )),
            false,
        );
        for request in requests {
            assert!(matches!(
                pricer().evaluate(&unsupported, &[request], &market),
                Err(QSError::NotImplementedErr(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn repeated_deposit_sensitivity_requests_do_not_accumulate_adjoints() -> Result<()> {
        let context = context(Currency::EUR, FxStore::new());
        let trade = trade()?;
        let pricer = pricer();
        let single = pricer.evaluate(&trade, &[Request::Sensitivities], &context)?;
        for repetitions in [2, 3] {
            let mut requests = vec![Request::Value];
            requests.extend(std::iter::repeat_n(Request::Sensitivities, repetitions));
            let repeated = pricer.evaluate(&trade, &requests, &context)?;
            assert_eq!(
                sensitivity(&single, "ESTR_ZERO")?,
                sensitivity(&repeated, "ESTR_ZERO")?
            );
        }
        Ok(())
    }

    #[test]
    fn unsupported_cashflow_measures_do_not_require_market_inputs() -> Result<()> {
        let trade = trade()?;
        let pricer: DiscountedCashflowPricer<
            FixedRateDeposit<Recorded>,
            FixedRateDepositTrade<Recorded>,
        > = DiscountedCashflowPricer::new();
        let result = pricer.evaluate(
            &trade,
            &[
                Request::YieldToMaturity,
                Request::ModifiedDuration,
                Request::OAS,
                Request::ZSpread,
            ],
            &PricingContext::new(),
        )?;
        assert!(
            result.price().is_none()
                && result.ytm().is_none()
                && result.modified_duration().is_none()
                && result.oas().is_none()
                && result.z_spread().is_none()
        );
        Ok(())
    }

    #[test]
    fn seasoned_deposit_value_and_risk_exclude_the_settled_advance() -> Result<()> {
        let context = context(Currency::EUR, FxStore::new());
        let start = Date::new(2020, 2, 24);
        let maturity = Date::new(2027, 2, 24);
        let remaining = DayCounter::Actual365.year_fraction(context.evaluation_date(), maturity);
        let accrual = DayCounter::Actual365.year_fraction(start, maturity);
        let expected = 100_000.0 * (1.0 + 0.04 * accrual) * (-0.03 * remaining).exp();
        for side in [Side::LongReceive, Side::PayShort] {
            let trade = dated_trade(start, maturity, side)?;
            for future_only in [true, false] {
                let result = pricer().evaluate(
                    &trade,
                    &[
                        Request::Value,
                        Request::Sensitivities,
                        Request::Cashflows(future_only),
                    ],
                    &context,
                )?;
                let value = result
                    .price()
                    .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?;
                assert!((value - side.sign() * expected).abs() < 1e-8);
                assert!((sensitivity(&result, "ESTR_ZERO")? + remaining * value).abs() < 1e-6);
                let cashflows = result
                    .cashflows()
                    .ok_or_else(|| QSError::ValueNotSetErr("Cashflows".into()))?;
                assert_eq!(
                    cashflows
                        .rows()
                        .any(|row| *row.kind == CashflowKind::Disbursement),
                    !future_only
                );
            }
            let risk_only = pricer().evaluate(&trade, &[Request::Sensitivities], &context)?;
            assert!(risk_only.price().is_none());
            assert!(
                (sensitivity(&risk_only, "ESTR_ZERO")? + remaining * side.sign() * expected).abs()
                    < 1e-6
            );
        }
        Ok(())
    }

    #[test]
    fn deposit_value_and_risk_retain_same_day_and_future_advances() -> Result<()> {
        let context = context(Currency::EUR, FxStore::new());
        let evaluation = context.evaluation_date();
        let maturity = Date::new(2027, 2, 24);
        for start in [evaluation, Date::new(2026, 3, 24)] {
            let trade = dated_trade(start, maturity, Side::LongReceive)?;
            let result =
                pricer().evaluate(&trade, &[Request::Value, Request::Sensitivities], &context)?;
            let start_time = DayCounter::Actual365.year_fraction(evaluation, start);
            let end_time = DayCounter::Actual365.year_fraction(evaluation, maturity);
            let accrual = DayCounter::Actual365.year_fraction(start, maturity);
            let advance = 100_000.0 * (-0.03 * start_time).exp();
            let receipt = 100_000.0 * (1.0 + 0.04 * accrual) * (-0.03 * end_time).exp();
            let expected_value = receipt - advance;
            let expected_risk = start_time * advance - end_time * receipt;
            let actual_value = result
                .price()
                .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?;
            assert!((actual_value - expected_value).abs() < 1e-8);
            assert!((sensitivity(&result, "ESTR_ZERO")? - expected_risk).abs() < 1e-6);
        }
        Ok(())
    }

    #[test]
    fn settled_deposit_has_zero_value_and_risk_but_same_day_receipts_remain() -> Result<()> {
        let context = context(Currency::EUR, FxStore::new());
        let start = Date::new(2020, 2, 24);
        for maturity in [Date::new(2026, 2, 23), context.evaluation_date()] {
            let trade = dated_trade(start, maturity, Side::LongReceive)?;
            let result =
                pricer().evaluate(&trade, &[Request::Value, Request::Sensitivities], &context)?;
            let expected = if maturity < context.evaluation_date() {
                0.0
            } else {
                100_000.0 * (1.0 + 0.04 * DayCounter::Actual365.year_fraction(start, maturity))
            };
            let value = result
                .price()
                .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?;
            assert!((value - expected).abs() < 1e-8);
            assert!(sensitivity(&result, "ESTR_ZERO")?.abs() < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn seasoned_deposit_accrual_and_cashflows_do_not_discount_the_historical_advance() -> Result<()>
    {
        let context = context(Currency::EUR, FxStore::new());
        let instrument = MakeFixedRateDeposit::<Recorded>::default()
            .with_identifier("SEASONED".into())
            .with_start_date(Date::new(2025, 12, 1))
            .with_maturity_date(Date::new(2026, 6, 1))
            .with_notional(1_000.0)
            .with_rate(0.06)
            .with_currency(Currency::EUR)
            .with_discount_index(Some(MarketIndex::ESTR))
            .with_rate_definition(RateDefinition::new(
                DayCounter::Actual365,
                Compounding::Simple,
                Frequency::Annual,
            ))
            .build()?;
        let request = Request::AccruedAmount(Date::new(2026, 3, 1), Date::new(2026, 4, 1));
        let trade = FixedRateDepositTrade::new(
            instrument,
            context.evaluation_date(),
            1_000.0,
            Side::LongReceive,
        );
        for requests in [vec![request], vec![Request::Cashflows(true), request]] {
            let result = pricer().evaluate(&trade, &requests, &context)?;
            let expected = 1_000.0 * 0.06 * 31.0 / 365.0;
            assert!((result.accrued_amount().unwrap() - expected).abs() < 1e-12);
            assert!(result.price().is_none());
            assert_eq!(result.cashflows().is_some(), requests.len() == 2);
        }
        Ok(())
    }

    #[test]
    fn floating_accrual_uses_the_index_day_count_instead_of_the_curve_day_count() -> Result<()> {
        let start = Date::new(2026, 3, 1);
        let mut context =
            context(Currency::EUR, FxStore::new()).with_quote_store(QuoteStore::new(start));
        let curve = FlatForwardTermStructure::new(
            start,
            Recorded::new(0.03),
            RateDefinition::new(
                DayCounter::Actual365,
                Compounding::Continuous,
                Frequency::Annual,
            ),
        );
        context
            .constructed_elements_mut()
            .discount_curves_mut()
            .insert(
                MarketIndex::EURIBOR3m,
                DiscountCurveElement::new(MarketIndex::EURIBOR3m, Rc::new(RefCell::new(curve))),
            );
        let instrument = MakeFloatingRateNote::<Recorded>::default()
            .with_identifier("NOTE".into())
            .with_start_date(start)
            .with_maturity_date(Date::new(2026, 6, 1))
            .with_notional(1_000.0)
            .with_spread(0.01)
            .with_currency(Currency::EUR)
            .with_forward_index(MarketIndex::EURIBOR3m)
            .with_payment_frequency(Frequency::Quarterly)
            .build()?;
        let trade = FloatingRateNoteTrade::new(instrument, start, 1_000.0, Side::LongReceive);
        let pricer = DiscountedCashflowPricer::<
            FloatingRateNote<Recorded>,
            FloatingRateNoteTrade<Recorded>,
        >::new();
        let result = pricer.evaluate(
            &trade,
            &[Request::AccruedAmount(start, Date::new(2026, 4, 1))],
            &context,
        )?;
        let fixing = (0.03_f64 * 92.0 / 365.0).exp_m1() / (92.0 / 360.0);
        let expected = 1_000.0 * (fixing + 0.01) * 31.0 / 360.0;
        assert!((result.accrued_amount().unwrap() - expected).abs() < 1e-10);
        Ok(())
    }

    #[test]
    fn context_controls_reporting_without_a_discount_policy() -> Result<()> {
        let mut fx = FxStore::new();
        fx.add_fx_rate(Currency::EUR, Currency::USD, Recorded::new(1.1));
        let context = context(Currency::EUR, fx);
        let trade = trade()?;
        let mut pricer = DiscountedCashflowPricer::<
            FixedRateDeposit<Recorded>,
            FixedRateDepositTrade<Recorded>,
        >::new();
        let requests = [
            Request::Value,
            Request::Sensitivities,
            Request::Cashflows(true),
        ];
        let local = pricer.evaluate(&trade, &requests, &context)?;
        let context = context.with_base_currency(Currency::USD);
        let converted = pricer.evaluate(&trade, &requests, &context)?;
        let local_pv = local.price().unwrap();
        assert!((converted.price().unwrap() - 1.1 * local_pv).abs() < 1e-8);
        assert!((sensitivity(&converted, "EUR/USD")? - local_pv).abs() < 1e-8);
        assert!(
            (sensitivity(&converted, "ESTR_ZERO")? - 1.1 * sensitivity(&local, "ESTR_ZERO")?).abs()
                < 1e-8
        );
        assert_eq!(
            converted.cashflows().unwrap().currencies(),
            local.cashflows().unwrap().currencies()
        );
        assert_eq!(
            converted.cashflows().unwrap().amounts(),
            local.cashflows().unwrap().amounts()
        );
        pricer.set_discount_policy(Box::new(SingleCurveCSADiscountPolicy::new(
            MarketIndex::ESTR,
            Currency::EUR,
        )));
        let collateralized = pricer.evaluate(&trade, &requests, &context)?;
        assert_eq!(collateralized.price(), converted.price());
        assert!((sensitivity(&collateralized, "EUR/USD")? - local_pv).abs() < 1e-8);
        Ok(())
    }

    #[test]
    fn direct_rust_pricer_and_evaluator_convert_pv_curve_risk_and_fx_risk() -> Result<()> {
        let mut fx = FxStore::new();
        fx.add_fx_rate(Currency::EUR, Currency::USD, Recorded::new(1.1));
        let context = context(Currency::USD, fx);
        let trade = trade()?;
        let pricer = pricer();
        let requests = [
            Request::Value,
            Request::Sensitivities,
            Request::Cashflows(true),
        ];
        let result = pricer.evaluate(&trade, &requests, &context)?;
        let local = -100_000.0 + 104_000.0 * (-0.03_f64).exp();
        assert!(
            (result
                .price()
                .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?
                - 1.1 * local)
                .abs()
                < 1e-8
        );
        assert!((sensitivity(&result, "EUR/USD")? - local).abs() < 1e-8);
        assert!(
            (sensitivity(&result, "ESTR_ZERO")? + 1.1 * 104_000.0 * (-0.03_f64).exp()).abs() < 1e-7
        );
        assert!(result
            .cashflows()
            .ok_or_else(|| QSError::ValueNotSetErr("Payments".into()))?
            .currencies()
            .iter()
            .all(|currency| *currency == Currency::EUR));
        let risk_only = pricer.evaluate(&trade, &[Request::Sensitivities], &context)?;
        assert!(risk_only.price().is_none());
        assert!((sensitivity(&risk_only, "EUR/USD")? - local).abs() < 1e-8);
        let domestic = self::context(Currency::EUR, FxStore::new());
        let local_fair = self::pricer()
            .evaluate(&trade, &[Request::FairRate(0)], &domestic)?
            .fair_rate();
        let converted_fair = pricer
            .evaluate(&trade, &[Request::FairRate(0)], &context)?
            .fair_rate();
        assert!(
            (local_fair.unwrap_or_default() - converted_fair.unwrap_or_default()).abs() < 1e-12
        );
        // Portfolio accumulation consumes completed base-currency results.
        let portfolio = Portfolio::new(
            "TEST-PORTFOLIO".into(),
            vec![self::trade()?, self::trade()?],
        )?;
        let total =
            PortfolioPricer::new(self::pricer()).evaluate(&portfolio, &requests, &context)?;
        assert!(
            (total
                .price()
                .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?
                - 2.2 * local)
                .abs()
                < 1e-8
        );
        let evaluator = Evaluator::new(HashMap::from([(
            TypeId::of::<FixedRateDepositTrade<Recorded>>(),
            Box::new(pricer) as Box<dyn ErasedPricer>,
        )]));
        let erased = evaluator.evaluate(&trade, &requests, &context)?;
        assert!(
            (erased
                .price()
                .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?
                - 1.1 * local)
                .abs()
                < 1e-8
        );
        Ok(())
    }

    #[test]
    fn native_conversion_uses_inverse_and_original_triangulated_spot_pillars() -> Result<()> {
        let trade = trade()?;
        let pricer = pricer();
        let local = -100_000.0 + 104_000.0 * (-0.03_f64).exp();
        let mut inverse = FxStore::new();
        inverse.add_fx_rate(Currency::USD, Currency::EUR, Recorded::new(0.9));
        let result = pricer.evaluate(
            &trade,
            &[Request::Value, Request::Sensitivities],
            &context(Currency::USD, inverse),
        )?;
        assert!(
            (result
                .price()
                .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?
                - local / 0.9)
                .abs()
                < 1e-8
        );
        assert!((sensitivity(&result, "USD/EUR")? + local / 0.9_f64.powi(2)).abs() < 1e-8);
        let mut triangulated = FxStore::new();
        triangulated.add_fx_rate(Currency::EUR, Currency::GBP, Recorded::new(0.8));
        triangulated.add_fx_rate(Currency::GBP, Currency::USD, Recorded::new(1.375));
        let result = pricer.evaluate(
            &trade,
            &[Request::Value, Request::Sensitivities],
            &context(Currency::USD, triangulated),
        )?;
        assert!(
            (result
                .price()
                .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?
                - 1.1 * local)
                .abs()
                < 1e-8
        );
        assert!((sensitivity(&result, "EUR/GBP")? - local * 1.375).abs() < 1e-8);
        assert!((sensitivity(&result, "GBP/USD")? - local * 0.8).abs() < 1e-8);
        Ok(())
    }

    #[test]
    fn native_same_currency_needs_no_fx_and_missing_conversion_paths_fail() -> Result<()> {
        let trade = trade()?;
        let domestic = context(Currency::EUR, FxStore::new());
        let local = pricer().evaluate(&trade, &[Request::Value], &domestic)?;
        assert!(local.price().is_some());
        let foreign = context(Currency::USD, FxStore::new());
        assert!(pricer()
            .evaluate(&trade, &[Request::Value], &foreign)
            .is_err());
        Ok(())
    }

    #[test]
    fn native_fx_requests_keep_original_spot_observation_labels() -> Result<()> {
        let mut fx = FxStore::new();
        fx.add_fx_rate(Currency::EUR, Currency::GBP, Recorded::new(0.8));
        fx.add_fx_rate(Currency::GBP, Currency::USD, Recorded::new(1.375));
        let context = context(Currency::USD, fx);
        let data = context.handle_request(
            &MarketDataRequest::default().with_fx_request(vec![FxRequest::single(Currency::EUR)]),
        )?;
        assert_eq!(data.base_currency(), Some(Currency::USD));
        let fx = data
            .fx_store()
            .ok_or_else(|| QSError::ValueNotSetErr("FX".into()))?;
        let labels = fx
            .pillar_labels()
            .ok_or_else(|| QSError::ValueNotSetErr("FX pillars".into()))?;
        assert!(labels.contains(&"EUR/GBP".to_string()));
        assert!(labels.contains(&"GBP/USD".to_string()));
        assert!(!labels.contains(&"USD/EUR".to_string()));
        assert!((fx.get_fx_rate(Currency::USD, Currency::EUR)?.value() - 1.0 / 1.1).abs() < 1e-12);
        Ok(())
    }
}

#[cfg(test)]
mod resolution_tests {
    use crate::{
        core::makeinstrument::test_support::{market, p, reference},
        prelude::*,
    };

    fn swap_trade() -> Result<SwapTrade<Recorded>> {
        let start = reference();
        let instrument = MakeSwap::<Recorded>::default()
            .with_identifier("swap".into())
            .with_start_date(start)
            .with_maturity_date(start + p("2Y")?)
            .with_notional(100_000.0)
            .with_currency(Currency::EUR)
            .with_market_index(MarketIndex::EURIBOR12m)
            .with_fixed_rate(0.03)
            .with_fixed_leg_frequency(Frequency::Annual)
            .with_floating_leg_frequency(Frequency::Annual)
            .build()?;
        Ok(SwapTrade::new(
            instrument,
            start,
            100_000.0,
            Side::LongReceive,
        ))
    }

    // The policy is queried during setup, then again between coupon resolution
    // and reading the first amount. Synchronize only the latter phase.
    struct SynchronizedDiscount(std::sync::Arc<std::sync::Barrier>);

    impl DiscountPolicy for SynchronizedDiscount {
        fn accept(&self, _leg: &dyn Discountable) -> Result<MarketIndex> {
            if Recording::is_active() {
                self.0.wait();
            }
            Ok(MarketIndex::ESTR)
        }

        fn discount_indices(&self) -> Vec<MarketIndex> {
            vec![MarketIndex::ESTR]
        }
    }

    fn price_swap(
        trade: &SwapTrade<Recorded>,
        projection_rate: f64,
        barrier: std::sync::Arc<std::sync::Barrier>,
    ) -> Result<EvaluationResults> {
        let start = reference();
        let context = market(start, projection_rate, FixingStore::default());
        let mut pricer = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new();
        pricer.set_discount_policy(Box::new(SynchronizedDiscount(barrier)));
        pricer.evaluate(
            trade,
            &[
                Request::Value,
                Request::Sensitivities,
                Request::Cashflows(false),
                Request::AccruedAmount(start, start + p("3M")?),
            ],
            &context,
        )
    }

    #[test]
    fn concurrent_swap_valuations_keep_projections_and_risk_local() -> Result<()> {
        use std::sync::{Arc, Barrier};
        let trade = swap_trade()?;
        let rates = [0.02, 0.06];
        let barrier = Arc::new(Barrier::new(2));
        let concurrent = std::thread::scope(|scope| {
            let workers = rates.map(|rate| {
                let shared_trade = &trade;
                let sync = Arc::clone(&barrier);
                scope.spawn(move || price_swap(shared_trade, rate, sync))
            });
            workers.map(|worker| worker.join().expect("valuation worker"))
        });
        let mut prices = Vec::new();
        for (rate, actual) in rates.into_iter().zip(concurrent) {
            let actual = actual?;
            let isolated = price_swap(&swap_trade()?, rate, Arc::new(Barrier::new(1)))?;
            assert_eq!(actual.price(), isolated.price());
            assert_eq!(actual.accrued_amount(), isolated.accrued_amount());
            let actual_risk = actual.sensitivities().expect("risk");
            let isolated_risk = isolated.sensitivities().expect("risk");
            assert!(!actual_risk.exposure().is_empty());
            assert_eq!(
                actual_risk.instrument_keys(),
                isolated_risk.instrument_keys()
            );
            assert_eq!(actual_risk.exposure(), isolated_risk.exposure());
            assert_eq!(
                actual.cashflows().expect("flows").fixing(),
                isolated.cashflows().expect("flows").fixing()
            );
            prices.push(actual.price().expect("PV"));
        }
        assert!((prices[0] - prices[1]).abs() > 1.0);
        let mut floating_count = 0;
        for flow in trade.legs().iter().flat_map(Leg::cashflows) {
            if let CashflowType::FloatingRateCoupon(coupon) = flow {
                floating_count += 1;
                assert!(coupon.fixing().is_none());
            }
        }
        assert!(floating_count > 0);
        Ok(())
    }

    #[test]
    fn fixing_policy_applies_to_swap_cashflows_and_market_views() -> Result<()> {
        let start = reference();
        let evaluation = Date::new(2026, 3, 10);
        let base = market(start, 0.04, FixingStore::default())
            .with_quote_store(QuoteStore::new(evaluation));
        let trade = swap_trade()?;
        let mut pricer = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new();
        pricer.set_discount_policy(Box::new(SingleCurveCSADiscountPolicy::new(
            MarketIndex::ESTR,
            Currency::EUR,
        )));
        assert!(pricer.evaluate(&trade, &[Request::Value], &base).is_err());
        let projected = base.clone().with_anchor_fixings(false);
        let view = MarketView::new(&projected, Scenario::default());
        assert!(!view.anchor_fixings());
        let value = pricer.evaluate(&trade, &[Request::Value], &view)?.price();
        let mut fixings = FixingStore::default();
        fixings.add_fixing(&MarketIndex::EURIBOR12m, start, 0.04);
        let anchored = base.with_fixing_store(fixings);
        let expected = pricer
            .evaluate(&trade, &[Request::Value], &anchored)?
            .price();
        let value = value.ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?;
        let expected = expected.ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?;
        assert!((value - expected).abs() < 1e-8);
        Ok(())
    }
}
