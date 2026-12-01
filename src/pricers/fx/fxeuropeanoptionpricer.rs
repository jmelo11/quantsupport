use std::collections::HashSet;

use crate::{
    ad::{Recorded, Recording},
    core::{
        collateral::{DiscountPolicy, Discountable},
        evaluationresults::{EvaluationResults, SensitivityMap},
        instrument::{AssetClass, Instrument},
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            fxrequest::FxRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
        },
        pillars::Pillars,
        pricer::Pricer,
        pricerstate::PricerState,
        request::{HandleSensitivities, HandleValue, Request},
        trade::Trade,
    },
    currencies::currency::Currency,
    instruments::{
        equity::equityeuropeanoption::EuroOptionType, fx::fxeuropeanoption::FxEuropeanOptionTrade,
    },
    models::utils::forward_option_price,
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::VolatilityType,
};

/// State struct for storing intermediate values during FX option pricing.
#[derive(Default)]
struct FxEuropeanOptionState {
    value: Option<Recorded>,
    market_data: Option<MarketData>,
}

impl PricerState for FxEuropeanOptionState {
    fn get_market_data_reponse(&self) -> Option<&MarketData> {
        self.market_data.as_ref()
    }

    fn get_market_data_reponse_mut(&mut self) -> Option<&mut MarketData> {
        self.market_data.as_mut()
    }
}

/// Lightweight [`Discountable`] wrapper used to resolve a discount curve
/// for a specific currency through the discount policy.
struct CurrencyDiscountable {
    currency: Currency,
}

impl Discountable for CurrencyDiscountable {
    fn asset_class(&self) -> AssetClass {
        AssetClass::Fx
    }

    fn currency(&self) -> Currency {
        self.currency
    }
}

/// A pricer for European FX options using the Garman-Kohlhagen model
/// (Black-Scholes adapted for FX).
///
/// The forward rate is computed as
/// `F = S * DF_base(T) / DF_quote(T)`,
/// and the undiscounted price is obtained via the closed-form Black formula.
/// The NPV is then
/// `NPV = DF_quote(T) * BlackPrice(F, K, σ, τ) * N * side`.
///
/// A [`DiscountPolicy`] is required and resolves curves for both currencies.
/// Spot/strike are quote currency per base unit; notional is in base units.
/// The formula above gives quote-currency PV; the policy can select a reporting
/// currency for value and sensitivities, including spot FX conversion risk.
/// Expiry time uses the instrument day count from the market evaluation date.
/// The surface's volatility type selects the formula: Black (on forwards and
/// strikes displaced by the surface's shift) or Bachelier for Normal
/// surfaces. The volatility is queried with the Garman-Kohlhagen forward, so
/// SABR smiles move with spot and rates.
pub struct FxEuropeanOptionPricer {
    discount_policy: Option<Box<dyn DiscountPolicy>>,
}

impl FxEuropeanOptionPricer {
    /// Creates a new [`FxEuropeanOptionPricer`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            discount_policy: None,
        }
    }
}

impl Default for FxEuropeanOptionPricer {
    fn default() -> Self {
        Self::new()
    }
}

