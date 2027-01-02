use crate::{
    ad::{
        recorded::Recorded,
        recording::{Recording, RecordingScope},
    },
    core::{
        evaluation::{evaluationresults::EvaluationResults, sensitivitymap::SensitivityMap},
        instrument::Instrument,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
        },
        pricer::Pricer,
        pricerstate::PricerState,
        request::{HandleSensitivities, HandleValue, Request},
        trade::Trade,
    },
    instruments::rates::ratefutures::RateFuturesTrade,
    utils::errors::{QSError, Result},
};

/// Pricer for rate futures quotes.
///
/// The quoted price is `100 * (1 - F)`, where `F` is the annual forward rate
/// in decimal units. A forward of 4.75% implies a quote of 95.25. The curve
/// supplies discount factors for the start and end dates. The contract's
/// day-count convention determines the accrual fraction for the implied rate.
/// This quote is independent of trade side, contract count, multiplier and
/// entry price. The model omits the futures convexity adjustment.
///
/// ## Example
/// ```rust
/// use quantsupport::prelude::*;
///
/// let pricer = RateFuturesPricer::new();
///
/// let rate_futures = MakeRateFutures::default()
///     .with_identifier("SR3-M24".to_string())
///     .with_market_index(MarketIndex::SOFR)
///     .with_start_date(Date::new(2024, 3, 20))
///     .with_end_date(Date::new(2024, 6, 20))
///     .with_futures_price(95.25)
///     .build()
///     .expect("failed to build rate futures");
///
/// let trade = RateFuturesTrade::new(
///     rate_futures, Date::new(2024, 1, 1), 1.0, Side::LongReceive,
/// );
/// let request = pricer.market_data_request(&trade).unwrap();
/// assert_eq!(request.constructed_elements_request().unwrap().len(), 1);
/// ```
#[derive(Debug, Clone, Default)]
pub struct RateFuturesPricer;

impl RateFuturesPricer {
    /// Creates a new [`RateFuturesPricer`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[derive(Default)]
struct RateFuturesState {
    value: Option<Recorded>,
    market_data: Option<MarketData>,
}

impl PricerState for RateFuturesState {
    fn get_market_data_reponse(&self) -> Option<&MarketData> {
        self.market_data.as_ref()
    }

    fn get_market_data_reponse_mut(&mut self) -> Option<&mut MarketData> {
        self.market_data.as_mut()
    }
}

impl HandleValue<RateFuturesTrade, RateFuturesState> for RateFuturesPricer {
    fn handle_value(&self, trade: &RateFuturesTrade, state: &mut RateFuturesState) -> Result<f64> {
        if let Some(quote) = state.value {
            return Ok(quote.value());
        }
        Recording::start();
        Recording::checkpoint();
        state.register_pillars()?;

        let contract = trade.instrument();
        let start = contract.start_date();
        let end = contract.end_date();
        let factor = {
            let curve = state
                .get_discount_curve_element(&contract.market_index())?
                .curve();
            curve.discount_factor(start)? / curve.discount_factor(end)?
        };
        let definition = contract.rate_definition();
        let years = definition.day_counter().year_fraction(start, end);
        let forward = definition.rate_from_factor(factor, years)?;
        let quote = Recorded::new(100.0) - forward * 100.0;
        state.value = Some(quote);

        Recording::stop();
        Ok(quote.value())
    }
}

impl HandleSensitivities<RateFuturesTrade, RateFuturesState> for RateFuturesPricer {
    fn handle_sensitivities(
        &self,
        trade: &RateFuturesTrade,
        state: &mut RateFuturesState,
    ) -> Result<SensitivityMap> {
        let value = if let Some(v) = state.value {
            v
        } else {
            let _ = self.handle_value(trade, state)?;
            state
                .value
                .ok_or_else(|| QSError::UnexpectedErr("Missing value in futures state".into()))?
        };

        value.differentiate_accumulating()?;

        let element = state.get_discount_curve_element(&trade.instrument().market_index())?;
        let (ids, exposures): (Vec<_>, Vec<_>) = element
            .curve()
            .pillars()
            .into_iter()
            .flat_map(std::iter::IntoIterator::into_iter)
            .map(|(label, pillar)| Ok((label, pillar.derivative()?.value())))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .unzip();

        SensitivityMap::default()
            .with_instrument_keys(&ids)
            .with_exposure(&exposures)
            .aggregate()
    }
}

impl Pricer for RateFuturesPricer {
    type Item = RateFuturesTrade;
    type Policy = ();

