//! Exposure and valuation adjustments for a portfolio of netting agreements.

use crate::{
    core::{
        evaluationresults::EvaluationResults,
        marketdatahandling::marketdata::{MarketDataProvider, MarketDataRequest},
        pricer::Pricer,
        request::Request,
    },
    utils::errors::{QSError, Result},
    xva::{
        engine::{XvaEngine, XvaEngineConfig},
        nettingportfolio::NettingPortfolio,
        visitors::exposureevaluator::{CubeGrouping, ExposureOutputs},
    },
};

/// Runs all members of each agreement on shared paths with its own CSA.
pub struct XvaPricer {
    config: XvaEngineConfig,
}

impl XvaPricer {
    /// Selects the joint market model, sampling controls and exposure grid.
    #[must_use]
    pub const fn new(config: XvaEngineConfig) -> Self {
        Self { config }
    }

    fn request(&self, portfolio: &NettingPortfolio) -> MarketDataRequest {
        self.config
            .simulation()
            .market_data_request(portfolio.curve_requests())
            .with_fixing_history()
    }
}

impl Pricer for XvaPricer {
    type Item = NettingPortfolio;
    type Policy = ();

    fn evaluate(
        &self,
        portfolio: &Self::Item,
        requests: &[Request],
        provider: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        let date = provider.evaluation_date();
        let mut result = EvaluationResults::new(date, portfolio.identifier().to_owned());
        let exposure = requests.contains(&Request::XVA);
        let sensitivities = requests.contains(&Request::Sensitivities);
        if !exposure && !sensitivities {
            return Ok(result);
        }
        let sets = portfolio.netting_sets()?;
        let market = provider.handle_request(&self.request(portfolio))?;
        let outputs = ExposureOutputs {
            cubes: exposure.then_some(CubeGrouping::Trade),
            sensitivities,
        };
        let engine =
            XvaEngine::from_market(date, &market, self.config.clone())?.with_outputs(outputs);
        let calculation = engine.evaluate_portfolio(sets)?;
        if sensitivities {
            let risk = calculation.sensitivities.as_ref().ok_or_else(|| {
                QSError::EvaluationErr("Missing requested XVA sensitivities".into())
            })?;
            result = result.with_sensitivities(risk.iter().cloned().collect());
        }
        if exposure {
            result = result.with_exposure(calculation);
        }
        Ok(result)
    }