impl HandleValue<FxEuropeanOptionTrade, FxEuropeanOptionState> for FxEuropeanOptionPricer {
    fn handle_value(
        &self,
        trade: &FxEuropeanOptionTrade,
        state: &mut FxEuropeanOptionState,
    ) -> Result<f64> {
        Recording::start();
        Recording::checkpoint();
        state.register_pillars()?;

        let inst = trade.instrument();
        let base = inst.base_currency();
        let quote = inst.quote_currency();

        let policy = self.discount_policy.as_ref().ok_or_else(|| {
            QSError::InvalidValueErr("Discount policy required for FX option pricing".into())
        })?;
        let base_idx = policy.accept(&CurrencyDiscountable { currency: base })?;
        let quote_idx = policy.accept(&CurrencyDiscountable { currency: quote })?;

        let tau = inst.day_counter().year_fraction(
            state
                .get_discount_curve_element(&base_idx)?
                .curve()
                .reference_date(),
            inst.expiry_date(),
        );

        let df_base = state
            .get_discount_curve_element(&base_idx)?
            .curve()
            .discount_factor(inst.expiry_date())?;
        let df_quote = state
            .get_discount_curve_element(&quote_idx)?
            .curve()
            .discount_factor(inst.expiry_date())?;

        let spot = state.get_exchange_rate(base, quote)?;
        // Garman-Kohlhagen forward: F = S * DF_base / DF_quote
        let forward: Recorded = spot * df_base / df_quote;

        let strike = inst.strike().resolve(forward.value());
        // The surface's convention selects Black (optionally shifted) or Bachelier.
        let (vol, volatility_type, shift) = if tau <= 0.0 {
            (Recorded::zero(), VolatilityType::Black, 0.0)
        } else {
            let surface = state.get_fx_volatility_surface(&inst.pair()?)?;
            (
                surface.volatility_with_forward(inst.expiry_date(), strike, forward)?,
                surface.volatility_type(),
                surface.volatility_shift(),
            )
        };

        let is_call = matches!(inst.option_type(), EuroOptionType::Call);
        let undiscounted =
            forward_option_price(is_call, forward, strike, vol, tau, &volatility_type, shift)?;

        let notional = Recorded::new(trade.notional());
        let side = Recorded::new(trade.side().sign());
        let npv: Recorded = df_quote * undiscounted * notional * side;
        let source = inst.quote_currency();
        let npv = if let Some(target) = state
            .get_market_data_reponse()
            .and_then(MarketData::base_currency)
            .filter(|target| *target != source)
        {
            npv * state.get_exchange_rate(source, target)?
        } else {
            npv
        };
        state.value = Some(npv);

        Recording::stop();
        Ok(npv.value())
    }
}

impl HandleSensitivities<FxEuropeanOptionTrade, FxEuropeanOptionState> for FxEuropeanOptionPricer {
    fn handle_sensitivities(
        &self,
        trade: &FxEuropeanOptionTrade,
        state: &mut FxEuropeanOptionState,
    ) -> Result<SensitivityMap> {
        let value = if let Some(v) = state.value {
            v
        } else {
            let _ = self.handle_value(trade, state)?;
            state
                .value
                .ok_or_else(|| QSError::UnexpectedErr("Missing value in FX option state".into()))?
        };

        value.differentiate_accumulating()?;

        let inst = trade.instrument();
        let policy = self.discount_policy.as_ref().ok_or_else(|| {
            QSError::InvalidValueErr("Discount policy required for FX option pricing".into())
        })?;
        let base_idx = policy.accept(&CurrencyDiscountable {
            currency: inst.base_currency(),
        })?;
        let quote_idx = policy.accept(&CurrencyDiscountable {
            currency: inst.quote_currency(),
        })?;

        let mut ids = Vec::new();
        let mut exposures = Vec::new();

        // Discount curve sensitivities
        for idx in [base_idx, quote_idx] {
            let element = state.get_discount_curve_element(&idx)?;
            for (label, value) in element.curve().pillars().into_iter().flatten() {
                ids.push(label);
                exposures.push(value.derivative().map_or(0.0, |a| a.value()));
            }
        }

        // Volatility surface sensitivities
        for (label, pillar) in state
            .get_fx_volatility_surface(&inst.pair()?)?
            .element()
            .surface()
            .pillars()
            .unwrap_or_default()
        {
            ids.push(label);
            exposures.push(pillar.derivative()?.value());
        }

        // FX spot sensitivities
        if let Some(store) = state.get_fx_store() {
            for (label, value) in store.pillars().into_iter().flatten() {
                ids.push(label);
                exposures.push(value.derivative().map_or(0.0, |a| a.value()));
            }
        }

        Ok(SensitivityMap::default()
            .with_instrument_keys(&ids)
            .with_exposure(&exposures)
            .aggregate())
    }
}

impl Pricer for FxEuropeanOptionPricer {
    type Item = FxEuropeanOptionTrade;
    type Policy = dyn DiscountPolicy;

