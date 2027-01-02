use std::collections::HashSet;

use crate::{
    ad::{recorded::Recorded, recording::Recording},
    core::{
        collateral::{DiscountPolicy, Discountable},
        evaluation::{evaluationresults::EvaluationResults, sensitivitymap::SensitivityMap},
        instrument::{AssetClass, Instrument},
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            marketrequesttypes::fxrequest::FXRequest,
        },
        pillars::Pillars,
        pricer::Pricer,
        pricerstate::PricerState,
        request::{HandleSensitivities, HandleValue, Request},
        trade::Trade,
    },
    currencies::currency::Currency,
    instruments::{
        equity::equityeuropeanoption::EuroOptionType, fx::fxeuropeanoption::FXEuropeanOptionTrade,
    },
    models::brownianmotion::brownianmotionmodel::BrownianMotion,
    utils::errors::{QSError, Result},
};

/// State struct for storing intermediate values during FX option pricing.
#[derive(Default)]
struct FXEuropeanOptionState {
    value: Option<Recorded>,
    market_data: Option<MarketData>,
}

impl PricerState for FXEuropeanOptionState {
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
        AssetClass::FX
    }

    fn currency(&self) -> Currency {
        self.currency
    }
}

/// Prices European currency options with the Garman–Kohlhagen formula.
///
/// For EUR/USD, quote spot and strike in USD per EUR and give the notional
/// in EUR. Let `D_EUR` and `D_USD` be the discount factors to expiry.
/// The forward rate is `spot * D_EUR / D_USD`. Multiply the undiscounted
/// Black payoff per EUR by `D_USD`, the EUR notional and the trade sign to
/// obtain the signed present value in USD.
///
/// The [discount policy](DiscountPolicy) selects both currency curves.
/// When the market specifies another reporting currency, the pricer converts
/// the result at spot and includes the conversion in the sensitivities.
///
/// The option's day-count convention gives the year fraction from the
/// base currency curve's reference date to expiry. Use a positive forward
/// and strike with lognormal volatility. At zero volatility the price is
/// the discounted intrinsic value of the option on the forward.
pub struct FXEuropeanOptionPricer {
    discount_policy: Option<Box<dyn DiscountPolicy>>,
}

impl FXEuropeanOptionPricer {
    /// Creates a new [`FXEuropeanOptionPricer`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            discount_policy: None,
        }
    }
}

impl Default for FXEuropeanOptionPricer {
    fn default() -> Self {
        Self::new()
    }
}

