//! Monte Carlo valuation of a position in dated scripted payments.

use crate::{
    core::{
        collateral::DiscountPolicy,
        evaluationresults::{CashflowKind, CashflowsTable, EvaluationResults, SensitivityMap},
        marketdatahandling::marketdata::{MarketDataProvider, MarketDataRequest},
        pricer::Pricer,
        request::Request,
        trade::Trade,
    },
    math::compensatedsum::CompensatedSum,
    models::lgm::simulation::{LgmSimulation, LgmSimulationConfig},
    scripting::product::ScriptedTrade,
    utils::errors::{QSError, Result},
};

/// Values a scripted position and reports raw derivatives of its outstanding payments.
pub struct ScriptedProductPricer {
    config: LgmSimulationConfig,
    policy: Option<Box<dyn DiscountPolicy>>,
}

impl ScriptedProductPricer {
    /// Selects the joint market model and sampling controls.
    #[must_use]
    pub const fn new(config: LgmSimulationConfig) -> Self {
        Self {
            config,
            policy: None,
        }
    }
}

impl Pricer for ScriptedProductPricer {
    type Item = ScriptedTrade;
    type Policy = dyn DiscountPolicy;

    fn evaluate(
        &self,
        trade: &ScriptedTrade,
        requests: &[Request],
        provider: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        let product = trade.instrument();
        let date = provider.evaluation_date();
        let mut result = EvaluationResults::new(date, product.id().to_owned());
        let value = requests.contains(&Request::Value);
        let risk = requests.contains(&Request::Sensitivities);
        let future = requests.contains(&Request::Cashflows(true));
        let all = requests.contains(&Request::Cashflows(false));
        if future && all {
            return Err(QSError::InvalidValueErr(
                "Request one cashflow reporting window per evaluation".into(),
            ));
        }
        if !(value || risk || future || all) {
            return Ok(result);
        }
        let mut pv = CompensatedSum::default();
        let mut flows = CashflowsTable::new();
        let mut sensitivities = SensitivityMap::default();
        if product.maturity() > date || all {
            let market = provider.handle_request(&self.config.market_data_request(Vec::new()))?;
            let model = LgmSimulation::new(date, &market, &self.config)?;
            let script = product.pricing_program(
                model.domestic_currency(),
                model.domestic_index(),
                self.policy.as_deref(),
            )?;
            model.validate_requests(script.model_requests())?;
            let output = script.evaluate_payments(&model, date, risk)?;
            let side = trade.side();
            let scale = trade.quantity() * side.sign();
            for flow in output.cashflows {
                if flow.date > date {
                    pv.add(scale * flow.present_value)?;
                }
                if all || (future && flow.date > date) {
                    flows.add_cashflow(
                        flow.date,
                        CashflowKind::ScriptedPayment,
                        side,
                        trade.quantity() * flow.amount,
                        None,
                        0.0,
                        flow.currency,
                        None,
                        None,
                        0,
                    );
                }
            }
            if risk {
                let (labels, derivatives): (Vec<_>, Vec<_>) = output
                    .sensitivities
                    .into_iter()
                    .map(|(label, derivative)| (label, scale * derivative))
                    .unzip();
                sensitivities = sensitivities
                    .with_instrument_keys(&labels)
                    .with_exposure(&derivatives)
                    .aggregate();
            }
        }
        if value {
            result = result.with_price(pv.total());
        }
        if risk {
            result = result.with_sensitivities(sensitivities);
        }
        if future || all {
            result = result.with_cashflows(flows);
        }
        Ok(result)
    }

