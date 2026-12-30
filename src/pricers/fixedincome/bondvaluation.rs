//! Bond pricing, quote anchoring, settlement and request handling.

use std::collections::HashSet;

use crate::{
    ad::{scalar::Scalar, Recorded, Recording},
    core::{
        collateral::{DiscountPolicy, Discountable},
        evaluationresults::{EvaluationResults, SensitivityMap},
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            fixingrequest::FixingRequest,
            forwardraterequest::ForwardRateRequest,
            fxrequest::FXRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
        },
        pricer::Pricer,
        pricerconfiguration::InstrumentType,
        pricerstate::PricerState,
        request::{accrued_amount, HandleAccruedAmount, HandleCashflows, LegsProvider, Request},
    },
    indices::marketindex::MarketIndex,
    instruments::{
        cashflows::{cashflow::Cashflow, cashflowtype::CashflowType, leg::Leg},
        fixedincome::{
            bondpricinganchor::BondPricingAnchor, bondterms::BondTerms,
            callschedule::CallScheduleEntry,
        },
    },
    pricers::fixedincome::bondanalytics::{
        bracketed_root, quoted_dirty_price, solve_yield, yield_price_and_derivative, BondRoot,
    },
    rates::yieldtermstructure::{
        interestratestermstructure::InterestRatesTermStructure, primalcurve::PrimalCurve,
    },
    time::{date::Date, daycounter::DayCounter},
    utils::errors::{QSError, Result},
};

/// Resolves the bond leg discount index through the required discount policy.
fn discount_index(
    policy: Option<&dyn DiscountPolicy>,
    trade: &impl BondTerms<Recorded>,
) -> Result<MarketIndex> {
    policy
        .ok_or_else(|| QSError::ValueNotSetErr("Bond discount policy".into()))?
        .accept(trade.bond_leg())
}

/// Coupon or principal payment in the bond currency after resolving any fixing.
#[derive(Clone, Copy)]
pub struct ResolvedCashflow<T> {
    payment_date: Date,
    amount: T,
}

impl<T: Scalar> ResolvedCashflow<T> {
    /// Associates an amount in the bond currency with its contractual payment date.
    pub const fn new(payment_date: Date, amount: T) -> Self {
        Self {
            payment_date,
            amount,
        }
    }

    /// Returns the contractual payment date.
    pub const fn payment_date(&self) -> Date {
        self.payment_date
    }

    /// Returns the payment before discounting or applying the trade direction.
    pub const fn amount(&self) -> T {
        self.amount
    }
}

pub struct BondState {
    value: Option<Recorded>,
    market_data: Option<MarketData>,
    legs: Vec<Leg<Recorded>>,
    evaluation_date: Date,
    settlement_date: Date,
    discount_index: MarketIndex,
    spread_day_counter: DayCounter,
    resolved_spread: f64,
    spread_node: Option<Recorded>,
    spread_label: String,
}

impl PricerState for BondState {
    fn get_market_data_reponse(&self) -> Option<&MarketData> {
        self.market_data.as_ref()
    }

    fn get_market_data_reponse_mut(&mut self) -> Option<&mut MarketData> {
        self.market_data.as_mut()
    }
}

impl LegsProvider<Recorded> for BondState {
    /// Returns the trade legs used by the existing cashflow valuation.
    fn legs(&self) -> &[Leg<Recorded>] {
        &self.legs
    }
}