    fn evaluate(
        &self,
        trade: &FxEuropeanOptionTrade,
        requests: &[Request],
        ctx: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        let eval_date = ctx.evaluation_date();
        let identifier = trade.instrument().identifier();
        if trade.instrument().expiry_date() < eval_date {
            return Ok(EvaluationResults::new(eval_date, identifier)
                .with_price(0.0)
                .with_sensitivities(SensitivityMap::default()));
        }
        let md_request = self.market_data_request(trade).ok_or_else(|| {
            QSError::InvalidValueErr("Missing market-data request for FX option".into())
        })?;

        let mut state = FxEuropeanOptionState {
            value: None,
            market_data: Some(ctx.handle_request(&md_request)?),
        };

        let mut out = EvaluationResults::new(eval_date, identifier);
        for req in requests {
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

    fn market_data_request(&self, trade: &FxEuropeanOptionTrade) -> Option<MarketDataRequest> {
        let policy = self.discount_policy.as_ref()?;
        let inst = trade.instrument();
        let mut elements = Vec::new();
        let mut seen_indices = HashSet::new();

        for ccy in [inst.base_currency(), inst.quote_currency()] {
            if let Ok(idx) = policy.accept(&CurrencyDiscountable { currency: ccy }) {
                if seen_indices.insert(idx.clone()) {
                    elements.push(ConstructedElementRequest::DiscountCurve { market_index: idx });
                }
            }
        }

        elements.push(ConstructedElementRequest::VolatilitySurface {
            market_index: inst.market_index().clone(),
        });

        let mut request = MarketDataRequest::default().with_fx_request(vec![FxRequest::pair(
            inst.base_currency(),
            inst.quote_currency(),
        )]);

        if !elements.is_empty() {
            request = request.with_constructed_elements_request(elements);
        }

        let mut fx = request.fx_request().cloned().unwrap_or_default();
        fx.push(FxRequest::single(inst.quote_currency()));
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
    use std::{
        cell::RefCell,
        collections::{BTreeMap, HashMap},
        rc::Rc,
    };

    use crate::{
        ad::Recorded,
        core::{
            collateral::DiscountPolicy,
            elements::{
                curveelement::DiscountCurveElement,
                volatilitysurfaceelement::VolatilitySurfaceElement,
            },
            marketdatahandling::{
                constructedelementstore::ConstructedElementStore,
                marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            },
            pricer::Pricer,
            request::Request,
            trade::Side,
        },
        currencies::currency::Currency,
        indices::{fxpair::FxPair, marketindex::MarketIndex},
        instruments::{
            equity::equityeuropeanoption::EuroOptionType,
            fx::fxeuropeanoption::{FxEuropeanOption, FxEuropeanOptionTrade},
        },
        math::interpolation::extrapolation::ExtrapolationPolicy,
        models::utils::black_call,
        pricers::fx::fxeuropeanoptionpricer::FxEuropeanOptionPricer,
        quotes::fxstore::FxStore,
        quotes::{
            quote::{Level, Quote, QuoteLevels},
            quotestore::QuoteStore,
        },
        rates::{
            interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        time::{date::Date, daycounter::DayCounter, enums::TimeUnit, period::Period},
        utils::errors::{QSError, Result},
        volatility::{
            interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
            smilemodel::{SabrSmileConfiguration, SmileModel},
            volatilityindexing::{F64Key, SmileType, Strike, VolatilityType},
            volatilitysurfacebuilder::VolatilitySurfaceBuilder,
            volatilitysurfaceconfiguration::VolatilitySurfaceConfiguration,
        },
    };

    /// A simple discount policy that maps each currency to a named market index.
    struct FxDiscountPolicy {
        base_index: MarketIndex,
        base_currency: Currency,
        quote_index: MarketIndex,
        quote_currency: Currency,
    }

    impl DiscountPolicy for FxDiscountPolicy {
        fn accept(
            &self,
            target: &dyn crate::core::collateral::Discountable,
        ) -> Result<MarketIndex> {
            if target.currency() == self.base_currency {
                Ok(self.base_index.clone())
            } else if target.currency() == self.quote_currency {
                Ok(self.quote_index.clone())
            } else {
                Err(QSError::InvalidValueErr(format!(
                    "Unsupported currency: {}",
                    target.currency()
                )))
            }
        }

        fn discount_indices(&self) -> Vec<MarketIndex> {
            vec![self.base_index.clone(), self.quote_index.clone()]
        }
    }

    struct SimpleMarketDataProvider {
        evaluation_date: Date,
        market_data: MarketData,
    }

    impl MarketDataProvider for SimpleMarketDataProvider {
        fn handle_request(&self, _: &MarketDataRequest) -> Result<MarketData> {
            Ok(MarketData::new(
                self.market_data.fixings().clone(),
                self.market_data.constructed_elements().clone(),
            )
            .with_fx_store(self.market_data.fx_store().cloned().unwrap_or_default()))
        }

        fn evaluation_date(&self) -> Date {
            self.evaluation_date
        }
    }

    /// Build market data for an FX option test.
    #[allow(clippy::too_many_arguments)]
    fn setup_fx_option_market_data(
        trade_date: Date,
        expiry_date: Date,
        base_index: &MarketIndex,
        quote_index: &MarketIndex,
        underlying_index: &MarketIndex,
        spot: f64,
        base_rate: f64,
        quote_rate: f64,
        base_ccy: Currency,
        quote_ccy: Currency,
    ) -> Result<MarketData> {
        let days_to_expiry = expiry_date - trade_date;

        let base_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(base_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("base_rate".to_string());

        let quote_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(quote_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("quote_rate".to_string());

        // Flat vol surface across two tenors
        let mut surface_points = BTreeMap::new();
        let strikes: Vec<(F64Key, Recorded)> = vec![
            (F64Key::new(0.90), Recorded::from(0.10)),
            (F64Key::new(1.00), Recorded::from(0.10)),
            (F64Key::new(1.10), Recorded::from(0.10)),
            (F64Key::new(1.20), Recorded::from(0.10)),
            (F64Key::new(1.30), Recorded::from(0.10)),
        ];

        surface_points.insert(
            Period::new(days_to_expiry as i32, TimeUnit::Days),
            strikes.iter().cloned().collect(),
        );
        surface_points.insert(
            Period::new(days_to_expiry as i32 + 365, TimeUnit::Days),
            strikes.iter().cloned().collect(),
        );

        let labels: Vec<String> = ["6m", "18m"]
            .iter()
            .flat_map(|t| {
                [0.90, 1.00, 1.10, 1.20, 1.30]
                    .iter()
                    .map(move |k| format!("vol_{t}_{k}"))
            })
            .collect();

        let vol_surface = Rc::new(RefCell::new(
            InterpolatedVolatilitySurface::new(
                trade_date,
                underlying_index.clone(),
                surface_points,
                VolatilityType::Black,
                SmileType::Strike,
            )
            .with_labels(&labels),
        ));

        let mut constructed_elements = ConstructedElementStore::default();
        constructed_elements.discount_curves_mut().insert(
            base_index.clone(),
            DiscountCurveElement::new(base_index.clone(), Rc::new(RefCell::new(base_curve))),
        );
        constructed_elements.discount_curves_mut().insert(
            quote_index.clone(),
            DiscountCurveElement::new(quote_index.clone(), Rc::new(RefCell::new(quote_curve))),
        );
        constructed_elements.volatility_surfaces_mut().insert(
            underlying_index.clone(),
            VolatilitySurfaceElement::new(underlying_index.clone(), vol_surface),
        );

        let mut fx_store = FxStore::new();
        fx_store.add_fx_rate(base_ccy, quote_ccy, Recorded::new(spot));

        let market_data =
            MarketData::new(HashMap::new(), constructed_elements).with_fx_store(fx_store);

        Ok(market_data)
    }

    #[test]
    fn fx_option_call_price_is_positive() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let expiry_date = trade_date + Period::new(6, TimeUnit::Months);
        let base_ccy = Currency::EUR;
        let quote_ccy = Currency::USD;
        let base_index = MarketIndex::Other("EUR_DISC".to_string());
        let quote_index = MarketIndex::Other("USD_DISC".to_string());
        let fx_pair = FxPair::new(base_ccy, quote_ccy).unwrap();
        let underlying_index = MarketIndex::FxPair(fx_pair);

        let spot = 1.10;
        let strike = 1.12;
        let notional = 1_000_000.0;
        let base_rate = 0.03;
        let quote_rate = 0.05;

        let market_data = setup_fx_option_market_data(
            trade_date,
            expiry_date,
            &base_index,
            &quote_index,
            &underlying_index,
            spot,
            base_rate,
            quote_rate,
            base_ccy,
            quote_ccy,
        )?;

        let option = FxEuropeanOption::new(
            "EURUSD-CALL".to_string(),
            underlying_index.clone(),
            expiry_date,
            Strike::Absolute(strike),
            EuroOptionType::Call,
            base_ccy,
            quote_ccy,
            DayCounter::Actual360,
        );
        let trade = FxEuropeanOptionTrade::new(option, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let mut pricer = FxEuropeanOptionPricer::new();
        pricer.set_discount_policy(Box::new(FxDiscountPolicy {
            base_index,
            base_currency: base_ccy,
            quote_index,
            quote_currency: quote_ccy,
        }));

        let results = pricer.evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".into()))?;

        assert!(
            price > 0.0,
            "Call option price should be positive, got {price}"
        );
        Ok(())
    }

    #[test]
    fn fx_option_put_price_is_positive() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let expiry_date = trade_date + Period::new(6, TimeUnit::Months);
        let base_ccy = Currency::EUR;
        let quote_ccy = Currency::USD;
        let base_index = MarketIndex::Other("EUR_DISC".to_string());
        let quote_index = MarketIndex::Other("USD_DISC".to_string());
        let fx_pair = FxPair::new(base_ccy, quote_ccy).unwrap();
        let underlying_index = MarketIndex::FxPair(fx_pair);

        let spot = 1.10;
        let strike = 1.08;
        let notional = 1_000_000.0;

        let market_data = setup_fx_option_market_data(
            trade_date,
            expiry_date,
            &base_index,
            &quote_index,
            &underlying_index,
            spot,
            0.03,
            0.05,
            base_ccy,
            quote_ccy,
        )?;

        let option = FxEuropeanOption::new(
            "EURUSD-PUT".to_string(),
            underlying_index.clone(),
            expiry_date,
            Strike::Absolute(strike),
            EuroOptionType::Put,
            base_ccy,
            quote_ccy,
            DayCounter::Actual360,
        );
        let trade = FxEuropeanOptionTrade::new(option, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let mut pricer = FxEuropeanOptionPricer::new();
        pricer.set_discount_policy(Box::new(FxDiscountPolicy {
            base_index,
            base_currency: base_ccy,
            quote_index,
            quote_currency: quote_ccy,
        }));

        let results = pricer.evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".into()))?;

        assert!(
            price > 0.0,
            "Put option price should be positive, got {price}"
        );
        Ok(())
    }

    #[test]
    fn fx_option_put_call_parity() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let expiry_date = trade_date + Period::new(6, TimeUnit::Months);
        let base_ccy = Currency::EUR;
        let quote_ccy = Currency::USD;
        let base_index = MarketIndex::Other("EUR_DISC".to_string());
        let quote_index = MarketIndex::Other("USD_DISC".to_string());
        let fx_pair = FxPair::new(base_ccy, quote_ccy).unwrap();
        let underlying_index = MarketIndex::FxPair(fx_pair);

        let spot = 1.10;
        let strike = 1.12;
        let notional = 1.0;
        let base_rate = 0.03;
        let quote_rate = 0.05;

        // Price call
        let md_call = setup_fx_option_market_data(
            trade_date,
            expiry_date,
            &base_index,
            &quote_index,
            &underlying_index,
            spot,
            base_rate,
            quote_rate,
            base_ccy,
            quote_ccy,
        )?;

        let call = FxEuropeanOption::new(
            "EURUSD-CALL".to_string(),
            underlying_index.clone(),
            expiry_date,
            Strike::Absolute(strike),
            EuroOptionType::Call,
            base_ccy,
            quote_ccy,
            DayCounter::Actual360,
        );
        let call_trade = FxEuropeanOptionTrade::new(call, trade_date, notional, Side::LongReceive);

        let call_provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data: md_call,
        };

        let mut pricer = FxEuropeanOptionPricer::new();
        pricer.set_discount_policy(Box::new(FxDiscountPolicy {
            base_index: base_index.clone(),
            base_currency: base_ccy,
            quote_index: quote_index.clone(),
            quote_currency: quote_ccy,
        }));

        let call_price = pricer
            .evaluate(&call_trade, &[Request::Value], &call_provider)?
            .price()
            .unwrap();

        // Price put
        let md_put = setup_fx_option_market_data(
            trade_date,
            expiry_date,
            &base_index,
            &quote_index,
            &underlying_index,
            spot,
            base_rate,
            quote_rate,
            base_ccy,
            quote_ccy,
        )?;

        let put = FxEuropeanOption::new(
            "EURUSD-PUT".to_string(),
            underlying_index.clone(),
            expiry_date,
            Strike::Absolute(strike),
            EuroOptionType::Put,
            base_ccy,
            quote_ccy,
            DayCounter::Actual360,
        );
        let put_trade = FxEuropeanOptionTrade::new(put, trade_date, notional, Side::LongReceive);

        let put_provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data: md_put,
        };

        let put_price = pricer
            .evaluate(&put_trade, &[Request::Value], &put_provider)?
            .price()
            .unwrap();

        // Put-call parity: C - P = DF_quote * (F - K)
        // where F = S * DF_base / DF_quote
        // Use simple compounding (ACT/360) to match FlatForwardTermStructure default
        let tau = DayCounter::Actual360.year_fraction(trade_date, expiry_date);
        let df_base = 1.0 / (1.0 + base_rate * tau);
        let df_quote = 1.0 / (1.0 + quote_rate * tau);
        let forward = spot * df_base / df_quote;
        let expected_diff = df_quote * (forward - strike);

        let actual_diff = call_price - put_price;
        assert!(
            (actual_diff - expected_diff).abs() < 1e-8,
            "Put-call parity violation: C-P={actual_diff}, DF*(F-K)={expected_diff}"
        );

        Ok(())
    }

    #[test]
    fn fx_option_sensitivities_are_computed() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let expiry_date = trade_date + Period::new(6, TimeUnit::Months);
        let base_ccy = Currency::EUR;
        let quote_ccy = Currency::USD;
        let base_index = MarketIndex::Other("EUR_DISC".to_string());
        let quote_index = MarketIndex::Other("USD_DISC".to_string());
        let fx_pair = FxPair::new(base_ccy, quote_ccy).unwrap();
        let underlying_index = MarketIndex::FxPair(fx_pair);

        let spot = 1.10;
        let strike = 1.10;
        let notional = 1_000_000.0;

        let market_data = setup_fx_option_market_data(
            trade_date,
            expiry_date,
            &base_index,
            &quote_index,
            &underlying_index,
            spot,
            0.03,
            0.05,
            base_ccy,
            quote_ccy,
        )?;

        let option = FxEuropeanOption::new(
            "EURUSD-CALL".to_string(),
            underlying_index.clone(),
            expiry_date,
            Strike::Absolute(strike),
            EuroOptionType::Call,
            base_ccy,
            quote_ccy,
            DayCounter::Actual360,
        );
        let trade = FxEuropeanOptionTrade::new(option, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let mut pricer = FxEuropeanOptionPricer::new();
        pricer.set_discount_policy(Box::new(FxDiscountPolicy {
            base_index,
            base_currency: base_ccy,
            quote_index,
            quote_currency: quote_ccy,
        }));

        let results =
            pricer.evaluate(&trade, &[Request::Value, Request::Sensitivities], &provider)?;

        let sensitivities = results
            .sensitivities()
            .ok_or_else(|| QSError::UnexpectedErr("Missing sensitivities".into()))?;

        // Should have non-empty sensitivities
        assert!(
            !sensitivities.instrument_keys().is_empty(),
            "Sensitivities should not be empty"
        );

        // Should have FX spot sensitivity
        let has_fx_sens = sensitivities
            .instrument_keys()
            .iter()
            .any(|k| k.contains("EUR") && k.contains("USD"));
        assert!(has_fx_sens, "Should have FX spot sensitivity");

        // Should have discount curve sensitivities
        let has_rate_sens = sensitivities
            .instrument_keys()
            .iter()
            .any(|k| k.contains("rate"));
        assert!(has_rate_sens, "Should have discount curve sensitivities");

        // Should have vol sensitivities
        let has_vol_sens = sensitivities
            .instrument_keys()
            .iter()
            .any(|k| k.contains("vol"));
        assert!(has_vol_sens, "Should have volatility sensitivities");

        Ok(())
    }

    #[test]
    fn fx_option_short_side_negates_price() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let expiry_date = trade_date + Period::new(6, TimeUnit::Months);
        let base_ccy = Currency::EUR;
        let quote_ccy = Currency::USD;
        let base_index = MarketIndex::Other("EUR_DISC".to_string());
        let quote_index = MarketIndex::Other("USD_DISC".to_string());
        let fx_pair = FxPair::new(base_ccy, quote_ccy).unwrap();
        let underlying_index = MarketIndex::FxPair(fx_pair);
        let spot = 1.10;
        let strike = 1.12;
        let notional = 1_000_000.0;

        // Long trade
        let md_long = setup_fx_option_market_data(
            trade_date,
            expiry_date,
            &base_index,
            &quote_index,
            &underlying_index,
            spot,
            0.03,
            0.05,
            base_ccy,
            quote_ccy,
        )?;
        let option_long = FxEuropeanOption::new(
            "EURUSD-CALL".to_string(),
            underlying_index.clone(),
            expiry_date,
            Strike::Absolute(strike),
            EuroOptionType::Call,
            base_ccy,
            quote_ccy,
            DayCounter::Actual360,
        );
        let long_trade =
            FxEuropeanOptionTrade::new(option_long, trade_date, notional, Side::LongReceive);

        let mut pricer = FxEuropeanOptionPricer::new();
        pricer.set_discount_policy(Box::new(FxDiscountPolicy {
            base_index: base_index.clone(),
            base_currency: base_ccy,
            quote_index: quote_index.clone(),
            quote_currency: quote_ccy,
        }));

        let long_price = pricer
            .evaluate(
                &long_trade,
                &[Request::Value],
                &SimpleMarketDataProvider {
                    evaluation_date: trade_date,
                    market_data: md_long,
                },
            )?
            .price()
            .unwrap();

        // Short trade
        let md_short = setup_fx_option_market_data(
            trade_date,
            expiry_date,
            &base_index,
            &quote_index,
            &underlying_index,
            spot,
            0.03,
            0.05,
            base_ccy,
            quote_ccy,
        )?;
        let option_short = FxEuropeanOption::new(
            "EURUSD-CALL".to_string(),
            underlying_index.clone(),
            expiry_date,
            Strike::Absolute(strike),
            EuroOptionType::Call,
            base_ccy,
            quote_ccy,
            DayCounter::Actual360,
        );
        let short_trade =
            FxEuropeanOptionTrade::new(option_short, trade_date, notional, Side::PayShort);

        let short_price = pricer
            .evaluate(
                &short_trade,
                &[Request::Value],
                &SimpleMarketDataProvider {
                    evaluation_date: trade_date,
                    market_data: md_short,
                },
            )?
            .price()
            .unwrap();

        assert!(
            (long_price + short_price).abs() < 1e-8,
            "Long + Short should be zero, got {long_price} + {short_price}"
        );

        Ok(())
    }

    /// Builds a EUR/USD market whose volatility is a SABR (β = 1) surface.
    fn sabr_fx_market(trade_date: Date, spot: f64) -> Result<MarketData> {
        let pair = MarketIndex::FxPair(FxPair::new(Currency::EUR, Currency::USD)?);
        let mut market = setup_fx_option_market_data(
            trade_date,
            trade_date + Period::new(1, TimeUnit::Years),
            &MarketIndex::Other("EUR_DISC".into()),
            &MarketIndex::Other("USD_DISC".into()),
            &pair,
            spot,
            0.03,
            0.05,
            Currency::EUR,
            Currency::USD,
        )?;
        let mut quotes = QuoteStore::new(trade_date);
        let nodes = [
            ("FxCall_EURUSD_6M_ATM", 0.09),
            ("SabrRho_FxOption_EURUSD_6M", -0.2),
            ("SabrNu_FxOption_EURUSD_6M", 0.8),
            ("FxCall_EURUSD_1Y_ATM", 0.10),
            ("SabrRho_FxOption_EURUSD_1Y", -0.3),
            ("SabrNu_FxOption_EURUSD_1Y", 0.6),
        ];
        for (identifier, value) in nodes {
            quotes.add_quote(Quote::new(
                identifier.parse()?,
                QuoteLevels::with_mid(value),
            ));
        }
        let configuration = VolatilitySurfaceConfiguration::new(
            pair,
            VolatilityType::Black,
            SmileType::Strike,
            nodes
                .iter()
                .map(|(identifier, _)| (*identifier).to_string())
                .collect(),
        )
        .with_smile_model(SmileModel::Sabr(SabrSmileConfiguration::new(1.0)?))
        .with_extrapolation_policy(ExtrapolationPolicy::Flat);
        let surfaces =
            VolatilitySurfaceBuilder::new(vec![configuration]).build(&quotes, Level::Mid)?;
        let mut elements = market.constructed_elements().clone();
        elements.volatility_surfaces_mut().extend(surfaces);
        market = MarketData::new(HashMap::new(), elements)
            .with_fx_store(market.fx_store().cloned().unwrap_or_default());
        Ok(market)
    }

    #[test]
    fn sabr_surface_reprices_atm_for_both_pair_orientations_and_reports_parameter_risk(
    ) -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let expiry_date = trade_date + Period::new(1, TimeUnit::Years);
        let spot = 1.10;
        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data: sabr_fx_market(trade_date, spot)?,
        };
        let pricer = |base: Currency, quote: Currency| {
            let mut pricer = FxEuropeanOptionPricer::new();
            pricer.set_discount_policy(Box::new(FxDiscountPolicy {
                base_index: MarketIndex::Other("EUR_DISC".into()),
                base_currency: Currency::EUR,
                quote_index: MarketIndex::Other("USD_DISC".into()),
                quote_currency: Currency::USD,
            }));
            (pricer, base, quote)
        };
        // The test curves use simple ACT/360 rates.
        let df = |rate: f64| {
            1.0 / rate.mul_add(
                DayCounter::Actual360.year_fraction(trade_date, expiry_date),
                1.0,
            )
        };
        let tau = DayCounter::Actual360.year_fraction(trade_date, expiry_date);
        for (base, quote, forward) in [
            (Currency::EUR, Currency::USD, spot * df(0.03) / df(0.05)),
            (Currency::USD, Currency::EUR, df(0.05) / (spot * df(0.03))),
        ] {
            let (pricer, base, quote) = pricer(base, quote);
            let option = FxEuropeanOption::new(
                "ATM".to_string(),
                MarketIndex::FxPair(FxPair::new(base, quote)?),
                expiry_date,
                Strike::Atm,
                EuroOptionType::Call,
                base,
                quote,
                DayCounter::Actual360,
            );
            let trade = FxEuropeanOptionTrade::new(option, trade_date, 1.0, Side::LongReceive);
            let price = pricer
                .evaluate(&trade, &[Request::Value], &provider)?
                .price()
                .ok_or_else(|| QSError::UnexpectedErr("Missing price".into()))?;
            let quote_rate = if quote == Currency::USD { 0.05 } else { 0.03 };
            let expected = df(quote_rate) * black_call(forward, forward, 0.10, tau)?;
            assert!(
                (price - expected).abs() < 1e-6 * expected,
                "{price} != {expected}"
            );
        }

        let (pricer, base, quote) = pricer(Currency::EUR, Currency::USD);
        let option = FxEuropeanOption::new(
            "OTM".to_string(),
            MarketIndex::FxPair(FxPair::new(base, quote)?),
            expiry_date,
            Strike::Absolute(1.30),
            EuroOptionType::Call,
            base,
            quote,
            DayCounter::Actual360,
        );
        let trade = FxEuropeanOptionTrade::new(option, trade_date, 1.0, Side::LongReceive);
        let results = pricer.evaluate(&trade, &[Request::Sensitivities], &provider)?;
        let sensitivities = results
            .sensitivities()
            .ok_or_else(|| QSError::UnexpectedErr("Missing sensitivities".into()))?;
        for label in [
            "FxCall_EURUSD_1Y_ATM",
            "SabrRho_FxOption_EURUSD_1Y",
            "SabrNu_FxOption_EURUSD_1Y",
        ] {
            let index = sensitivities
                .instrument_keys()
                .iter()
                .position(|key| key == label)
                .ok_or_else(|| QSError::NotFoundErr(label.into()))?;
            assert!(sensitivities.exposure()[index].abs() > 1e-6, "{label}");
        }
        Ok(())
    }
}
