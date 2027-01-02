//! Prices a credit default swap from survival probabilities and discount factors.
//!
//! The protection buyer receives the loss given default and pays a running
//! premium. The model discounts each period's expected loss at its payment
//! date and assumes half a period of premium accrues on default. A discount
//! policy can select the collateral curve used for both legs.
//!
//! [`Side::LongReceive`](crate::core::trade::Side::LongReceive) buys protection.
//! Value equals signed notional times the difference between protection and
//! premium per unit notional. Spreads are annual decimals, so `0.01` represents
//! 100 basis points. A recovery fraction of `0.4` means 40% of face value.

use std::collections::HashSet;

use crate::{
    ad::{recorded::Recorded, recording::Recording, scalar::Scalar},
    core::{
        collateral::{DiscountPolicy, Discountable},
        evaluation::{evaluationresults::EvaluationResults, sensitivitymap::SensitivityMap},
        instrument::Instrument,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            marketrequesttypes::fxrequest::FXRequest,
        },
        pricer::Pricer,
        pricerstate::PricerState,
        request::{HandleFairRate, HandleSensitivities, HandleValue, Request},
        trade::Trade,
    },
    instruments::credit::creditdefaultswap::CDSTrade,
    time::{date::Date, schedule::MakeSchedule},
    utils::errors::{QSError, Result},
};

/// Prices a credit default swap using survival probabilities from a
/// bootstrapped credit curve.
pub struct CDSPricer {
    discount_policy: Option<Box<dyn DiscountPolicy>>,
}

impl CDSPricer {
    /// Creates a new [`CDSPricer`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            discount_policy: None,
        }
    }
}

impl Default for CDSPricer {
    fn default() -> Self {
        Self::new()
    }
}

/// State for CDS pricing.
#[derive(Default)]
struct CDSState {
    value: Option<Recorded>,
    market_data: Option<MarketData>,
}

impl PricerState for CDSState {
    fn get_market_data_reponse(&self) -> Option<&MarketData> {
        self.market_data.as_ref()
    }

    fn get_market_data_reponse_mut(&mut self) -> Option<&mut MarketData> {
        self.market_data.as_mut()
    }
}

impl CDSPricer {
    /// Selects the policy discount curve or the CDS contract discount index.
    fn resolve_discount_index(
        &self,
        trade: &CDSTrade,
    ) -> Result<crate::indices::marketindex::MarketIndex> {
        let cds = trade.instrument();
        self.discount_policy.as_ref().map_or_else(
            || Ok(cds.discount_index().clone()),
            |policy| policy.accept(cds),
        )
    }

    /// Computes the premium annuity (risky PV01 including accrual-on-default,
    /// per unit spread) and protection leg PV (per unit notional) as AD values.
    fn legs(&self, trade: &CDSTrade, state: &CDSState) -> Result<(Recorded, Recorded)> {
        let cds = trade.instrument();
        let discount_index = self.resolve_discount_index(trade)?;
        let discount_curve = state.get_discount_curve_element(&discount_index)?;
        let credit_curve = state.get_credit_curve_element(cds.credit_index())?;

        let schedule = MakeSchedule::new(cds.start_date(), cds.maturity_date())
            .with_frequency(cds.premium_frequency())
            .build()?;

        let discount = discount_curve.curve();
        let credit = credit_curve.curve();
        let ref_date: Date = discount.reference_date();

        let mut annuity = Recorded::scalar(0.0);
        let mut protection = Recorded::scalar(0.0);
        let mut s_prev: Recorded = if schedule.dates()[0] > ref_date {
            credit.discount_factor(schedule.dates()[0])?
        } else {
            Recorded::scalar(1.0)
        };
        for w in schedule.dates().windows(2) {
            let (d0, d1) = (w[0], w[1]);
            if d1 <= ref_date {
                continue;
            }
            let delta = cds.day_counter().year_fraction(d0, d1);
            let df: Recorded = discount.discount_factor(d1)?;
            let s1: Recorded = credit.discount_factor(d1)?;
            let default_prob: Recorded = s_prev - s1;
            let period_annuity: Recorded =
                df * (s1 + default_prob * Recorded::scalar(0.5)) * Recorded::scalar(delta);
            annuity += period_annuity;
            protection += df * default_prob;
            s_prev = s1;
        }
        let lgd = Recorded::scalar(1.0 - cds.recovery());
        Ok((annuity, (protection * lgd)))
    }
}