/// Clones a contractual leg and installs historical or projected fixings on
/// every floating coupon.
fn resolve_leg<T: Scalar + From<Recorded>>(
    leg: &Leg<T>,
    market_data: &MarketData,
    evaluation_date: Date,
    window: Option<(Date, Date)>,
) -> Result<Leg<T>> {
    let mut resolved = leg.clone();
    for cashflow in resolved.cashflows_mut() {
        let (index, start, end, fixing_date) = match cashflow {
            CashflowType::FloatingRateCoupon(coupon) => (
                coupon.market_index().clone(),
                coupon.accrual_start_date(),
                coupon.accrual_end_date(),
                coupon.fixing_date(),
            ),
            CashflowType::OptionEmbeddedCoupon(coupon) => (
                coupon.market_index().clone(),
                coupon.accrual_start_date(),
                coupon.accrual_end_date(),
                coupon.fixing_date(),
            ),
            _ => continue,
        };
        if window.is_some_and(|(left, right)| left == right || right <= start || left >= end) {
            continue;
        }
        let fixing = match cashflow {
            CashflowType::FloatingRateCoupon(coupon)
                if coupon.overnight_conventions().is_some() =>
            {
                let curve = market_data
                    .constructed_elements()
                    .discount_curve(&index)
                    .ok_or_else(|| {
                        QSError::NotFoundErr(format!("Forward curve not found for {index}"))
                    })?
                    .curve();
                coupon.overnight_rate_with_fixing_policy(
                    evaluation_date,
                    market_data.anchor_fixings(),
                    |date| curve.discount_factor(date).map(T::from),
                    |date| {
                        Ok(market_data
                            .fixings()
                            .get(&index)
                            .and_then(|fixings| fixings.get(&date))
                            .copied())
                    },
                )?
            }
            _ => T::from(
                ForwardRateRequest::new(index, fixing_date)
                    .with_start_date(start)
                    .with_end_date(end)
                    .resolve_index_rate(
                        market_data,
                        evaluation_date,
                        market_data.anchor_fixings(),
                    )?,
            ),
        };
        match cashflow {
            CashflowType::FloatingRateCoupon(coupon) => coupon.set_fixing(fixing),
            CashflowType::OptionEmbeddedCoupon(coupon) => coupon.set_fixing(fixing),
            _ => {}
        }
    }
    Ok(resolved)
}

/// Resolves contractual earned interest without quote solving or a pricing model.
fn bond_accrued_amount(
    trade: &impl BondTerms<Recorded>,
    market_data: &MarketData,
    evaluation_date: Date,
    start: Date,
    end: Date,
) -> Result<f64> {
    let leg: Leg<f64> = trade
        .bond_leg()
        .clone()
        .with_side(trade.position_side())
        .into();
    let resolved = resolve_leg(&leg, market_data, evaluation_date, Some((start, end)))?;
    accrued_amount(&[resolved], Some(market_data), start, end)
}

impl<E: BondPricingEngine, T: BondTerms<Recorded>> HandleAccruedAmount<T, BondState> for E {
    fn handle_accrued_amount(
        &self,
        trade: &T,
        state: &mut BondState,
        start: Date,
        end: Date,
    ) -> Result<f64> {
        let market = state
            .market_data
            .as_ref()
            .ok_or_else(|| QSError::ValueNotSetErr("Bond market data".into()))?;
        bond_accrued_amount(trade, market, state.evaluation_date, start, end)
    }
}

/// Collects resolved coupons and redemptions strictly after settlement.
fn remaining_cashflows(
    leg: &Leg<Recorded>,
    settlement_date: Date,
) -> Result<Vec<ResolvedCashflow<Recorded>>> {
    let mut cashflows = Vec::new();
    for cashflow in leg.cashflows() {
        let resolved = match cashflow {
            CashflowType::FixedRateCoupon(coupon) if coupon.payment_date() > settlement_date => {
                Some(ResolvedCashflow::new(coupon.payment_date(), coupon.amount()?))
            }
            CashflowType::FloatingRateCoupon(coupon)
                if coupon.payment_date() > settlement_date =>
            {
                Some(ResolvedCashflow::new(coupon.payment_date(), coupon.amount()?))
            }
            CashflowType::OptionEmbeddedCoupon(coupon)
                if coupon.payment_date() > settlement_date =>
            {
                Some(ResolvedCashflow::new(coupon.payment_date(), coupon.amount()?))
            }
            CashflowType::Redemption(redemption) if redemption.payment_date() > settlement_date => {
                Some(ResolvedCashflow::new(redemption.payment_date(), Recorded::scalar(redemption.amount()?)))
            }
            CashflowType::FixedRateCoupon(_)
            | CashflowType::FloatingRateCoupon(_)
            | CashflowType::OptionEmbeddedCoupon(_)
            | CashflowType::Redemption(_)
            | CashflowType::Disbursement(_) => None,
            _ => {
                return Err(QSError::InvalidValueErr(
                    "Bond pricing engines support fixed, floating, capped/floored coupons and redemptions only".into(),
                ))
            }
        };
        if let Some(resolved) = resolved {
            cashflows.push(resolved);
        }
    }
    if cashflows.is_empty() {
        return Err(QSError::InvalidValueErr(
            "Bond has no cashflows after settlement".into(),
        ));
    }
    cashflows.sort_by_key(|cashflow| cashflow.payment_date);
    Ok(cashflows)
}