    fn market_data_request(&self, _: &ScriptedTrade) -> Option<MarketDataRequest> {
        Some(self.config.market_data_request(Vec::new()))
    }
    fn set_discount_policy(&mut self, policy: Box<Self::Policy>) {
        self.policy = Some(policy);
    }
    fn discount_policy(&self) -> Option<&Self::Policy> {
        self.policy.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use crate::{
        ad::Recorded,
        core::{
            elements::curveelement::DiscountCurveElement, evaluator::Evaluator,
            marketdatahandling::constructedelementstore::ConstructedElementStore,
            pricingcontext::PricingContext, request::Request, trade::Side,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        models::{
            lgm::simulation::{FxModelConfig, LgmModelConfig, LgmSimulationConfig},
            modelconfiguration::{GaussianRateModelParameters, ParameterSource},
        },
        quotes::{fxstore::FxStore, quotestore::QuoteStore},
        rates::{
            compounding::Compounding, interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        scripting::{
            nodes::event::{CodedEvent, EventStream},
            product::{ScriptedProduct, ScriptedTrade},
        },
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::{QSError, Result},
    };

    use super::ScriptedProductPricer;

    #[test]
    fn foreign_contract_keeps_payment_currency_and_reports_risk_to_the_quoted_fx_direction(
    ) -> Result<()> {
        let date = Date::new(2026, 1, 15);
        let mut elements = ConstructedElementStore::default();
        for index in [MarketIndex::SOFR, MarketIndex::ESTR] {
            let curve = FlatForwardTermStructure::new(
                date,
                Recorded::from(0.0),
                RateDefinition::new(
                    DayCounter::Actual365,
                    Compounding::Continuous,
                    Frequency::Annual,
                ),
            )
            .with_pillar_label(index.to_string());
            elements.discount_curves_mut().insert(
                index.clone(),
                DiscountCurveElement::new(index, Rc::new(RefCell::new(curve))),
            );
        }
        let mut fx = FxStore::new();
        fx.add_fx_rate(Currency::USD, Currency::EUR, Recorded::from(0.8));
        let market = PricingContext::new()
            .with_base_currency(Currency::USD)
            .with_base_index(MarketIndex::SOFR)
            .with_quote_store(QuoteStore::new(date))
            .with_fx_store(fx)
            .with_constructed_elements(elements);
        let model = LgmSimulationConfig {
            model_configs: [MarketIndex::SOFR, MarketIndex::ESTR]
                .into_iter()
                .map(|market_index| LgmModelConfig {
                    market_index,
                    lambda: Some(0.05),
                    parameter_source: Some(ParameterSource::Fixed(
                        GaussianRateModelParameters::new(0.0),
                    )),
                    driver: None,
                })
                .collect(),
            fx_configs: vec![FxModelConfig {
                foreign_currency: Currency::EUR,
                fx_vol: 0.0,
                rho: 0.0,
            }],
            n_paths: 2,
            seed: 42,
        };
        let mut evaluator = Evaluator::default();
        evaluator.register(ScriptedProductPricer::new(model));
        let source =
            r#"pay = 0; pay pays 10 on "2027-01-15"; pay pays -4 on "2027-01-15" in "USD";"#;
        let product = ScriptedProduct::new(
            "foreign",
            EventStream::try_from(vec![CodedEvent::new(date, source.into())])?,
            date,
            Currency::EUR,
            MarketIndex::ESTR,
        )?;
        let trade = ScriptedTrade::new(product, date, 2.0, Side::PayShort)?;
        let result = evaluator.evaluate(
            &trade,
            &[
                Request::Value,
                Request::Cashflows(true),
                Request::Sensitivities,
            ],
            &market,
        )?;
        let pv = result
            .price()
            .ok_or_else(|| QSError::ValueNotSetErr("price".into()))?;
        assert!((pv + 17.0).abs() < 1e-12);
        let flows = result
            .cashflows()
            .ok_or_else(|| QSError::ValueNotSetErr("flows".into()))?;
        assert_eq!(flows.sides(), &[Side::PayShort, Side::PayShort]);
        assert!(flows
            .rows()
            .any(|row| row.currency == Currency::EUR && (row.amount + 20.0).abs() < 1e-12));
        assert!(flows
            .rows()
            .any(|row| row.currency == Currency::USD && (row.amount - 8.0).abs() < 1e-12));
        let risk = result
            .sensitivities()
            .ok_or_else(|| QSError::ValueNotSetErr("risk".into()))?;
        let fx_risk = risk
            .instrument_keys()
            .iter()
            .zip(risk.exposure())
            .find(|(label, _)| label.as_str() == "USD/EUR")
            .ok_or_else(|| QSError::NotFoundErr("quoted FX risk".into()))?
            .1;
        // Price is -20 / (EUR per USD) + 8, in USD.
        assert!((fx_risk - 20.0 / 0.8_f64.powi(2)).abs() < 1e-10);
        Ok(())
    }
}