impl HandleValue<FXEuropeanOptionTrade, FXEuropeanOptionState> for FXEuropeanOptionPricer {
    fn handle_value(
        &self,
        trade: &FXEuropeanOptionTrade,
        state: &mut FXEuropeanOptionState,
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
        let vol = if tau <= 0.0 {
            Recorded::zero()
        } else {
            state
                .get_fx_volatility_surface(&inst.pair()?)?
                .volatility_from_date(inst.expiry_date(), strike)?
        };

        let is_call = matches!(inst.option_type(), EuroOptionType::Call);
        let undiscounted = if tau <= 0.0 || vol.value().abs() < f64::EPSILON {
            let payoff: Recorded = match inst.option_type() {
                EuroOptionType::Call => forward - strike,
                EuroOptionType::Put => Recorded::from(strike) - forward,
            };
            payoff.max(Recorded::zero())
        } else {
            BrownianMotion::<Recorded>::closed_form_price(forward, strike, vol, tau, is_call)?
        };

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

impl HandleSensitivities<FXEuropeanOptionTrade, FXEuropeanOptionState> for FXEuropeanOptionPricer {
    fn handle_sensitivities(
        &self,
        trade: &FXEuropeanOptionTrade,
        state: &mut FXEuropeanOptionState,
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

        SensitivityMap::default()
            .with_instrument_keys(&ids)
            .with_exposure(&exposures)
            .aggregate()
    }
}

impl Pricer for FXEuropeanOptionPricer {
    type Item = FXEuropeanOptionTrade;
    type Policy = dyn DiscountPolicy;

    fn evaluate(
        &self,
        trade: &FXEuropeanOptionTrade,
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

        let mut state = FXEuropeanOptionState {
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

    fn market_data_request(&self, trade: &FXEuropeanOptionTrade) -> Option<MarketDataRequest> {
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

        let mut request = MarketDataRequest::default().with_fx_request(vec![FXRequest::pair(
            inst.base_currency(),
            inst.quote_currency(),
        )]);

        if !elements.is_empty() {
            request = request.with_constructed_elements_request(elements);
        }

        let mut fx = request.fx_request().cloned().unwrap_or_default();
        fx.push(FXRequest::single(inst.quote_currency()));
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

    use super::FXEuropeanOptionPricer;
    use crate::{
        ad::recorded::Recorded,
        core::{
            collateral::{DiscountPolicy, Discountable},
            elements::{
                curveelement::DiscountCurveElement,
                volatilitysurfaceelement::VolatilitySurfaceElement,
            },
            evaluation::evaluationresults::EvaluationResults,
            marketdatahandling::{
                constructedelementstore::ConstructedElementStore,
                marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            },
            pricer::Pricer,
            request::Request,
            trade::Side,
        },
        currencies::currency::Currency,
        indices::{fxpair::FXPair, marketindex::MarketIndex},
        instruments::{
            equity::equityeuropeanoption::EuroOptionType,
            fx::fxeuropeanoption::{FXEuropeanOption, FXEuropeanOptionTrade},
        },
        quotes::fxstore::FXStore,
        rates::{
            interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        time::{date::Date, daycounter::DayCounter, enums::TimeUnit, period::Period},
        utils::errors::{QSError, Result},
        volatility::{
            surfaces::interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
            volatilityindexing::{F64Key, SmileType, Strike, VolatilityType},
        },
    };

    /// A simple discount policy that maps each currency to a named market index.
    struct FXDiscountPolicy {
        base_index: MarketIndex,
        base_currency: Currency,
        quote_index: MarketIndex,
        quote_currency: Currency,
    }

    impl DiscountPolicy for FXDiscountPolicy {
        fn accept(&self, target: &dyn Discountable) -> Result<MarketIndex> {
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
            Ok(self.market_data.clone())
        }

        fn evaluation_date(&self) -> Date {
            self.evaluation_date
        }
    }

    /// Build market data for an FX option test.
    const EUR_NOTIONAL: f64 = 1_000_000.0;
    const EUR_RATE: f64 = 0.03;
    const USD_RATE: f64 = 0.05;
    const USD_PER_EUR: f64 = 1.10;

    fn eur_usd_market(
        trade_date: Date,
        expiry_date: Date,
        pair: &MarketIndex,
        spot: f64,
    ) -> Result<MarketData> {
        let days_to_expiry = i32::try_from(expiry_date - trade_date).map_err(|_| {
            QSError::InvalidValueErr("FX option expiry outside the supported period".into())
        })?;

        let base_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(EUR_RATE),
            RateDefinition::default(),
        )
        .with_pillar_label("base_rate".to_string());

        let quote_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(USD_RATE),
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
            Period::new(days_to_expiry, TimeUnit::Days),
            strikes.iter().cloned().collect(),
        );
        surface_points.insert(
            Period::new(days_to_expiry + 365, TimeUnit::Days),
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
                pair.clone(),
                surface_points,
                VolatilityType::Black,
                SmileType::Strike,
            )
            .with_labels(&labels),
        ));

        let mut constructed_elements = ConstructedElementStore::default();
        constructed_elements.discount_curves_mut().insert(
            MarketIndex::ESTR,
            DiscountCurveElement::new(MarketIndex::ESTR, Rc::new(RefCell::new(base_curve))),
        );
        constructed_elements.discount_curves_mut().insert(
            MarketIndex::SOFR,
            DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(quote_curve))),
        );
        constructed_elements.volatility_surfaces_mut().insert(
            pair.clone(),
            VolatilitySurfaceElement::new(pair.clone(), vol_surface),
        );

        let mut fx_store = FXStore::new();
        fx_store.add_fx_rate(Currency::EUR, Currency::USD, Recorded::new(spot));

        Ok(MarketData::new(HashMap::new(), constructed_elements).with_fx_store(fx_store))
    }

    fn price_eur_usd(
        kind: EuroOptionType,
        strike: f64,
        side: Side,
        notional: f64,
        spot: f64,
        requests: &[Request],
    ) -> Result<EvaluationResults> {
        let today = Date::new(2025, 1, 2);
        let expiry = today + Period::new(6, TimeUnit::Months);
        let pair = MarketIndex::FXPair(FXPair::new(Currency::EUR, Currency::USD)?);
        let provider = SimpleMarketDataProvider {
            evaluation_date: today,
            market_data: eur_usd_market(today, expiry, &pair, spot)?,
        };
        let option = FXEuropeanOption::new(
            "EURUSD-6M".into(),
            pair,
            expiry,
            Strike::Absolute(strike),
            kind,
            Currency::EUR,
            Currency::USD,
            DayCounter::Actual360,
        );
        let trade = FXEuropeanOptionTrade::new(option, today, notional, side);
        let mut pricer = FXEuropeanOptionPricer::new();
        pricer.set_discount_policy(Box::new(FXDiscountPolicy {
            base_index: MarketIndex::ESTR,
            base_currency: Currency::EUR,
            quote_index: MarketIndex::SOFR,
            quote_currency: Currency::USD,
        }));
        pricer.evaluate(&trade, requests, &provider)
    }