/// Sums principal redemptions that remain outstanding after settlement.
fn outstanding_principal(leg: &Leg<Recorded>, settlement_date: Date) -> Result<f64> {
    let principal = leg
        .cashflows()
        .iter()
        .filter_map(|cashflow| match cashflow {
            CashflowType::Redemption(redemption) if redemption.payment_date() > settlement_date => {
                Some(redemption.amount())
            }
            _ => None,
        })
        .try_fold(0.0, |total, amount| amount.map(|value| total + value))?;
    if principal <= 0.0 {
        return Err(QSError::InvalidValueErr(
            "Bond has no outstanding principal after settlement".into(),
        ));
    }
    Ok(principal)
}

/// Engine-specific preparation and valuation. Analytics do not dispatch by method.
pub trait BondPricingEngine: Pricer<Policy = dyn DiscountPolicy> {
    const INSTRUMENT_TYPE: InstrumentType;
    type Model<T: Scalar>;
    /// Loads the market inputs and scalar model required by this engine.
    fn prepare(
        &self,
        trade: &impl BondTerms<Recorded>,
        discount_index: &MarketIndex,
        context: &impl MarketDataProvider,
    ) -> Result<(MarketData, Self::Model<f64>)>;
    /// Rebuilds the prepared model with differentiable parameters for valuation risk.
    fn ad_model(
        &self,
        model: &Self::Model<f64>,
        market: &MarketData,
    ) -> Result<Self::Model<Recorded>>;
    /// Solves for a price-implied spread. Engines can prepare a solve-local
    /// objective when their setup is independent of the trial spread.
    fn implied_spread(
        &self,
        model: &Self::Model<f64>,
        valuation: &BondValuation<'_, f64>,
        target: f64,
    ) -> Result<f64> {
        bracketed_root(BondRoot::Spread, target, |spread| {
            self.value(model, valuation, spread)
        })
    }

    /// Values the resolved bond cashflows and issuer calls with the supplied model and spread.
    fn value<T: Scalar>(
        &self,
        model: &Self::Model<T>,
        valuation: &BondValuation<'_, T>,
        spread: T,
    ) -> Result<T>;
}

/// Remaining contractual payments and market inputs for one bond valuation.
pub struct BondValuation<'a, T: Scalar> {
    curve: &'a dyn InterestRatesTermStructure<T>,
    cashflows: &'a [ResolvedCashflow<T>],
    leg: &'a Leg<Recorded>,
    units: f64,
    calls: &'a [CallScheduleEntry],
    reference_date: Date,
    spread_day_counter: DayCounter,
}

impl<T: Scalar> BondValuation<'_, T> {
    /// Returns the discount curve selected by the trade's collateral policy.
    pub const fn curve(&self) -> &dyn InterestRatesTermStructure<T> {
        self.curve
    }

    /// Returns the contractual cashflows remaining after settlement.
    pub const fn cashflows(&self) -> &[ResolvedCashflow<T>] {
        self.cashflows
    }

    /// Returns the payment leg used to determine remaining principal at exercise.
    pub const fn leg(&self) -> &Leg<Recorded> {
        self.leg
    }

    /// Returns the face amount to which the quoted call price applies.
    pub const fn units(&self) -> f64 {
        self.units
    }

    /// Returns the issuer's exercise schedule.
    pub const fn calls(&self) -> &[CallScheduleEntry] {
        self.calls
    }

    /// Returns the date at which the discounted payments are valued.
    pub const fn reference_date(&self) -> Date {
        self.reference_date
    }

    /// Discounts contractual cashflows for a bond without issuer exercise.
    pub fn discounted_value(&self, spread: T) -> Result<T> {
        let reference_discount = self.curve.discount_factor(self.reference_date)?;
        if reference_discount.value() <= 0.0 {
            return Err(QSError::InvalidValueErr(
                "Discount factor at valuation date must be positive".into(),
            ));
        }
        self.cashflows
            .iter()
            .try_fold(T::zero(), |value, cashflow| {
                let time = self
                    .spread_day_counter
                    .year_fraction(self.reference_date, cashflow.payment_date);
                let discount = self
                    .curve
                    .discount_factor(cashflow.payment_date)?
                    .div_val(reference_discount);
                let spread_discount = spread.mul_val(T::scalar(-time)).exp();
                let discounted_amount = cashflow.amount.mul_val(discount).mul_val(spread_discount);
                Ok(value.add_val(discounted_amount))
            })
    }
}