impl HandleValue<CDSTrade, CDSState> for CDSPricer {
    fn handle_value(&self, trade: &CDSTrade, state: &mut CDSState) -> Result<f64> {
        let cds = trade.instrument();

        Recording::start();
        Recording::checkpoint();
        state.register_pillars()?;

        let (annuity, protection) = self.legs(trade, state)?;
        let premium: Recorded = annuity * Recorded::scalar(cds.spread());
        let sign = trade.side().sign();
        let value: Recorded = (protection - premium) * Recorded::scalar(sign * trade.notional());
        let source = Discountable::currency(cds);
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

        Recording::stop();
        Ok(value.value())
    }
}

impl HandleFairRate<CDSTrade, CDSState> for CDSPricer {
    fn handle_fair_rate(
        &self,
        trade: &CDSTrade,
        state: &mut CDSState,
        target: usize,
    ) -> Result<f64> {
        if target != 0 {
            return Err(QSError::InvalidValueErr(
                "Fair-rate target must be zero for this product".into(),
            ));
        }
        Recording::start();
        Recording::checkpoint();
        state.register_pillars()?;
        let (annuity, protection) = self.legs(trade, state)?;
        Recording::stop();
        // Restarting the capture invalidates any previously cached value node.
        state.value = None;
        if annuity.value().abs() < 1e-16 {
            return Err(QSError::InvalidValueErr(
                "CDS risky annuity is zero; cannot compute par spread".into(),
            ));
        }
        Ok(protection.value() / annuity.value())
    }
}

impl HandleSensitivities<CDSTrade, CDSState> for CDSPricer {
    fn handle_sensitivities(
        &self,
        trade: &CDSTrade,
        state: &mut CDSState,
    ) -> Result<SensitivityMap> {
        let value = if let Some(v) = state.value {
            v
        } else {
            let _ = self.handle_value(trade, state)?;
            state.value.ok_or_else(|| {
                QSError::UnexpectedErr(
                    "State does not contain price after value computation.".into(),
                )
            })?
        };

        value.differentiate_accumulating()?;

        let cds = trade.instrument();
        let discount_index = self.resolve_discount_index(trade)?;

        let mut ids = Vec::new();
        let mut exposures = Vec::new();

        // Discount curve sensitivities.
        for (label, pillar) in state
            .get_discount_curve_element(&discount_index)?
            .curve()
            .pillars()
            .unwrap_or_default()
        {
            ids.push(label);
            exposures.push(pillar.derivative()?.value());
        }

        // Credit curve sensitivities (to the CDS quotes via IFT).
        for (label, pillar) in state
            .get_credit_curve_element(cds.credit_index())?
            .curve()
            .pillars()
            .unwrap_or_default()
        {
            ids.push(label);
            exposures.push(pillar.derivative()?.value());
        }

        for (label, exposure) in state.get_fx_sensitivities()? {
            ids.push(label);
            exposures.push(exposure);
        }

        SensitivityMap::default()
            .with_instrument_keys(&ids)
            .with_exposure(&exposures)
            .aggregate()
    }
}

impl Pricer for CDSPricer {
    type Item = CDSTrade;
    type Policy = dyn DiscountPolicy;