    fn evaluate(
        &self,
        trade: &RateFuturesTrade,
        requests: &[Request],
        ctx: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        let _capture = RecordingScope::new();
        let eval_date = ctx.evaluation_date();
        let identifier = trade.instrument().identifier();

        let md_request = self.market_data_request(trade).ok_or_else(|| {
            QSError::InvalidValueErr("Missing market-data request for rate futures".into())
        })?;

        let mut state = RateFuturesState {
            value: None,
            market_data: Some(ctx.handle_request(&md_request)?),
        };

        let mut out = EvaluationResults::new(eval_date, identifier);
        for req in Request::distinct(requests) {
            match req {
                Request::Value => out = out.with_price(self.handle_value(trade, &mut state)?),
                Request::Sensitivities => {
                    out = out.with_sensitivities(self.handle_sensitivities(trade, &mut state)?);
                }
                _ => {}
            }
        }

        Ok(out)
    }

    fn market_data_request(&self, trade: &RateFuturesTrade) -> Option<MarketDataRequest> {
        Some(
            MarketDataRequest::default().with_constructed_elements_request(vec![
                ConstructedElementRequest::DiscountCurve {
                    market_index: trade.instrument().market_index(),
                },
            ]),
        )
    }

    fn set_discount_policy(&mut self, _policy: Box<Self::Policy>) {
        // No-op: RateFuturesPricer does not use a discount policy.
    }

    fn discount_policy(&self) -> Option<&Self::Policy> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::HashMap, rc::Rc};