impl BondState {
    /// Requests contractual discount/forward curves and past coupon fixings.
    pub fn contractual_market_request(
        trade: &impl BondTerms<Recorded>,
        discount_index: Option<&MarketIndex>,
        evaluation_date: Date,
        anchor_fixings: bool,
        window: Option<(Date, Date)>,
    ) -> Result<MarketDataRequest> {
        let mut indices = HashSet::new();
        let mut elements = Vec::new();
        if let Some(index) = discount_index {
            indices.insert(index.clone());
            elements.push(ConstructedElementRequest::DiscountCurve {
                market_index: index.clone(),
            });
        }
        let mut fixings = Vec::new();
        for cashflow in trade.bond_leg().cashflows() {
            let (index, start, end, fixing_date) = match cashflow {
                CashflowType::FloatingRateCoupon(coupon) => (
                    coupon.market_index(),
                    coupon.accrual_start_date(),
                    coupon.accrual_end_date(),
                    coupon.fixing_date(),
                ),
                CashflowType::OptionEmbeddedCoupon(coupon) => (
                    coupon.market_index(),
                    coupon.accrual_start_date(),
                    coupon.accrual_end_date(),
                    coupon.fixing_date(),
                ),
                _ => continue,
            };
            if window.is_some_and(|(left, right)| left == right || right <= start || left >= end) {
                continue;
            }
            if indices.insert(index.clone()) {
                elements.push(ConstructedElementRequest::DiscountCurve {
                    market_index: index.clone(),
                });
            }
            if let CashflowType::FloatingRateCoupon(coupon) = cashflow {
                fixings.extend(coupon.rate_fixing_requests(
                    index,
                    evaluation_date,
                    anchor_fixings,
                )?);
            } else {
                fixings.extend(FixingRequest::for_rate(
                    index,
                    fixing_date,
                    evaluation_date,
                    anchor_fixings,
                ));
            }
        }
        Ok(MarketDataRequest::default()
            .with_constructed_elements_request(elements)
            .with_fixings_request(fixings)
            .with_fx_request(vec![FXRequest::single(trade.bond_leg().currency())]))
    }
}