    fn evaluate(
        &self,
        trade: &CDSTrade,
        requests: &[Request],
        ctx: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        let supported: Vec<Request> = requests
            .iter()
            .copied()
            .filter(|request| {
                matches!(
                    request,
                    Request::Value | Request::Sensitivities | Request::FairRate(_)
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

        let md_request = self
            .market_data_request(trade)
            .ok_or_else(|| QSError::InvalidValueErr("Missing market data request".into()))?;

        let mut results = EvaluationResults::new(eval_date, identifier);
        let mut state = CDSState {
            value: None,
            market_data: Some(ctx.handle_request(&md_request)?),
        };

        for request in Request::distinct(requests) {
            match request {
                Request::Value => {
                    let price = self.handle_value(trade, &mut state)?;
                    results = results.with_price(price);
                }
                Request::FairRate(target) => {
                    let fair_rate = self.handle_fair_rate(trade, &mut state, *target)?;
                    results = results.with_fair_rate(fair_rate);
                }
                Request::Sensitivities => {
                    let sensitivities = self.handle_sensitivities(trade, &mut state)?;
                    results = results.with_sensitivities(sensitivities);
                }
                _ => {}
            }
        }

        Ok(results)
    }

    fn market_data_request(&self, trade: &CDSTrade) -> Option<MarketDataRequest> {
        let cds = trade.instrument();
        let mut elements = vec![
            ConstructedElementRequest::DiscountCurve {
                market_index: cds.discount_index().clone(),
            },
            ConstructedElementRequest::CreditCurve {
                market_index: cds.credit_index().clone(),
            },
        ];

        let mut seen_indices = HashSet::new();
        seen_indices.insert(cds.discount_index().clone());

        if let Some(policy) = &self.discount_policy {
            for policy_index in policy.discount_indices() {
                if seen_indices.insert(policy_index.clone()) {
                    elements.push(ConstructedElementRequest::DiscountCurve {
                        market_index: policy_index,
                    });
                }
            }
        }

        let mut request = MarketDataRequest::default().with_constructed_elements_request(elements);
        let mut fx = request.fx_request().cloned().unwrap_or_default();
        fx.push(FXRequest::single(Discountable::currency(
            trade.instrument(),
        )));
        request = request.with_fx_request(fx);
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
            elements::curveelement::{CreditCurveElement, DiscountCurveElement},
            marketdatahandling::constructedelementstore::ConstructedElementStore,
            trade::Side,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::credit::creditdefaultswap::CreditDefaultSwap,
        math::interpolation::interpolator::Interpolator,
        rates::yieldtermstructure::discounttermstructure::DiscountTermStructure,
        time::{
            daycounter::DayCounter,
            enums::{Frequency, TimeUnit},
        },
    };
    use std::{cell::RefCell, collections::HashMap, rc::Rc};

    const DC: DayCounter = DayCounter::Actual360;

    struct FlatProvider {
        evaluation_date: Date,
        market_data: MarketData,
    }

    impl MarketDataProvider for FlatProvider {
        fn handle_request(&self, _: &MarketDataRequest) -> Result<MarketData> {
            Ok(self.market_data.clone())
        }

        fn evaluation_date(&self) -> Date {
            self.evaluation_date
        }
    }

    /// Term structure with `exp(-rate·t)` factors at monthly nodes.
    fn flat_exp_curve(ref_date: Date, rate: f64) -> Result<DiscountTermStructure<Recorded>> {
        let dates: Vec<Date> = (0..=120)
            .map(|month| ref_date.advance(month, TimeUnit::Months))
            .collect::<Result<_>>()?;
        let dfs: Vec<Recorded> = dates
            .iter()
            .map(|d| Recorded::scalar((-rate * DC.year_fraction(ref_date, *d)).exp()))
            .collect();
        DiscountTermStructure::<Recorded>::new(dates, dfs, DC, Interpolator::LogLinear, true)?
            .with_pillar_labels((0..=120).map(|month| format!("{rate}.{month}M")).collect())
    }

    /// Flat continuously compounded discount and hazard rates per year.
    fn flat_provider(ref_date: Date, discount_rate: f64, hazard_rate: f64) -> Result<FlatProvider> {
        let discount = DiscountCurveElement::new(
            MarketIndex::SOFR,
            Rc::new(RefCell::new(flat_exp_curve(ref_date, discount_rate)?)),
        );
        let credit = CreditCurveElement::new(
            MarketIndex::Credit("CORPORATE-A".to_string()),
            0.4,
            Rc::new(RefCell::new(flat_exp_curve(ref_date, hazard_rate)?)),
        );
        let mut store = ConstructedElementStore::default();
        store
            .discount_curves_mut()
            .insert(MarketIndex::SOFR, discount);
        store
            .credit_curves_mut()
            .insert(MarketIndex::Credit("CORPORATE-A".to_string()), credit);
        Ok(FlatProvider {
            evaluation_date: ref_date,
            market_data: MarketData::new(HashMap::new(), store),
        })
    }

    /// Builds the CDS position used to compare value, spread and sensitivity requests.
    fn make_trade(
        ref_date: Date,
        years: i32,
        spread: f64,
        recovery: f64,
        side: Side,
        notional: f64,
    ) -> Result<CDSTrade> {
        let cds = CreditDefaultSwap::new(
            format!("CDS_CORPORATE-A_{years}Y"),
            MarketIndex::Credit("CORPORATE-A".to_string()),
            MarketIndex::SOFR,
            Currency::USD,
            ref_date,
            ref_date.advance(years, TimeUnit::Years)?,
            spread,
            recovery,
            Frequency::Quarterly,
            DC,
        )?;
        Ok(CDSTrade::new(cds, ref_date, notional, side))
    }

    #[test]
    fn repeated_credit_risk_does_not_repeat_the_reverse_pass() -> Result<()> {
        let date = Date::new(2025, 1, 2);
        let provider = flat_provider(date, 0.03, 0.05)?;
        let pricer = CDSPricer::new();
        let risk = |notional, requests: &[Request]| -> Result<Vec<f64>> {
            let trade = make_trade(date, 5, 0.02, 0.4, Side::LongReceive, notional)?;
            let result = pricer.evaluate(&trade, requests, &provider)?;
            Ok(result
                .sensitivities()
                .ok_or_else(|| QSError::UnexpectedErr("missing CDS risk".into()))?
                .exposure()
                .to_vec())
        };
        let single = risk(250_000.0, &[Request::Sensitivities])?;
        assert!(single.iter().any(|value| value.abs() > 0.01));
        for requests in [
            [
                Request::Value,
                Request::Sensitivities,
                Request::Sensitivities,
            ],
            [
                Request::Sensitivities,
                Request::Value,
                Request::Sensitivities,
            ],
        ] {
            assert_eq!(risk(250_000.0, &requests)?, single);
        }
        let doubled = risk(500_000.0, &[Request::Sensitivities])?;
        assert_eq!(
            doubled,
            single.iter().map(|value| 2.0 * value).collect::<Vec<_>>()
        );
        Ok(())
    }

    /// Quarterly payments approximate the continuous premium and protection legs.
    #[test]
    fn matches_continuous_time_closed_form() -> crate::TestResult {
        let ref_date = Date::new(2025, 1, 2);
        let (discount_rate, hazard_rate, recovery, notional) = (0.03, 0.05, 0.4, 1_000_000.0);
        let lgd = 1.0 - recovery;
        let years = 5;
        let maturity_years = DC.year_fraction(ref_date, ref_date.advance(years, TimeUnit::Years)?);

        let provider = flat_provider(ref_date, discount_rate, hazard_rate)?;
        let contract_spread = 0.02;
        let trade = make_trade(
            ref_date,
            years,
            contract_spread,
            recovery,
            Side::LongReceive,
            notional,
        )?;
        let results = CDSPricer::new().evaluate(
            &trade,
            &[Request::Value, Request::FairRate(0)],
            &provider,
        )?;

        let combined_rate = hazard_rate + discount_rate;
        let annuity = -(-combined_rate * maturity_years).exp_m1() / combined_rate;
        let expected_par = lgd * hazard_rate;
        let expected_value = notional * annuity * (expected_par - contract_spread);

        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("missing price".into()))?;
        assert!(
            (price - expected_value).abs() / expected_value.abs() < 5e-3,
            "value {price} vs closed form {expected_value}"
        );

        let fair = results
            .fair_rate()
            .ok_or_else(|| QSError::UnexpectedErr("missing fair rate".into()))?;
        assert!(
            (fair - expected_par).abs() / expected_par < 5e-3,
            "fair spread {fair} vs closed form {expected_par}"
        );
        // The seller receives the same premium and takes the opposite default risk.
        let seller = make_trade(
            ref_date,
            years,
            contract_spread,
            recovery,
            Side::ShortPay,
            notional,
        )?;
        let seller_value = CDSPricer::new().evaluate(&seller, &[Request::Value], &provider)?;
        assert!((price + seller_value.price().ok_or("missing price")?).abs() < 1e-8);
        Ok(())
    }

    /// A forward-starting CDS pays only for defaults during its protection period.
    #[test]
    fn forward_starting_cds_excludes_defaults_before_coverage() -> Result<()> {
        let trade_date = Date::new(2025, 1, 6);
        let (hazard_rate, recovery, notional) = (0.05, 0.4, 1_000_000.0);
        let provider = flat_provider(trade_date, 0.0, hazard_rate)?;
        let contract = CreditDefaultSwap::new(
            "CDS-1Y-FORWARD-1Y".into(),
            MarketIndex::Credit("CORPORATE-A".into()),
            MarketIndex::SOFR,
            Currency::USD,
            Date::new(2026, 1, 6),
            Date::new(2027, 1, 6),
            0.0,
            recovery,
            Frequency::Quarterly,
            DC,
        )?;
        let trade = CDSTrade::new(contract, trade_date, notional, Side::LongReceive);
        let price = CDSPricer::new()
            .evaluate(&trade, &[Request::Value], &provider)?
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("missing CDS price".into()))?;

        // With zero rates and zero premium, the covered default probability is
        // S(start) - S(end). The two dates are 365 and 730 days from trade on ACT/360.
        let survival_at_start = (-hazard_rate * 365.0 / 360.0).exp();
        let survival_at_end = (-hazard_rate * 730.0 / 360.0).exp();
        let expected = notional * (1.0 - recovery) * (survival_at_start - survival_at_end);
        assert!(
            (price - expected).abs() < 1e-8,
            "forward CDS protection value {price} vs expected loss {expected}"
        );
        Ok(())
    }

    /// Without defaults the buyer pays only the risk-free quarterly premiums.
    #[test]
    fn zero_hazard_limit() -> Result<()> {
        let ref_date = Date::new(2025, 1, 2);
        let (discount_rate, notional, spread) = (0.03, 1_000_000.0, 0.01);
        let provider = flat_provider(ref_date, discount_rate, 0.0)?;
        let trade = make_trade(ref_date, 5, spread, 0.4, Side::LongReceive, notional)?;
        let results = CDSPricer::new().evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("missing price".into()))?;

        // Riskless quarterly annuity, computed directly.
        let mut annuity = 0.0;
        let schedule = MakeSchedule::new(ref_date, ref_date.advance(5, TimeUnit::Years)?)
            .with_frequency(Frequency::Quarterly)
            .build()?;
        for w in schedule.dates().windows(2) {
            let delta = DC.year_fraction(w[0], w[1]);
            annuity = delta.mul_add(
                (-discount_rate * DC.year_fraction(ref_date, w[1])).exp(),
                annuity,
            );
        }
        let expected = -notional * spread * annuity;
        assert!(
            (price - expected).abs() < 1e-6 * notional,
            "zero hazard: price {price} vs riskless premium leg {expected}"
        );
        Ok(())
    }