    fn market_data_request(&self, portfolio: &Self::Item) -> Option<MarketDataRequest> {
        Some(self.request(portfolio))
    }
    fn set_discount_policy(&mut self, _: Box<()>) {}
    fn discount_policy(&self) -> Option<&()> {
        None
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        core::{
            evaluator::Evaluator, marketdatahandling::marketdata::MarketDataProvider,
            pricingcontext::PricingContext, request::Request, riskcontext::ZeroRateRisk,
            trade::Side,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        math::interpolation::interpolator::Interpolator,
        models::{
            lgm::simulation::{LgmModelConfig, LgmSimulationConfig},
            modelconfiguration::{GaussianRateModelParameters, ParameterSource},
        },
        pricers::scriptedproductpricer::ScriptedProductPricer,
        quotes::{
            quote::{Quote, QuoteLevels},
            quotestore::QuoteStore,
            scenario::{Scenario, ScenarioType, Shock},
        },
        rates::{
            bootstrapping::curveconfiguration::CurveConfiguration, compounding::Compounding,
            interestrate::RateDefinition,
        },
        scripting::{
            nodes::event::{CodedEvent, EventStream},
            product::{ScriptedProduct, ScriptedTrade},
        },
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::{QSError, Result},
        xva::{csa::CsaTerms, engine::XvaEngineConfig, nettingportfolio::NettingPortfolio},
    };

    use super::XvaPricer;

    const TWO_YEAR: &str = "FixedRateDeposit_EUR_ESTR_2Y";

    fn market(rate: f64) -> Result<PricingContext> {
        let mut quotes = QuoteStore::new(Date::new(2026, 1, 15));
        let labels = ["FixedRateDeposit_EUR_ESTR_1Y", TWO_YEAR];
        for (label, value) in labels.iter().zip([0.03, rate]) {
            quotes.add_quote(Quote::new(label.parse()?, QuoteLevels::with_mid(value)));
        }
        Ok(PricingContext::new()
            .with_quote_store(quotes)
            .with_base_index(MarketIndex::ESTR)
            .with_base_currency(Currency::EUR)
            .with_curve_configurations(vec![CurveConfiguration::new(
                MarketIndex::ESTR,
                DayCounter::Actual365,
                Interpolator::Linear,
                true,
                labels.iter().map(|s| (*s).to_owned()).collect(),
            )]))
    }

    fn adjustments(
        evaluator: &Evaluator,
        portfolio: &NettingPortfolio,
        provider: &impl MarketDataProvider,
    ) -> Result<Vec<f64>> {
        let result = evaluator.evaluate(portfolio, &[Request::XVA], provider)?;
        let exposure = result
            .exposure()
            .ok_or_else(|| QSError::ValueNotSetErr("exposure".into()))?;
        assert_eq!(exposure.cubes[0].trade_id, "position");
        Ok(exposure
            .xva_values
            .as_ref()
            .ok_or_else(|| QSError::ValueNotSetErr("adjustments".into()))?
            .iter()
            .map(|x| x.value)
            .collect())
    }

    fn simulation() -> LgmSimulationConfig {
        LgmSimulationConfig {
            model_configs: vec![LgmModelConfig {
                market_index: MarketIndex::ESTR,
                lambda: Some(0.03),
                parameter_source: Some(ParameterSource::Fixed(GaussianRateModelParameters::new(
                    0.0,
                ))),
                driver: None,
            }],
            fx_configs: Vec::new(),
            n_paths: 2,
            seed: 42,
        }
    }

    fn terms() -> CsaTerms {
        CsaTerms {
            collateral_index: MarketIndex::ESTR,
            collateral_currency: Currency::EUR,
            variation_margin: false,
            counterparty_threshold: 0.0,
            own_threshold: 0.0,
            minimum_transfer_amount: 0.0,
            credit_spread: 0.02,
            recovery: 0.4,
            funding_spread: 0.005,
            funding_spread_curve: None,
            funding_index: None,
            credit_index: None,
        }
    }

    #[test]
    fn portfolio_risk_keeps_each_agreements_share_of_a_common_curve() -> Result<()> {
        let context = market(0.04)?;
        let date = context.evaluation_date();
        let mut portfolio = NettingPortfolio::new("book");
        for (agreement, side, maturity) in [
            ("client A", Side::LongReceive, "2027-02-15"),
            ("client B", Side::PayShort, "2027-07-15"),
        ] {
            let source = format!(r#"p = 0; p pays 100 on "{maturity}";"#);
            let events = EventStream::try_from(vec![CodedEvent::new(date, source)])?;
            let product =
                ScriptedProduct::new("coupon", events, date, Currency::EUR, MarketIndex::ESTR)?;
            portfolio.add_netting_set(agreement, terms())?;
            portfolio.add_trade(
                agreement,
                agreement,
                &ScriptedTrade::new(product, date, 1.0, side)?,
            )?;
        }
        let mut evaluator = Evaluator::default();
        evaluator.register(XvaPricer::new(XvaEngineConfig::new(
            simulation(),
            Frequency::Semiannual,
        )));
        let result = evaluator.evaluate(
            &portfolio,
            &[Request::XVA, Request::Sensitivities],
            &context,
        )?;
        let exposure = result
            .exposure()
            .ok_or_else(|| QSError::ValueNotSetErr("exposure".into()))?;
        assert_eq!(exposure.cubes.len(), 2);
        assert_eq!(exposure.cubes[0].dates, exposure.cubes[1].dates);
        let risks = exposure
            .agreement_sensitivities
            .as_ref()
            .ok_or_else(|| QSError::ValueNotSetErr("agreement risk".into()))?;
        let receivable = risks["client A"][TWO_YEAR];
        let payable = risks["client B"][TWO_YEAR];
        assert!(receivable * payable < 0.0);
        let combined_risk = result
            .sensitivities()
            .ok_or_else(|| QSError::ValueNotSetErr("portfolio risk".into()))?;
        let total = combined_risk
            .instrument_keys()
            .iter()
            .zip(combined_risk.exposure())
            .find(|(label, _)| label.as_str() == TWO_YEAR)
            .ok_or_else(|| QSError::ValueNotSetErr("two-year curve sensitivity".into()))?
            .1;
        assert!((total - (receivable + payable)).abs() < 1e-12);

        let risk_only = evaluator.evaluate(&portfolio, &[Request::Sensitivities], &context)?;
        assert!(risk_only.exposure().is_none());
        let risk = risk_only
            .sensitivities()
            .ok_or_else(|| QSError::ValueNotSetErr("standalone risk".into()))?;
        assert_eq!(risk.instrument_keys(), combined_risk.instrument_keys());
        assert_eq!(risk.exposure(), combined_risk.exposure());

        let exposure_only = evaluator.evaluate(&portfolio, &[Request::XVA], &context)?;
        assert!(exposure_only.sensitivities().is_none());
        let values = exposure_only
            .exposure()
            .ok_or_else(|| QSError::ValueNotSetErr("standalone exposure".into()))?;
        assert!(values.sensitivities.is_none() && values.agreement_sensitivities.is_none());
        for (cube, expected) in values.cubes.iter().zip(&exposure.cubes) {
            assert_eq!(cube.npvs, expected.npvs);
        }
        Ok(())
    }

    #[test]
    fn clean_payments_and_adjustments_follow_the_supplied_market() -> Result<()> {
        let context = market(0.04)?;
        let date = context.evaluation_date();
        let event = CodedEvent::new(date, r#"one = 0; two = 0; one pays 7; one pays 10 on "2027-07-15"; two pays 30 on "2027-07-15"; one = 1000;"#.into());
        let product = ScriptedProduct::new(
            "contract",
            EventStream::try_from(vec![event])?,
            date,
            Currency::EUR,
            MarketIndex::ESTR,
        )?;
        let trade = ScriptedTrade::new(product, date, 2.0, Side::LongReceive)?;
        let model = simulation();
        let mut evaluator = Evaluator::default();
        evaluator.register(ScriptedProductPricer::new(model.clone()));
        evaluator.register(XvaPricer::new(XvaEngineConfig::new(
            model,
            Frequency::Semiannual,
        )));
        let mut portfolio = NettingPortfolio::new("portfolio");
        portfolio.add_netting_set("agreement", terms())?;
        portfolio.add_trade("agreement", "position", &trade)?;
        let requests = [
            Request::Value,
            Request::Sensitivities,
            Request::Cashflows(true),
        ];
        let clean = evaluator.evaluate(&trade, &requests, &context)?;
        let flows = clean
            .cashflows()
            .ok_or_else(|| QSError::ValueNotSetErr("flows".into()))?;
        assert_eq!(flows.amounts(), &[80.0]);
        let full = evaluator.evaluate(&trade, &[Request::Cashflows(false)], &context)?;
        assert_eq!(
            full.cashflows().map(|f| f.amounts()),
            Some([14.0, 80.0].as_slice())
        );
        assert!(full.price().is_none());
        let scenario = Scenario::new(vec![Shock::new(TWO_YEAR, 0.01, ScenarioType::Absolute)]);
        let view = scenario.apply(&context)?;
        let rebuilt = market(0.05)?;
        let scenario_result = evaluator.evaluate(&trade, &requests, &view)?;
        let rebuild_result = evaluator.evaluate(&trade, &requests, &rebuilt)?;
        assert_eq!(scenario_result.price(), rebuild_result.price());
        assert_ne!(clean.price(), scenario_result.price());
        assert_eq!(
            scenario_result.sensitivities().map(|x| x.exposure()),
            rebuild_result.sensitivities().map(|x| x.exposure())
        );
        let base_xva = adjustments(&evaluator, &portfolio, &context)?;
        let scenario_xva = adjustments(&evaluator, &portfolio, &view)?;
        assert_eq!(scenario_xva, adjustments(&evaluator, &portfolio, &rebuilt)?);
        assert_ne!(base_xva, scenario_xva);

        let risk = context.with_zero_rate_risk(&[ZeroRateRisk::new(
            MarketIndex::ESTR,
            RateDefinition::new(
                DayCounter::Actual365,
                Compounding::Continuous,
                Frequency::Annual,
            ),
        )])?;
        let projected = evaluator.evaluate(&trade, &requests, &risk)?;
        assert_eq!(clean.price(), projected.price());
        let sensitivities = projected
            .sensitivities()
            .ok_or_else(|| QSError::ValueNotSetErr("risk".into()))?;
        assert!(sensitivities
            .instrument_keys()
            .iter()
            .all(|label| label.contains("ZeroRate")));
        assert!(sensitivities
            .exposure()
            .iter()
            .any(|value| value.abs() > 1.0));
        assert_eq!(base_xva, adjustments(&evaluator, &portfolio, &risk)?);
        Ok(())
    }
}