/// Records the engine valuation and the trade's spread as an independent risk factor.
fn build_ad_value<E: BondPricingEngine>(
    engine: &E,
    trade: &impl BondTerms<Recorded>,
    state: &mut BondState,
    model: &E::Model<f64>,
) -> Result<f64> {
    Recording::start();
    Recording::checkpoint();
    let result = (|| {
        state.register_pillars()?;
        let market = state
            .market_data
            .as_mut()
            .ok_or_else(|| QSError::ValueNotSetErr("Bond market data".into()))?;
        let mut cubes: Vec<_> = market
            .constructed_elements_mut()
            .volatility_cubes_mut()
            .iter_mut()
            .collect();
        cubes.sort_by_cached_key(|(index, _)| index.to_string());
        for (_, cube) in cubes {
            cube.cube_mut().register_pillars();
        }
        let ad_model = engine.ad_model(model, market)?;
        let spread = Recorded::new(state.resolved_spread);
        let resolved_leg = resolve_leg(trade.bond_leg(), market, state.evaluation_date, None)?;
        let cashflows = remaining_cashflows(&resolved_leg, state.settlement_date)?;
        let curve = market
            .constructed_elements()
            .discount_curve(&state.discount_index)
            .ok_or_else(|| QSError::NotFoundErr("Bond discount curve".into()))?
            .curve();
        let valuation = BondValuation {
            curve: &*curve,
            cashflows: &cashflows,
            leg: &resolved_leg,
            units: trade.units(),
            calls: trade.call_schedule(),
            reference_date: state.evaluation_date,
            spread_day_counter: state.spread_day_counter,
        };
        let value = engine
            .value(&ad_model, &valuation, spread)?
            .mul_val(Recorded::scalar(trade.position_side().sign()));
        drop(curve);
        state.legs = vec![resolved_leg.with_side(trade.position_side())];
        let source = trade.bond_leg().currency();
        let value = if let Some(target) = state
            .get_market_data_reponse()
            .and_then(MarketData::base_currency)
            .filter(|target| *target != source)
        {
            value * state.get_exchange_rate(source, target)?
        } else {
            value
        };
        state.value = Some(value);
        state.spread_node = Some(spread);
        Ok(value.value())
    })();
    Recording::stop();
    result
}
/// Collects curve-pillar adjoints and the OAS or Z-spread derivative in one
/// aggregated sensitivity table.
fn sensitivities(state: &BondState) -> Result<SensitivityMap> {
    let value = state
        .value
        .ok_or_else(|| QSError::ValueNotSetErr("Bond PV".into()))?;
    value.differentiate_accumulating()?;

    let mut labels = Vec::new();
    let mut exposures = Vec::new();
    let elements = state
        .market_data
        .as_ref()
        .ok_or_else(|| QSError::ValueNotSetErr("Bond market data".into()))?
        .constructed_elements();
    for element in elements.discount_curves().values() {
        for (label, pillar) in element.curve().pillars().into_iter().flatten() {
            labels.push(label);
            exposures.push(
                pillar
                    .derivative()
                    .map_or(0.0, |derivative| derivative.value()),
            );
        }
    }
    for element in elements.volatility_surfaces().values() {
        for (label, pillar) in element.surface().pillars().into_iter().flatten() {
            labels.push(label);
            exposures.push(pillar.derivative()?.value());
        }
    }
    for element in elements.volatility_cubes().values() {
        for (label, pillar) in element.cube().pillars().into_iter().flatten() {
            labels.push(label);
            exposures.push(pillar.derivative()?.value());
        }
    }
    let spread = state
        .spread_node
        .ok_or_else(|| QSError::ValueNotSetErr("Bond spread risk factor".into()))?;
    labels.push(state.spread_label.clone());
    exposures.push(spread.derivative()?.value());
    for (label, exposure) in state.get_fx_sensitivities()? {
        labels.push(label);
        exposures.push(exposure);
    }
    SensitivityMap::default()
        .with_instrument_keys(&labels)
        .with_exposure(&exposures)
        .aggregate()
}

