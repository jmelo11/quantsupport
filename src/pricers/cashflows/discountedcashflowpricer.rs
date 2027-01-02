use std::{borrow::Cow, collections::HashSet, marker::PhantomData};

use crate::{
    ad::{
        recorded::Recorded,
        recording::{Recording, RecordingScope},
    },
    core::{
        collateral::{DiscountPolicy, Discountable},
        evaluation::{evaluationresults::EvaluationResults, sensitivitymap::SensitivityMap},
        instrument::Instrument,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            marketrequesttypes::{fixingrequest::FixingRequest, fxrequest::FXRequest},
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
    instruments::{
        cashflows::{
            cashflow::Cashflow, cashflowtype::CashflowType, floatingratecoupon::FloatingRateCoupon,
            leg::Leg,
        },
        rates::oisconventions::OvernightCouponConventions,
    },
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// Copy legs with floating coupons so each valuation can set its own observed
/// or projected rates without changing the trade shared by other valuations.
fn valuation_legs<'a>(
    legs: &'a [Leg<Recorded>],
    evaluation_date: Date,
    requests: &[Request],
) -> Cow<'a, [Leg<Recorded>]> {
    if legs
        .iter()
        .flat_map(Leg::cashflows)
        .any(|flow| matches!(flow, CashflowType::FloatingRateCoupon(_)))
    {
        let mut selected = legs.to_vec();
        // Filter before asking for observations or calculating amounts. Only
        // a full report or a historical accrual can require settled coupons.
        for leg in &mut selected {
            leg.retain_floating_coupons(|coupon| {
                requests.iter().any(|request| match request {
                    Request::Cashflows(false) => true,
                    Request::AccruedAmount(start, end) => {
                        start != end
                            && *end > coupon.accrual_start_date()
                            && *start < coupon.accrual_end_date()
                    }
                    _ => coupon.payment_date() >= evaluation_date,
                })
            });
        }
        Cow::Owned(selected)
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
/// Embedded options and other nonlinear cashflows are rejected. Floating
/// coupons can combine historical fixings with rates projected for the
/// remaining accrual period. Request cashflows to inspect the rates used.
/// A discount policy can select separate collateral curves. Cross-currency
/// collateral discounting converts leg amounts at spot into collateral currency.
/// The context supplies the base currency for monetary values and sensitivities,
/// including spot FX risk.
///
/// Valuation excludes payments strictly before the evaluation date and includes
/// same-day payments. Settled coupons need historical fixings only for full
/// cashflow reports or an overlapping accrual request. Contractual accrual
/// dates are retained, including for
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
        legs: &[Leg<Recorded>],
        evaluation_date: Date,
        anchor_fixings: bool,
    ) -> Result<Vec<FixingRequest>> {
        let mut fixing_requests = Vec::new();
        for leg in legs {
            for cashflow in leg.cashflows() {
                if let CashflowType::FloatingRateCoupon(coupon) = cashflow {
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
    fn resolve_coupons(state: &DCFState<'_>) -> Result<()> {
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
        convention.rate_from_factor(growth, accrual)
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
        Self::resolve_coupons(state)?;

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
                        .is_some_and(OvernightCouponConventions::compound_spread_daily)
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
        let legs = valuation_legs(trade.legs(), eval_date, requests);
        let mut md_request = self
            .market_data_request(trade)
            .ok_or_else(|| QSError::InvalidValueErr("Missing market data request".into()))?;

        let fixing_requests = Self::fixing_requests(&legs, eval_date, ctx.anchor_fixings())?;

        if !fixing_requests.is_empty() {
            md_request = md_request.with_fixings_request(fixing_requests);
        }

        let mut results = EvaluationResults::new(eval_date, identifier);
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
            Self::resolve_coupons(&state)?;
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
        //  2. Exchange rates (via FXRequest) for forward FX computation
        let mut fx_requests: Vec<_> = legs
            .iter()
            .map(|leg| FXRequest::single(leg.currency()))
            .collect();
        if let Some(policy) = &self.discount_policy {
            for leg in legs {
                if let Ok(csa_index) = policy.accept(leg) {
                    if let MarketIndex::Collateral(_, coll_ccy) = &csa_index {
                        fx_requests.push(FXRequest::pair(leg.currency(), *coll_ccy));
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
    use std::{cell::RefCell, collections::HashMap, rc::Rc};

    use super::DiscountedCashflowPricer;
    use crate::{
        ad::recorded::Recorded,
        core::{
            collateral::SingleCurveCSADiscountPolicy,
            elements::curveelement::DiscountCurveElement,
            evaluation::cashflowstable::CashflowKind,
            makeinstrument::MakeInstrument,
            marketdatahandling::{
                constructedelementstore::ConstructedElementStore,
                marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            },
            pricer::Pricer,
            pricingcontext::PricingContext,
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
                makeovernightindexswap::MakeOvernightIndexSwap,
                makeswap::MakeSwap,
                overnightindexswap::{OvernightIndexSwap, OvernightIndexSwapTrade},
                swap::{Swap, SwapTrade},
            },
        },
        math::interpolation::interpolator::Interpolator,
        quotes::{
            fixingstore::FixingStore,
            fxstore::FXStore,
            quote::{Quote, QuoteLevels},
            quotestore::QuoteStore,
        },
        rates::{
            bootstrapping::curveconfiguration::CurveConfiguration, interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        time::{
            date::Date,
            daycounter::DayCounter,
            enums::{Frequency, TimeUnit},
            period::Period,
        },
        utils::errors::{QSError, Result},
    };

    struct FlatMarket {
        today: Date,
        data: MarketData,
    }

    impl MarketDataProvider for FlatMarket {
        fn handle_request(&self, _: &MarketDataRequest) -> Result<MarketData> {
            Ok(self.data.clone())
        }

        fn evaluation_date(&self) -> Date {
            self.today
        }
    }

    // All curves in these examples quote simple ACT/360 rates.
    fn flat_market(
        curves: &[(MarketIndex, &str, f64)],
        spot: Option<(Currency, Currency, f64)>,
    ) -> FlatMarket {
        let today = Date::new(2024, 1, 1);
        let mut elements = ConstructedElementStore::default();
        for (index, label, rate) in curves {
            let curve = FlatForwardTermStructure::new(
                today,
                Recorded::from(*rate),
                RateDefinition::default(),
            )
            .with_pillar_label((*label).to_owned());
            elements.discount_curves_mut().insert(
                index.clone(),
                DiscountCurveElement::new(index.clone(), Rc::new(RefCell::new(curve))),
            );
        }
        let mut data = MarketData::new(HashMap::new(), elements);
        if let Some((base, quote, rate)) = spot {
            let mut store = FXStore::new();
            store.add_fx_rate(base, quote, Recorded::from(rate));
            data = data.with_fx_store(store);
        }
        FlatMarket { today, data }
    }

    #[test]
    fn deposit_discounts_interest_and_principal_but_funds_at_par_today() -> crate::TestResult {
        let market = flat_market(&[(MarketIndex::SOFR, "SOFR_flat", 0.03)], None);
        let principal = 100_000.0;
        let deposit = MakeFixedRateDeposit::<Recorded>::default()
            .with_identifier("USD-6M".into())
            .with_start_date(market.today)
            .with_maturity_date(Date::new(2024, 7, 1))
            .with_notional(principal)
            .with_rate(0.05)
            .with_rate_definition(RateDefinition::default())
            .with_currency(Currency::USD)
            .with_side(Side::LongReceive)
            .with_discount_index(Some(MarketIndex::SOFR))
            .build()?;
        let trade = FixedRateDepositTrade::new(deposit, market.today, principal, Side::LongReceive);
        let pricer = DiscountedCashflowPricer::<
            FixedRateDeposit<Recorded>,
            FixedRateDepositTrade<Recorded>,
        >::new();
        let results =
            pricer.evaluate(&trade, &[Request::Value, Request::Sensitivities], &market)?;

        // The advance today has no discount risk. Only the July cashflow moves.
        let years = 182.0 / 360.0;
        let repayment = principal * 0.05f64.mul_add(years, 1.0);
        let discount = 1.0 / 0.03f64.mul_add(years, 1.0);
        let expected_price = f64::mul_add(repayment, discount, -principal);
        let expected_risk = -repayment * years * discount * discount;
        assert!((results.price().ok_or("deposit price")? - expected_price).abs() < 1e-8);
        let risk = results.sensitivities().ok_or("SOFR risk")?;
        assert_eq!(risk.instrument_keys(), ["SOFR_flat"]);
        assert!((risk.exposure()[0] - expected_risk).abs() < 1e-8);
        Ok(())
    }

    #[test]
    fn ois_context_prices_historical_and_future_observations() -> crate::TestResult {
        let reference = Date::new(2026, 1, 5);
        let mut store = QuoteStore::new(reference);
        let maturity = reference + Period::new(1, TimeUnit::Years);
        let deposit_rate =
            0.04_f64.exp_m1() / DayCounter::Actual360.year_fraction(reference, maturity);
        store.add_quote(Quote::new(
            "FixedRateDeposit_USD_SOFR_1Y".parse()?,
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
        context.initialize()?;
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
        .build()?;
        let payment = instrument.floating_leg().last_payment_date();
        let trade = OvernightIndexSwapTrade::new(instrument, reference, 1.0, Side::LongReceive);
        let pricer = DiscountedCashflowPricer::<
            OvernightIndexSwap<Recorded>,
            OvernightIndexSwapTrade<Recorded>,
        >::new();
        let results = pricer.evaluate(&trade, &[Request::Value, Request::FairRate(0)], &context)?;
        let discount = |date| (-0.04 * DayCounter::Actual365.year_fraction(reference, date)).exp();
        // The Friday fixing covers the weekend. Project only Monday to Wednesday.
        let growth = (1.0 + 0.03 * 3.0 / 360.0) / discount(end) - 1.0;
        let floating_pv = growth * discount(payment);
        assert!((results.price().ok_or("OIS value")? + floating_pv).abs() < 1e-12);
        assert!((results.fair_rate().ok_or("par coupon")? - growth / (5.0 / 360.0)).abs() < 1e-12);
        Ok(())
    }

    // Receive semiannual fixed coupons and pay the local floating index.
    fn receive_fixed(
        currency: Currency,
        maturity: Date,
        coupon: f64,
    ) -> Result<SwapTrade<Recorded>> {
        let (index, notional, floating_frequency) = match currency {
            Currency::USD => (MarketIndex::SOFR, 1_000_000.0, Frequency::Quarterly),
            Currency::CLP => (MarketIndex::ICP, 1_000_000_000.0, Frequency::Semiannual),
            _ => unreachable!("these examples use USD and CLP"),
        };
        let start = Date::new(2024, 1, 1);
        let swap = MakeSwap::<Recorded>::default()
            .with_identifier(format!("{currency}-IRS"))
            .with_start_date(start)
            .with_maturity_date(maturity)
            .with_fixed_rate(coupon)
            .with_notional(notional)
            .with_rate_definition(RateDefinition::default())
            .with_currency(currency)
            .with_market_index(index)
            .with_side(Side::LongReceive)
            .with_fixed_leg_frequency(Frequency::Semiannual)
            .with_floating_leg_frequency(floating_frequency)
            .build()?;
        Ok(SwapTrade::new(swap, start, notional, Side::LongReceive))
    }

    #[test]
    fn seasoned_swap_requires_only_unsettled_fixings_unless_history_is_requested(
    ) -> crate::TestResult {
        let mut market = flat_market(&[(MarketIndex::TermSOFR3m, "term", 0.04)], None);
        let start = Date::new(2023, 5, 15);
        let last_reset = Date::new(2023, 11, 15);
        let maturity = Date::new(2024, 2, 15);
        let swap = MakeSwap::<Recorded>::default()
            .with_identifier("seasoned".into())
            .with_start_date(start)
            .with_maturity_date(maturity)
            .with_fixed_rate(0.04)
            .with_notional(1_000_000.0)
            .with_rate_definition(RateDefinition::default())
            .with_currency(Currency::USD)
            .with_market_index(MarketIndex::TermSOFR3m)
            .with_fixed_leg_frequency(Frequency::Quarterly)
            .with_floating_leg_frequency(Frequency::Quarterly)
            .build()?;
        let trade = SwapTrade::new(swap, start, 1_000_000.0, Side::LongReceive);
        let pricer = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new();
        let requests = [
            Request::Value,
            Request::Cashflows(true),
            Request::Sensitivities,
            Request::FairRate(0),
        ];
        let missing = pricer
            .evaluate(&trade, &requests, &market)
            .err()
            .ok_or("expected an error")?;
        assert!(missing.to_string().contains("2023-11-15"), "{missing}");
        market.data = MarketData::new(
            HashMap::from([(MarketIndex::TermSOFR3m, [(last_reset, 0.041)].into())]),
            market.data.constructed_elements().clone(),
        );
        let value = pricer.evaluate(&trade, &requests, &market)?;
        let discount = 1.0 / (1.0 + 0.04 * 45.0 / 360.0);
        let expected = 1_000_000.0 * (0.04 - 0.041) * 92.0 / 360.0 * discount;
        assert!((value.price().ok_or("missing price")? - expected).abs() < 1e-8);
        assert!((value.fair_rate().ok_or("missing fair rate")? - 0.041).abs() < 1e-12);
        assert!(pricer
            .evaluate(&trade, &[Request::Cashflows(false)], &market)
            .is_err());
        assert!(pricer
            .evaluate(
                &trade,
                &[Request::Value, Request::AccruedAmount(start, last_reset)],
                &market
            )
            .is_err());
        Ok(())
    }

    #[test]
    fn swap_price_equals_the_discounted_signed_cashflow_report() -> crate::TestResult {
        let market = flat_market(&[(MarketIndex::SOFR, "SOFR_flat", 0.031)], None);
        let trade = receive_fixed(Currency::USD, Date::new(2025, 1, 1), 0.03)?;
        let pricer = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new();
        let results =
            pricer.evaluate(&trade, &[Request::Cashflows(true), Request::Value], &market)?;
        let mut reported_price = 0.0;
        let mut fixed_coupons = 0;
        let mut floating_coupons = 0;
        for row in results.cashflows().ok_or("swap cashflows")?.rows() {
            assert_eq!(row.currency(), Currency::USD);
            assert!(row.floorlet_strike().is_none() && row.caplet_strike().is_none());
            match row.kind() {
                CashflowKind::FixedRateCoupon => fixed_coupons += 1,
                CashflowKind::FloatingRateCoupon => {
                    floating_coupons += 1;
                    assert!(row.fixing().ok_or("projected SOFR")?.is_finite());
                }
                CashflowKind::Redemption | CashflowKind::Disbursement => {}
                unexpected => panic!("unexpected swap cashflow {unexpected:?}"),
            }
            let is_receipt = (row.leg_index() == 0) != (*row.kind() == CashflowKind::Disbursement);
            assert_eq!(row.amount() > 0.0, is_receipt);
            let years = DayCounter::Actual360.year_fraction(market.today, row.payment_date());
            reported_price += row.amount() / 0.031f64.mul_add(years, 1.0);
        }
        assert_eq!((fixed_coupons, floating_coupons), (2, 4));
        assert!((reported_price - results.price().ok_or("swap price")?).abs() < 1e-8);
        Ok(())
    }

    #[test]
    fn sofr_swap_reprices_at_par_with_the_solved_fixed_coupon() -> crate::TestResult {
        let market = flat_market(&[(MarketIndex::SOFR, "SOFR_flat", 0.04)], None);
        let maturity = Date::new(2026, 1, 1);
        let pricer = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new();
        let original = receive_fixed(Currency::USD, maturity, 0.03)?;
        let quote = pricer.evaluate(&original, &[Request::FairRate(0)], &market)?;
        let par_coupon = quote.fair_rate().ok_or("par fixed rate")?;
        assert!((par_coupon - 0.04).abs() < 0.005);
        let at_par = receive_fixed(Currency::USD, maturity, par_coupon)?;
        let result = pricer.evaluate(&at_par, &[Request::Value], &market)?;
        assert!(result.price().ok_or("USD value")?.abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn clp_swap_reprices_at_par_under_usd_collateral() -> crate::TestResult {
        let market = flat_market(
            &[
                (MarketIndex::ICP, "ICP_flat", 0.06),
                (
                    MarketIndex::Collateral(Currency::CLP, Currency::USD),
                    "CLP_USD",
                    0.05,
                ),
            ],
            Some((Currency::CLP, Currency::USD, 0.001)),
        );
        let maturity = Date::new(2026, 1, 1);
        let mut pricer = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new();
        pricer.set_discount_policy(Box::new(SingleCurveCSADiscountPolicy::new(
            MarketIndex::SOFR,
            Currency::USD,
        )));

        let original = receive_fixed(Currency::CLP, maturity, 0.04)?;
        let quote = pricer.evaluate(&original, &[Request::FairRate(0)], &market)?;
        let par_coupon = quote.fair_rate().ok_or("par CLP coupon")?;
        assert!((0.0..0.15).contains(&par_coupon));
        let at_par = receive_fixed(Currency::CLP, maturity, par_coupon)?;
        let result = pricer.evaluate(&at_par, &[Request::Value], &market)?;
        assert!(result.price().ok_or("USD value")?.abs() < 1e-6);
        Ok(())
    }

    fn eur_usd_swap(today: Date) -> Result<FixFloatCrossCurrencySwapTrade<Recorded>> {
        let eur_notional = 100_000.0;
        let usd_notional = 108_700.0;
        let swap = MakeFixFloatCrossCurrencySwap::<Recorded>::default()
            .with_identifier("EUR-USD".into())
            .with_start_date(today)
            .with_maturity_date(Date::new(2025, 1, 1))
            .with_domestic_notional(eur_notional)
            .with_foreign_notional(usd_notional)
            .with_fixed_rate(0.025)
            .with_spread(0.01)
            .with_rate_definition(RateDefinition::default())
            .with_domestic_currency(Currency::EUR)
            .with_foreign_currency(Currency::USD)
            .with_floating_index(MarketIndex::SOFR)
            .with_side(Side::LongReceive)
            .with_domestic_leg_frequency(Frequency::Semiannual)
            .with_foreign_leg_frequency(Frequency::Quarterly)
            .build()?;
        Ok(FixFloatCrossCurrencySwapTrade::new(
            swap,
            today,
            eur_notional,
            usd_notional,
            Side::LongReceive,
        ))
    }

    #[test]
    fn eur_collateral_keeps_projection_discount_and_spot_risk_separate() -> crate::TestResult {
        let mut pricer = DiscountedCashflowPricer::<
            FixFloatCrossCurrencySwap<Recorded>,
            FixFloatCrossCurrencySwapTrade<Recorded>,
        >::new();
        pricer.set_discount_policy(Box::new(SingleCurveCSADiscountPolicy::new(
            MarketIndex::ESTR,
            Currency::EUR,
        )));
        let price = |[sofr, estr, usd_discount, eur_per_usd]: [f64; 4], requests: &[Request]| {
            let market = flat_market(
                &[
                    (MarketIndex::SOFR, "SOFR", sofr),
                    (MarketIndex::ESTR, "ESTR", estr),
                    (
                        MarketIndex::Collateral(Currency::USD, Currency::EUR),
                        "USD_under_EUR",
                        usd_discount,
                    ),
                ],
                Some((Currency::USD, Currency::EUR, eur_per_usd)),
            );
            pricer.evaluate(&eur_usd_swap(market.today)?, requests, &market)
        };
        let inputs = [0.03, 0.02, 0.025, 0.92];
        let result = price(inputs, &[Request::Value, Request::Sensitivities])?;
        assert!(result.price().ok_or("EUR value")?.is_finite());
        let risk = result.sensitivities().ok_or("market sensitivities")?;
        for (index, label) in ["SOFR", "ESTR", "USD_under_EUR", "USD/EUR"]
            .iter()
            .enumerate()
        {
            let bump = 1e-6;
            let shifted_value = |shift| -> Result<f64> {
                let mut shifted = inputs;
                shifted[index] += shift;
                price(shifted, &[Request::Value])?
                    .price()
                    .ok_or_else(|| QSError::ValueNotSetErr(format!("Bumped value for {label}")))
            };
            let central = (shifted_value(bump)? - shifted_value(-bump)?) / (2.0 * bump);
            let position = risk
                .instrument_keys()
                .iter()
                .position(|key| key == label)
                .ok_or_else(|| format!("Missing sensitivity to {label}"))?;
            let derivative = risk.exposure()[position];
            assert!(central.abs() > 1e-6, "missing response to {label}");
            assert!(
                (central - derivative).abs() < 1e-3,
                "{label}: {central} vs {derivative}"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod reporting_tests {
    use std::{any::TypeId, cell::RefCell, collections::HashMap, rc::Rc};

    use super::DiscountedCashflowPricer;
    use crate::{
        ad::{recorded::Recorded, recording::Recording},
        core::{
            collateral::{FixedIncomeDiscountPolicy, SingleCurveCSADiscountPolicy},
            elements::curveelement::DiscountCurveElement,
            evaluation::{cashflowstable::CashflowKind, evaluationresults::EvaluationResults},
            evaluator::Evaluator,
            instrument::AssetClass,
            makeinstrument::MakeInstrument,
            marketdatahandling::{
                constructedelementstore::ConstructedElementStore,
                marketdata::{MarketDataProvider, MarketDataRequest},
                marketrequesttypes::fxrequest::FXRequest,
            },
            pillars::Pillars,
            portfolio::portfolioaccumulator::PortfolioAccumulator,
            pricer::{ErasedPricer, Pricer},
            pricingcontext::PricingContext,
            request::Request,
            trade::Side,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::{
            cashflows::{
                cashflow::SimpleCashflow, cashflowtype::CashflowType, leg::Leg,
                optionembeddedcashflow::OptionEmbeddedCashflow, payoffops::PayoffOps,
            },
            fixedincome::{
                fixedratedeposit::{FixedRateDeposit, FixedRateDepositTrade},
                floatingratenote::{FloatingRateNote, FloatingRateNoteTrade},
                makefixedratedeposit::MakeFixedRateDeposit,
                makefloatingratenote::MakeFloatingRateNote,
            },
        },
        quotes::{fxstore::FXStore, quotestore::QuoteStore},
        rates::{
            compounding::Compounding, interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::{QSError, Result},
    };

    /// Builds an ESTR deposit market with the selected base currency and original FX observations.
    fn context(base: Currency, fx: FXStore) -> PricingContext {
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
    fn fee_and_unsupported_payoff_have_consistent_value_and_report_semantics() -> crate::TestResult
    {
        let market = context(Currency::EUR, FXStore::new());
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
                Side::ShortPay,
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
            FixedRateDepositTrade::new(instrument, today, 1.0, Side::ShortPay)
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
        let discounted_payment = 25.0 * (-0.03_f64).exp();
        assert!((result.price().ok_or("missing price")? + discounted_payment).abs() < 1e-10);
        let report = result.cashflows().ok_or("missing cashflows")?;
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
        let context = context(Currency::EUR, FXStore::new());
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
        let context = context(Currency::EUR, FXStore::new());
        let start = Date::new(2020, 2, 24);
        let maturity = Date::new(2027, 2, 24);
        let remaining = DayCounter::Actual365.year_fraction(context.evaluation_date(), maturity);
        let accrual = DayCounter::Actual365.year_fraction(start, maturity);
        let expected = 100_000.0 * 0.04f64.mul_add(accrual, 1.0) * (-0.03 * remaining).exp();
        for side in [Side::LongReceive, Side::ShortPay] {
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
                assert!(f64::mul_add(side.sign(), -expected, value).abs() < 1e-8);
                assert!(
                    remaining
                        .mul_add(value, sensitivity(&result, "ESTR_ZERO")?)
                        .abs()
                        < 1e-6
                );
                let cashflows = result
                    .cashflows()
                    .ok_or_else(|| QSError::ValueNotSetErr("Cashflows".into()))?;
                assert_eq!(
                    cashflows
                        .rows()
                        .any(|row| *row.kind() == CashflowKind::Disbursement),
                    !future_only
                );
            }
            let risk_only = pricer().evaluate(&trade, &[Request::Sensitivities], &context)?;
            assert!(risk_only.price().is_none());
            assert!(
                (remaining * side.sign())
                    .mul_add(expected, sensitivity(&risk_only, "ESTR_ZERO")?)
                    .abs()
                    < 1e-6
            );
        }
        Ok(())
    }

    #[test]
    fn deposit_value_and_risk_retain_same_day_and_future_advances() -> Result<()> {
        let context = context(Currency::EUR, FXStore::new());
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
            let receipt = 100_000.0 * 0.04f64.mul_add(accrual, 1.0) * (-0.03 * end_time).exp();
            let expected_value = receipt - advance;
            let expected_risk = end_time.mul_add(-receipt, start_time * advance);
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
        let context = context(Currency::EUR, FXStore::new());
        let start = Date::new(2020, 2, 24);
        for maturity in [Date::new(2026, 2, 23), context.evaluation_date()] {
            let trade = dated_trade(start, maturity, Side::LongReceive)?;
            let result =
                pricer().evaluate(&trade, &[Request::Value, Request::Sensitivities], &context)?;
            let expected = if maturity < context.evaluation_date() {
                0.0
            } else {
                100_000.0
                    * 0.04f64.mul_add(DayCounter::Actual365.year_fraction(start, maturity), 1.0)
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
    fn seasoned_deposit_accrual_and_cashflows_do_not_discount_the_historical_advance(
    ) -> crate::TestResult {
        let context = context(Currency::EUR, FXStore::new());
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
            assert!(
                (result.accrued_amount().ok_or("missing accrued amount")? - expected).abs() < 1e-12
            );
            assert!(result.price().is_none());
            assert_eq!(result.cashflows().is_some(), requests.len() == 2);
        }
        Ok(())
    }

    #[test]
    fn floating_accrual_uses_the_index_day_count_instead_of_the_curve_day_count(
    ) -> crate::TestResult {
        let start = Date::new(2026, 3, 1);
        let mut context =
            context(Currency::EUR, FXStore::new()).with_quote_store(QuoteStore::new(start));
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
        assert!(
            (result.accrued_amount().ok_or("missing accrued amount")? - expected).abs() < 1e-10
        );
        Ok(())
    }

    #[test]
    fn context_controls_reporting_without_a_discount_policy() -> crate::TestResult {
        let mut fx = FXStore::new();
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
        let local_pv = local.price().ok_or("missing price")?;
        let expected_usd = 1.1 * local_pv;
        assert!((converted.price().ok_or("missing price")? - expected_usd).abs() < 1e-8);
        assert!((sensitivity(&converted, "EUR/USD")? - local_pv).abs() < 1e-8);
        assert!(
            1.1f64
                .mul_add(
                    -sensitivity(&local, "ESTR_ZERO")?,
                    sensitivity(&converted, "ESTR_ZERO")?
                )
                .abs()
                < 1e-8
        );
        assert_eq!(
            converted
                .cashflows()
                .ok_or("missing cashflows")?
                .currencies(),
            local.cashflows().ok_or("missing cashflows")?.currencies()
        );
        assert_eq!(
            converted.cashflows().ok_or("missing cashflows")?.amounts(),
            local.cashflows().ok_or("missing cashflows")?.amounts()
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
        let mut fx = FXStore::new();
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
        let local = 104_000.0f64.mul_add((-0.03_f64).exp(), -100_000.0);
        assert!(
            1.1f64
                .mul_add(
                    -local,
                    result
                        .price()
                        .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?
                )
                .abs()
                < 1e-8
        );
        assert!((sensitivity(&result, "EUR/USD")? - local).abs() < 1e-8);
        assert!(
            f64::mul_add(
                1.1 * 104_000.0,
                (-0.03_f64).exp(),
                sensitivity(&result, "ESTR_ZERO")?
            )
            .abs()
                < 1e-7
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
        let domestic = self::context(Currency::EUR, FXStore::new());
        let local_fair = self::pricer()
            .evaluate(&trade, &[Request::FairRate(0)], &domestic)?
            .fair_rate();
        let converted_fair = pricer
            .evaluate(&trade, &[Request::FairRate(0)], &context)?
            .fair_rate();
        assert!(
            (local_fair.unwrap_or_default() - converted_fair.unwrap_or_default()).abs() < 1e-12
        );
        // Both deposits are priced in USD before their values are added.
        let mut totals = PortfolioAccumulator::new(&requests)?;
        totals.accumulate_trade_result(&result)?;
        let second = pricer.evaluate(&self::trade()?, totals.requests(), &context)?;
        totals.accumulate_trade_result(&second)?;
        let total = totals.into_evaluation_results("TEST-PORTFOLIO".into())?;
        assert!(
            2.2f64
                .mul_add(
                    -local,
                    total
                        .price()
                        .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?
                )
                .abs()
                < 1e-8
        );
        let evaluator = Evaluator::new(HashMap::from([(
            TypeId::of::<FixedRateDepositTrade<Recorded>>(),
            Box::new(pricer) as Box<dyn ErasedPricer>,
        )]));
        let erased = evaluator.evaluate(&trade, &requests, &context)?;
        assert!(
            1.1f64
                .mul_add(
                    -local,
                    erased
                        .price()
                        .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?
                )
                .abs()
                < 1e-8
        );
        Ok(())
    }

    #[test]
    fn native_conversion_uses_inverse_and_original_triangulated_spot_pillars() -> Result<()> {
        let trade = trade()?;
        let pricer = pricer();
        let local = 104_000.0f64.mul_add((-0.03_f64).exp(), -100_000.0);
        let mut inverse = FXStore::new();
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
        let mut triangulated = FXStore::new();
        triangulated.add_fx_rate(Currency::EUR, Currency::GBP, Recorded::new(0.8));
        triangulated.add_fx_rate(Currency::GBP, Currency::USD, Recorded::new(1.375));
        let result = pricer.evaluate(
            &trade,
            &[Request::Value, Request::Sensitivities],
            &context(Currency::USD, triangulated),
        )?;
        assert!(
            1.1f64
                .mul_add(
                    -local,
                    result
                        .price()
                        .ok_or_else(|| QSError::ValueNotSetErr("PV".into()))?
                )
                .abs()
                < 1e-8
        );
        assert!(
            local
                .mul_add(-1.375, sensitivity(&result, "EUR/GBP")?)
                .abs()
                < 1e-8
        );
        assert!(local.mul_add(-0.8, sensitivity(&result, "GBP/USD")?).abs() < 1e-8);
        Ok(())
    }

    #[test]
    fn native_same_currency_needs_no_fx_and_missing_conversion_paths_fail() -> Result<()> {
        let trade = trade()?;
        let domestic = context(Currency::EUR, FXStore::new());
        let local = pricer().evaluate(&trade, &[Request::Value], &domestic)?;
        assert!(local.price().is_some());
        let foreign = context(Currency::USD, FXStore::new());
        assert!(pricer()
            .evaluate(&trade, &[Request::Value], &foreign)
            .is_err());
        Ok(())
    }

    #[test]
    fn native_fx_requests_keep_original_spot_observation_labels() -> Result<()> {
        let mut fx = FXStore::new();
        fx.add_fx_rate(Currency::EUR, Currency::GBP, Recorded::new(0.8));
        fx.add_fx_rate(Currency::GBP, Currency::USD, Recorded::new(1.375));
        let context = context(Currency::USD, fx);
        let data = context.handle_request(
            &MarketDataRequest::default().with_fx_request(vec![FXRequest::single(Currency::EUR)]),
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
    use std::sync::{Arc, Barrier};

    use super::DiscountedCashflowPricer;
    use crate::{
        ad::{recorded::Recorded, recording::Recording},
        core::{
            collateral::{DiscountPolicy, Discountable, SingleCurveCSADiscountPolicy},
            evaluation::evaluationresults::EvaluationResults,
            makeinstrument::{
                test_support::{market, p, reference},
                MakeInstrument,
            },
            marketdatahandling::{marketdata::MarketDataProvider, marketview::MarketView},
            pricer::Pricer,
            request::{LegsProvider, Request},
            trade::Side,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::{
            cashflows::{cashflowtype::CashflowType, leg::Leg},
            rates::{
                makeswap::MakeSwap,
                swap::{Swap, SwapTrade},
            },
        },
        quotes::{fixingstore::FixingStore, quotestore::QuoteStore, scenario::Scenario},
        time::{date::Date, enums::Frequency},
        utils::errors::{QSError, Result},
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
    struct SynchronizedDiscount(Arc<Barrier>);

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
        barrier: Arc<Barrier>,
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
    fn concurrent_swap_valuations_keep_projections_and_risk_local() -> crate::TestResult {
        let trade = swap_trade()?;
        let rates = [0.02, 0.06];
        let barrier = Arc::new(Barrier::new(2));
        let concurrent = std::thread::scope(|scope| {
            let workers = rates.map(|rate| {
                let shared_trade = &trade;
                let sync = Arc::clone(&barrier);
                scope.spawn(move || price_swap(shared_trade, rate, sync))
            });
            workers.map(std::thread::ScopedJoinHandle::join)
        });
        let mut prices = Vec::new();
        for (rate, actual) in rates.into_iter().zip(concurrent) {
            let actual = actual.map_err(|_| "Swap valuation worker panicked")??;
            let isolated = price_swap(&swap_trade()?, rate, Arc::new(Barrier::new(1)))?;
            assert_eq!(actual.price(), isolated.price());
            assert_eq!(actual.accrued_amount(), isolated.accrued_amount());
            let actual_risk = actual.sensitivities().ok_or("risk")?;
            let isolated_risk = isolated.sensitivities().ok_or("risk")?;
            assert_ne!(actual_risk.exposure(), [0.0_f64; 0]);
            assert_eq!(
                actual_risk.instrument_keys(),
                isolated_risk.instrument_keys()
            );
            assert_eq!(actual_risk.exposure(), isolated_risk.exposure());
            assert_eq!(
                actual.cashflows().ok_or("flows")?.fixing(),
                isolated.cashflows().ok_or("flows")?.fixing()
            );
            prices.push(actual.price().ok_or("PV")?);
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