    #[test]
    fn eur_usd_put_call_parity_discounting_each_currency_separately() -> crate::TestResult {
        // Six months from January 2 to July 2 span 181 days in 2025.
        let years = 181.0 / 360.0;
        let eur_discount = 1.0 / EUR_RATE.mul_add(years, 1.0);
        let usd_discount = 1.0 / USD_RATE.mul_add(years, 1.0);
        for strike in [1.08, 1.12] {
            let premium = |kind| -> Result<f64> {
                price_eur_usd(
                    kind,
                    strike,
                    Side::LongReceive,
                    1.0,
                    USD_PER_EUR,
                    &[Request::Value],
                )?
                .price()
                .ok_or_else(|| QSError::ValueNotSetErr("Premium in USD per EUR".into()))
            };
            let call = premium(EuroOptionType::Call)?;
            let put = premium(EuroOptionType::Put)?;
            assert!(call > 0.0 && put > 0.0);
            let forward_value = f64::mul_add(strike, -usd_discount, USD_PER_EUR * eur_discount);
            assert!((call - put - forward_value).abs() < 1e-8);
        }
        Ok(())
    }

    #[test]
    fn selling_an_option_reverses_the_premium_and_each_market_sensitivity() -> crate::TestResult {
        for (kind, strike) in [(EuroOptionType::Call, 1.12), (EuroOptionType::Put, 1.08)] {
            let evaluate = |side| {
                price_eur_usd(
                    kind,
                    strike,
                    side,
                    EUR_NOTIONAL,
                    USD_PER_EUR,
                    &[Request::Value, Request::Sensitivities],
                )
            };
            let bought = evaluate(Side::LongReceive)?;
            let sold = evaluate(Side::ShortPay)?;
            let premium = bought.price().ok_or("long premium")?;
            assert!(premium > 0.0);
            assert!((premium + sold.price().ok_or("short premium")?).abs() < 1e-8);
            let long = bought.sensitivities().ok_or("long risk")?;
            let short = sold.sensitivities().ok_or("short risk")?;
            assert_eq!(long.instrument_keys(), short.instrument_keys());
            assert_ne!(long.exposure(), [0.0_f64; 0]);
            for (buy_risk, sell_risk) in long.exposure().iter().zip(short.exposure()) {
                assert!((buy_risk + sell_risk).abs() < 1e-8);
            }
        }
        Ok(())
    }

    #[test]
    fn call_delta_matches_repricing_and_vega_belongs_to_the_quoted_strike() -> crate::TestResult {
        let evaluate = |spot, requests: &[Request]| {
            price_eur_usd(
                EuroOptionType::Call,
                1.10,
                Side::LongReceive,
                EUR_NOTIONAL,
                spot,
                requests,
            )
        };
        let result = evaluate(USD_PER_EUR, &[Request::Value, Request::Sensitivities])?;
        let risk = result.sensitivities().ok_or("call sensitivities")?;
        let derivative = |key: &str| {
            risk.instrument_keys()
                .iter()
                .zip(risk.exposure())
                .find_map(|(label, &amount)| (label == key).then_some(amount))
                .ok_or_else(|| format!("Missing sensitivity to {key}"))
        };
        let bump = 1e-5;
        let above = evaluate(USD_PER_EUR + bump, &[Request::Value])?
            .price()
            .ok_or("higher spot")?;
        let below = evaluate(USD_PER_EUR - bump, &[Request::Value])?
            .price()
            .ok_or("lower spot")?;
        let delta = (above - below) / (2.0 * bump);
        assert!(delta > 0.0 && delta < EUR_NOTIONAL);
        assert!((derivative("EUR/USD")? - delta).abs() < 0.1);
        assert!(derivative("base_rate")? < 0.0);
        assert!(derivative("quote_rate")? > 0.0);
        assert!(derivative("vol_6m_1.1")? > 0.0);
        for (label, amount) in risk.instrument_keys().iter().zip(risk.exposure()) {
            if label.starts_with("vol_") && label != "vol_6m_1.1" {
                assert!(amount.abs() < 1e-8, "unexpected vega for {label}");
            }
        }
        Ok(())
    }
}