    use super::RateFuturesPricer;
    use crate::{
        ad::recorded::Recorded,
        core::{
            elements::curveelement::DiscountCurveElement,
            evaluation::evaluationresults::EvaluationResults,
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
        instruments::rates::{makeratefutures::MakeRateFutures, ratefutures::RateFuturesTrade},
        math::interpolation::interpolator::Interpolator,
        quotes::{
            quote::{Quote, QuoteLevels},
            quotestore::QuoteStore,
        },
        rates::{
            bootstrapping::curveconfiguration::CurveConfiguration, interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        time::{date::Date, daycounter::DayCounter},
        utils::errors::{QSError, Result},
    };

    struct SimpleMarketDataProvider {
        evaluation_date: Date,
        market_data: MarketData,
    }

    impl MarketDataProvider for SimpleMarketDataProvider {
        fn handle_request(&self, _: &MarketDataRequest) -> Result<MarketData> {
            Ok(MarketData::new(
                self.market_data.fixings().clone(),
                self.market_data.constructed_elements().clone(),
            ))
        }

        fn evaluation_date(&self) -> Date {
            self.evaluation_date
        }
    }

    /// Builds the labelled flat curve used by the pricing fixture.
    fn flat_curve(reference_date: Date, rate: f64) -> FlatForwardTermStructure<Recorded> {
        FlatForwardTermStructure::new(
            reference_date,
            Recorded::from(rate),
            RateDefinition::default(),
        )
        .with_pillar_label("rate".to_string())
    }

    /// Evaluates a rate futures trade on a flat curve at the given rate.
    fn evaluate_rate_futures(
        eval_date: Date,
        start_date: Date,
        end_date: Date,
        rate: f64,
        requests: &[Request],
    ) -> Result<EvaluationResults> {
        let market_index = MarketIndex::SOFR;
        let curve = flat_curve(eval_date, rate);

        let mut constructed_elements = ConstructedElementStore::default();
        constructed_elements.discount_curves_mut().insert(
            market_index.clone(),
            DiscountCurveElement::new(market_index.clone(), Rc::new(RefCell::new(curve))),
        );
        let market_data = MarketData::new(HashMap::new(), constructed_elements);

        let futures = MakeRateFutures::default()
            .with_identifier("SR3-TEST".to_string())
            .with_market_index(market_index)
            .with_start_date(start_date)
            .with_end_date(end_date)
            .with_futures_price(95.0)
            .build()?;
        let trade = RateFuturesTrade::new(futures, eval_date, 1.0, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: eval_date,
            market_data,
        };
        RateFuturesPricer::new().evaluate(&trade, requests, &provider)
    }

    #[test]
    fn futures_use_the_contract_day_count_when_the_curve_day_count_varies() -> crate::TestResult {
        const CONTRACT: &str = "Future_USD_SOFR_H6_Actual360";
        let date = Date::new(2026, 1, 15);
        let instrument = MakeRateFutures::default()
            .with_identifier(CONTRACT.into())
            .with_market_index(MarketIndex::SOFR)
            .with_start_date(Date::new(2026, 3, 18))
            .with_end_date(Date::new(2026, 6, 17))
            .with_rate_definition(RateDefinition::default().with_day_counter(DayCounter::Actual360))
            .with_futures_price(96.0)
            .build()?;
        let trade = RateFuturesTrade::new(instrument, date, 1.0, Side::LongReceive);
        for curve_day_counter in [DayCounter::Actual360, DayCounter::Actual365] {
            let reprice = |price| -> Result<EvaluationResults> {
                let mut quotes = QuoteStore::new(date);
                quotes.add_quote(Quote::new(CONTRACT.parse()?, QuoteLevels::with_mid(price)));
                let config = CurveConfiguration::new(
                    MarketIndex::SOFR,
                    curve_day_counter,
                    Interpolator::LogLinear,
                    true,
                    vec![CONTRACT.into()],
                );
                let mut context = PricingContext::new()
                    .with_base_currency(Currency::USD)
                    .with_base_index(MarketIndex::SOFR)
                    .with_quote_store(quotes)
                    .with_curve_configurations(vec![config]);
                context.initialize()?;
                RateFuturesPricer::new().evaluate(
                    &trade,
                    &[
                        Request::Sensitivities,
                        Request::Value,
                        Request::Sensitivities,
                    ],
                    &context,
                )
            };
            let quote = reprice(96.0)?;
            assert!((quote.price().ok_or("missing price")? - 96.0).abs() < 1e-8);
            let bump = 1e-3;
            let central = (reprice(96.0 + bump)?.price().ok_or("missing price")?
                - reprice(96.0 - bump)?.price().ok_or("missing price")?)
                / (2.0 * bump);
            let risk = quote.sensitivities().ok_or("missing sensitivities")?;
            assert_eq!(risk.exposure().len(), 1);
            assert!((central - 1.0).abs() < 1e-6);
            assert!((risk.exposure()[0] - central).abs() < 1e-6);
        }
        Ok(())
    }

    #[test]
    fn futures_quote_matches_flat_curve_forward() -> Result<()> {
        let eval_date = Date::new(2025, 1, 2);
        let start_date = Date::new(2025, 3, 19);
        let end_date = Date::new(2025, 6, 18);
        let rate = 0.04;

        let results =
            evaluate_rate_futures(eval_date, start_date, end_date, rate, &[Request::Value])?;
        let quote = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".into()))?;

        // A flat simple ACT/360 spot rate r gives F = r / (1 + r * start_time).
        let start_time =
            crate::time::daycounter::DayCounter::Actual360.year_fraction(eval_date, start_date);
        let forward = rate / rate.mul_add(start_time, 1.0);
        let expected = 100.0 * (1.0 - forward);

        assert!(
            (quote - expected).abs() < 1e-10,
            "Futures quote {quote} should match closed form {expected}"
        );
        Ok(())
    }

    #[test]
    fn zero_rate_curve_implies_par_quote() -> Result<()> {
        let eval_date = Date::new(2025, 1, 2);
        let results = evaluate_rate_futures(
            eval_date,
            Date::new(2025, 3, 19),
            Date::new(2025, 6, 18),
            0.0,
            &[Request::Value],
        )?;
        let quote = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".into()))?;
        assert!(
            (quote - 100.0).abs() < 1e-10,
            "Zero-rate quote should be 100, got {quote}"
        );
        Ok(())
    }

    /// Check the derivative in price points per unit change in the decimal rate.
    #[test]
    fn rate_sensitivity_ladder_matches_finite_difference() -> Result<()> {
        let eval_date = Date::new(2025, 1, 2);
        let start_date = Date::new(2025, 3, 19);
        let end_date = Date::new(2025, 6, 18);
        let bump = 1e-6;

        for rate in [0.0, 0.01, 0.02, 0.03, 0.05, 0.10] {
            let results = evaluate_rate_futures(
                eval_date,
                start_date,
                end_date,
                rate,
                &[Request::Value, Request::Sensitivities],
            )?;
            let sensitivities = results
                .sensitivities()
                .ok_or_else(|| QSError::UnexpectedErr("Missing sensitivities".into()))?;
            let ad_sens = sensitivities
                .instrument_keys()
                .iter()
                .zip(sensitivities.exposure().iter().copied())
                .find(|(key, _)| key.as_str() == "rate")
                .map(|(_, exposure)| exposure)
                .ok_or_else(|| QSError::NotFoundErr("Rate sensitivity not found".into()))?;

            let quote_at = |r: f64| -> Result<f64> {
                evaluate_rate_futures(eval_date, start_date, end_date, r, &[Request::Value])?
                    .price()
                    .ok_or_else(|| QSError::UnexpectedErr("Missing price".into()))
            };
            let fd = (quote_at(rate + bump)? - quote_at(rate - bump)?) / (2.0 * bump);

            assert!(
                (ad_sens - fd).abs() < 1e-4,
                "AD sensitivity {ad_sens} vs FD {fd} mismatch at rate {rate}"
            );
        }
        Ok(())
    }
}