impl BondState {
    /// Runs quote conversion, spread solving, valuation, analytics, and risk for
    /// the selected bond pricing engine.
    #[allow(clippy::too_many_lines)]
    pub fn evaluate<E, T>(
        engine: &E,
        trade: &T,
        requests: &[Request],
        context: &impl MarketDataProvider,
    ) -> Result<EvaluationResults>
    where
        T: BondTerms<Recorded>,
        E: BondPricingEngine + HandleCashflows<T, Self>,
    {
        let callable = !trade.call_schedule().is_empty();
        let supported: Vec<Request> = requests
            .iter()
            .copied()
            .filter(|request| match request {
                Request::Value
                | Request::Sensitivities
                | Request::Cashflows(_)
                | Request::AccruedAmount(_, _) => true,
                Request::YieldToMaturity | Request::ModifiedDuration => {
                    E::INSTRUMENT_TYPE == InstrumentType::FixedRateBond
                }
                Request::OAS => callable,
                Request::ZSpread => !callable,
                Request::FairRate(_) => false,
            })
            .collect();
        let requests = supported.as_slice();
        Request::validate(requests)?;
        if requests.is_empty() {
            return Ok(EvaluationResults::new(
                context.evaluation_date(),
                trade.bond_identifier(),
            ));
        }
        if let [Request::AccruedAmount(start, end)] = requests {
            let evaluation_date = context.evaluation_date();
            let request = Self::contractual_market_request(
                trade,
                None,
                evaluation_date,
                context.anchor_fixings(),
                Some((*start, *end)),
            )?;
            let market = context
                .handle_request(&request)?
                .with_anchor_fixings(context.anchor_fixings());
            return Ok(
                EvaluationResults::new(evaluation_date, trade.bond_identifier())
                    .with_accrued_amount(bond_accrued_amount(
                        trade,
                        &market,
                        evaluation_date,
                        *start,
                        *end,
                    )?),
            );
        }
        let anchor = trade.pricing_anchor();
        anchor.validate()?;
        if callable && matches!(anchor, BondPricingAnchor::ZSpread(_)) {
            return Err(QSError::InvalidValueErr(
                "An issuer-call bond must be anchored by clean price, dirty price, or OAS".into(),
            ));
        }
        if !callable && matches!(anchor, BondPricingAnchor::OAS(_)) {
            return Err(QSError::InvalidValueErr(
                "OAS requires a bond with an issuer call schedule".into(),
            ));
        }
        let evaluation_date = context.evaluation_date();
        let settlement_date = trade.settlement_date().unwrap_or(evaluation_date);
        if settlement_date < evaluation_date {
            return Err(QSError::InvalidValueErr(
                "Bond settlement date cannot precede the evaluation date".into(),
            ));
        }
        if callable && settlement_date != evaluation_date {
            return Err(QSError::InvalidValueErr(
                "Callable-bond lattice settlement must equal the context evaluation date".into(),
            ));
        }

        let discount_index = discount_index(engine.discount_policy(), trade)?;
        let (market_data, model) = engine.prepare(trade, &discount_index, context)?;
        let market_data = market_data.with_anchor_fixings(context.anchor_fixings());
        let element = market_data
            .constructed_elements()
            .discount_curve(&discount_index)
            .ok_or_else(|| {
                QSError::NotFoundErr(format!(
                    "Discount curve not found for index {discount_index}"
                ))
            })?;
        let curve = element.curve();
        let spread_day_counter = trade
            .spread_day_counter()
            .or_else(|| curve.day_counter())
            .ok_or_else(|| {
                QSError::ValueNotSetErr(format!(
                    "Spread day count missing on bond {} and discount curve {discount_index}",
                    trade.bond_identifier()
                ))
            })?;
        let resolved_leg = resolve_leg(trade.bond_leg(), &market_data, evaluation_date, None)?;
        let resolved_cashflows = remaining_cashflows(&resolved_leg, settlement_date)?;
        let cashflows = resolved_cashflows
            .iter()
            .map(|cashflow| ResolvedCashflow::new(cashflow.payment_date, cashflow.amount.value()))
            .collect::<Vec<_>>();
        let primal_curve = PrimalCurve::new(&*curve);
        let valuation = BondValuation {
            curve: &primal_curve,
            cashflows: &cashflows,
            leg: &resolved_leg,
            units: trade.units(),
            calls: trade.call_schedule(),
            reference_date: settlement_date,
            spread_day_counter,
        };
        let principal = outstanding_principal(&resolved_leg, settlement_date)?;
        let dirty_quote = quoted_dirty_price(
            anchor,
            &resolved_leg,
            trade.units(),
            settlement_date,
            principal,
        )?;
        let target_settlement_value = dirty_quote.map(|price| price * principal / trade.units());
        let resolved_spread = match anchor {
            BondPricingAnchor::CleanPrice(_) | BondPricingAnchor::DirtyPrice(_) => {
                let target = target_settlement_value
                    .ok_or_else(|| QSError::ValueNotSetErr("Dirty settlement value".into()))?;
                engine.implied_spread(&model, &valuation, target)?
            }
            BondPricingAnchor::ZSpread(spread) | BondPricingAnchor::OAS(spread) => spread,
        };
        let model_settlement_value = engine.value(&model, &valuation, resolved_spread)?;
        let needs_yield = requests.iter().any(|request| {
            matches!(
                request,
                Request::YieldToMaturity | Request::ModifiedDuration
            )
        });
        let rate_definition = needs_yield
            .then(|| trade.yield_rate_definition())
            .transpose()?;
        drop(curve);

        let identifier = trade.bond_identifier();
        let mut state = Self {
            value: None,
            market_data: Some(market_data),
            legs: vec![trade.bond_leg().clone()],
            evaluation_date,
            settlement_date,
            discount_index,
            spread_day_counter,
            resolved_spread,
            spread_node: None,
            spread_label: if callable {
                format!("{identifier}.OAS")
            } else {
                format!("{identifier}.ZSpread")
            },
        };
        let value = build_ad_value(engine, trade, &mut state, &model)?;

        let yield_to_maturity = needs_yield
            .then(|| {
                solve_yield(
                    &cashflows,
                    settlement_date,
                    rate_definition.ok_or_else(|| {
                        QSError::ValueNotSetErr("Fixed bond rate definition".into())
                    })?,
                    model_settlement_value,
                )
            })
            .transpose()?;

        let mut results = EvaluationResults::new(evaluation_date, identifier);
        for request in Request::distinct(requests) {
            match request {
                Request::Value => results = results.with_price(value),
                Request::YieldToMaturity => {
                    results = results.with_ytm(
                        yield_to_maturity
                            .ok_or_else(|| QSError::ValueNotSetErr("Yield to maturity".into()))?,
                    );
                }
                Request::ModifiedDuration => {
                    let yield_rate = yield_to_maturity
                        .ok_or_else(|| QSError::ValueNotSetErr("Yield to maturity".into()))?;
                    let (yield_price, derivative) = yield_price_and_derivative(
                        &cashflows,
                        settlement_date,
                        rate_definition.ok_or_else(|| {
                            QSError::ValueNotSetErr("Fixed bond rate definition".into())
                        })?,
                        yield_rate,
                    )?;
                    if yield_price.abs() < f64::EPSILON {
                        return Err(QSError::InvalidValueErr(
                            "Cannot compute duration for a zero bond price".into(),
                        ));
                    }
                    results = results.with_modified_duration(-derivative / yield_price);
                }
                Request::ZSpread => results = results.with_z_spread(resolved_spread),
                Request::OAS => results = results.with_oas(resolved_spread),
                Request::Sensitivities => {
                    results = results.with_sensitivities(sensitivities(&state)?);
                }
                Request::Cashflows(from_evaluation_date) => {
                    results = results.with_cashflows(
                        engine
                            .handle_cashflows(trade, &mut state)?
                            .with_payment_cutoff(from_evaluation_date.then_some(evaluation_date)),
                    );
                }
                Request::AccruedAmount(start, end) => {
                    results = results.with_accrued_amount(
                        engine.handle_accrued_amount(trade, &mut state, *start, *end)?,
                    );
                }
                Request::FairRate(_) => {}
            }
        }
        Ok(results)
    }