    /// Near-immediate default makes the first period dominate the protection leg.
    #[test]
    fn extreme_hazard_limit() -> Result<()> {
        let ref_date = Date::new(2025, 1, 2);
        let (notional, recovery) = (1_000_000.0, 0.4);
        let provider = flat_provider(ref_date, 0.03, 50.0)?;
        let trade = make_trade(ref_date, 5, 0.01, recovery, Side::LongReceive, notional)?;
        let results = CDSPricer::new().evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("missing price".into()))?;
        let lgd_notional = (1.0 - recovery) * notional;
        // Discounting and half a period of accrued premium reduce the payout.
        assert!(
            price > 0.9 * lgd_notional && price <= lgd_notional,
            "extreme hazard: price {price} should approach LGD·notional {lgd_notional}"
        );
        Ok(())
    }

    /// With no premiums, near-total recovery leaves only a small expected loss.
    #[test]
    fn near_full_recovery_leaves_less_than_one_dollar_of_protection() -> Result<()> {
        let ref_date = Date::new(2025, 1, 2);
        let provider = flat_provider(ref_date, 0.03, 0.05)?;
        let trade = make_trade(ref_date, 5, 0.0, 0.999_999, Side::LongReceive, 1_000_000.0)?;
        let results = CDSPricer::new().evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("missing price".into()))?;
        assert!(
            price.abs() < 1.0,
            "near-total recovery with zero spread left a value of {price}"
        );
        Ok(())
    }

    /// Value must be monotonically increasing in hazard for a protection buyer.
    #[test]
    fn value_monotone_in_hazard() -> Result<()> {
        let ref_date = Date::new(2025, 1, 2);
        let mut last = f64::NEG_INFINITY;
        for hazard_rate in [0.001, 0.01, 0.05, 0.10, 0.25] {
            let provider = flat_provider(ref_date, 0.03, hazard_rate)?;
            let trade = make_trade(ref_date, 5, 0.02, 0.4, Side::LongReceive, 1_000_000.0)?;
            let price = CDSPricer::new()
                .evaluate(&trade, &[Request::Value], &provider)?
                .price()
                .ok_or_else(|| QSError::UnexpectedErr("missing price".into()))?;
            assert!(
                price > last,
                "buyer value must increase with hazard: {price} after {last}"
            );
            last = price;
        }
        Ok(())
    }
}