    /// Requests contractual curves and the engine configuration. Evaluation adds
    /// historical fixings and any dependencies required by model preparation.
    pub fn market_data_request<E: BondPricingEngine>(
        engine: &E,
        trade: &impl BondTerms<Recorded>,
    ) -> Option<MarketDataRequest> {
        let index = discount_index(engine.discount_policy(), trade).ok()?;
        let mut indices = HashSet::from([index.clone()]);
        let mut elements = vec![ConstructedElementRequest::DiscountCurve {
            market_index: index,
        }];
        for cashflow in trade.bond_leg().cashflows() {
            let coupon_index = match cashflow {
                CashflowType::FloatingRateCoupon(coupon) => Some(coupon.market_index()),
                CashflowType::OptionEmbeddedCoupon(coupon) => Some(coupon.market_index()),
                _ => None,
            };
            if let Some(coupon_index) = coupon_index {
                if indices.insert(coupon_index.clone()) {
                    elements.push(ConstructedElementRequest::DiscountCurve {
                        market_index: coupon_index.clone(),
                    });
                }
            }
        }
        let mut request = MarketDataRequest::default().with_constructed_elements_request(elements);
        if !trade.call_schedule().is_empty() {
            request = request.with_pricer_configuration_request(vec![E::INSTRUMENT_TYPE]);
        }
        request = request.with_fx_request(vec![FXRequest::single(trade.bond_leg().currency())]);
        Some(request)
    }
}
