//! Closed-form Black and Bachelier pricing of European swaptions.

use std::collections::HashSet;

use crate::{
    ad::{Recorded, Recording},
    core::{
        collateral::{DiscountPolicy, Discountable},
        evaluationresults::{EvaluationResults, SensitivityMap},
        instrument::Instrument,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            fxrequest::FxRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
        },
        pricer::Pricer,
        pricerconfiguration::{InstrumentType, PricerConfiguration, PricerImplementation},
        pricerstate::PricerState,
        request::{HandleSensitivities, HandleValue, Request},
        trade::Trade,
    },
    instruments::{
        cashflows::cashflowtype::CashflowType,
        rates::europeanswaption::{EuropeanSwaption, EuropeanSwaptionTrade, SwaptionType},
    },
    models::utils::forward_option_price,
    time::{date::Date, enums::TimeUnit, period::Period},
    utils::errors::{QSError, Result},
};

/// Prices physically settled European swaptions with the Black or Bachelier
/// formula, using volatilities from the swaption's volatility cube.
///
/// For a swaption on a swap with fixed payments at `t_i` and accruals `τ_i`:
///
/// - the annuity is `A = Σ τ_i·P(t_i)`, discounted on the curve selected by
///   the [`DiscountPolicy`] (the swaption's index curve when no policy is set);
/// - the forward swap rate is `S = PV_float / A`, where each floating coupon
///   is projected on the index curve with its rate conventions, plus its
///   spread, and discounted like the fixed leg;
/// - the value is `A·N·Black(S, K, σ, T)` for a payer (a call on `S`) and the
///   matching put for a receiver, multiplied by the trade side.
///
/// The cube indexed by the swaption's market index supplies `σ` at the
/// option expiry, the underlying swap tenor (whole months from the first
/// fixed accrual start to the last fixed accrual end), the strike, and the
/// forward swap rate. A Black cube uses Black-76 on `S + shift` and
/// `K + shift`, where the shift is the cube's displacement (zero unless it
/// is a shifted SABR cube). A Normal cube uses Bachelier. Option time `T`
/// runs from the curve reference date to expiry under the index day counter,
/// as in the Black cap pricers.
///
/// Requests: [`Request::Value`], [`Request::Sensitivities`] (curve, cube and
/// FX pillars) and [`Request::FairRate`] with target `0`, which returns the
/// forward swap rate `S`. A swaption whose expiry is before the evaluation
/// date is worth zero.
pub struct ClosedFormBlackSwaptionPricer {
    discount_policy: Option<Box<dyn DiscountPolicy>>,
}

impl ClosedFormBlackSwaptionPricer {
    /// Creates the pricer without a discount policy.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            discount_policy: None,
        }
    }

    /// Builds the pricer selected by a `BlackClosedForm` swaption configuration.
    ///
    /// # Errors
    /// Rejects configurations for another instrument type or pricer.
    pub fn from_configuration(configuration: &PricerConfiguration) -> Result<Self> {
        if configuration.instrument_type() != InstrumentType::EuropeanSwaption
            || !matches!(
                configuration.pricer(),
                PricerImplementation::BlackClosedForm
            )
        {
            return Err(QSError::InvalidValueErr(format!(
                "ClosedFormBlackSwaptionPricer requires a EuropeanSwaption BlackClosedForm configuration, got {:?} {:?}",
                configuration.instrument_type(),
                configuration.pricer()
            )));
        }
        Ok(Self::new())
    }

    /// Computes the AD value and the forward swap rate.
    fn swaption_value(
        &self,
        trade: &EuropeanSwaptionTrade<Recorded>,
        state: &BlackSwaptionState,
    ) -> Result<(Recorded, Recorded)> {
        let swaption = trade.instrument();
        let forward_index = swaption.market_index();
        let discount_index = if let Some(policy) = &self.discount_policy {
            policy.accept(swaption)?
        } else {
            forward_index.clone()
        };
        let rate_definition = forward_index.rate_index_details()?.rate_definition();
        let forward_curve = state.get_discount_curve_element(&forward_index)?.curve();
        let discount_curve = state.get_discount_curve_element(&discount_index)?.curve();
        let reference_date = forward_curve.reference_date();

        let mut annuity = Recorded::zero();
        let mut first_accrual_start = None;
        let mut last_accrual_end = None;
        for cashflow in swaption.underlying().fixed_leg().cashflows() {
            if let CashflowType::FixedRateCoupon(coupon) = cashflow {
                let accrual = coupon
                    .rate()
                    .day_counter()
                    .year_fraction(coupon.accrual_start_date(), coupon.accrual_end_date());
                annuity += discount_curve.discount_factor(coupon.payment_date())? * accrual;
                first_accrual_start.get_or_insert_with(|| coupon.accrual_start_date());
                last_accrual_end = Some(coupon.accrual_end_date());
            }
        }
        let (Some(swap_start), Some(swap_end)) = (first_accrual_start, last_accrual_end) else {
            return Err(QSError::InvalidValueErr(
                "Swaption underlying fixed leg has no coupons".into(),
            ));
        };

        let mut floating_value = Recorded::zero();
        for cashflow in swaption.underlying().floating_leg().cashflows() {
            if let CashflowType::FloatingRateCoupon(coupon) = cashflow {
                let accrual = coupon
                    .day_counter()
                    .year_fraction(coupon.accrual_start_date(), coupon.accrual_end_date());
                let forward = forward_curve.forward_rate(
                    coupon.accrual_start_date(),
                    coupon.accrual_end_date(),
                    rate_definition.compounding(),
                    rate_definition.frequency(),
                )?;
                floating_value += (forward + coupon.spread())
                    * accrual
                    * discount_curve.discount_factor(coupon.payment_date())?;
            }
        }
        if annuity.value() <= 0.0 {
            return Err(QSError::InvalidValueErr(
                "Swaption underlying annuity must be positive".into(),
            ));
        }
        let swap_rate = floating_value / annuity;

        let option_time = rate_definition
            .day_counter()
            .year_fraction(reference_date, swaption.expiry_date())
            .max(0.0);
        let element = state.get_volatility_cube_element(&forward_index)?;
        let cube = element.cube();
        let volatility = if option_time > 0.0 {
            cube.volatility_with_forward(
                swaption.expiry_date(),
                swap_tenor(swap_start, swap_end)?,
                swaption.strike(),
                swap_rate,
            )?
        } else {
            Recorded::zero()
        };
        let undiscounted = forward_option_price(
            matches!(swaption.underlying_type(), SwaptionType::Payer),
            swap_rate,
            swaption.strike(),
            volatility,
            option_time,
            &cube.volatility_type(),
            cube.volatility_shift(),
        )?;
        let value = annuity * undiscounted * trade.notional() * trade.side().sign();
        Ok((value, swap_rate))
    }
}

impl Default for ClosedFormBlackSwaptionPricer {
    fn default() -> Self {
        Self::new()
    }
}

/// Converts the underlying swap's accrual span into whole months, the tenor
/// coordinate used by volatility cubes.
fn swap_tenor(start: Date, end: Date) -> Result<Period> {
    let to_i32 = |value: u32| {
        i32::try_from(value).map_err(|_| QSError::UnexpectedErr("Invalid calendar month".into()))
    };
    let months = (end.year() - start.year()) * 12 + to_i32(end.month())? - to_i32(start.month())?;
    if months <= 0 {
        return Err(QSError::InvalidValueErr(format!(
            "Swaption underlying from {start} to {end} is shorter than one month"
        )));
    }
    Ok(Period::new(months, TimeUnit::Months))
}

/// Market data and AD results shared by value and sensitivity requests.
#[derive(Default)]
struct BlackSwaptionState {
    value: Option<Recorded>,
    swap_rate: Option<Recorded>,
    market_data: Option<MarketData>,
}

impl PricerState for BlackSwaptionState {
    fn get_market_data_reponse(&self) -> Option<&MarketData> {
        self.market_data.as_ref()
    }

    fn get_market_data_reponse_mut(&mut self) -> Option<&mut MarketData> {
        self.market_data.as_mut()
    }
}

impl HandleValue<EuropeanSwaptionTrade<Recorded>, BlackSwaptionState>
    for ClosedFormBlackSwaptionPricer
{
    fn handle_value(
        &self,
        trade: &EuropeanSwaptionTrade<Recorded>,
        state: &mut BlackSwaptionState,
    ) -> Result<f64> {
        Recording::start();
        let value: Result<(Recorded, Recorded)> = (|| {
            Recording::checkpoint();
            state.register_pillars()?;
            let market = state
                .market_data
                .as_mut()
                .ok_or_else(|| QSError::ValueNotSetErr("Swaption market data".into()))?;
            for cube in market
                .constructed_elements_mut()
                .volatility_cubes_mut()
                .values_mut()
            {
                cube.cube_mut().register_pillars();
            }
            let (value, swap_rate) = self.swaption_value(trade, state)?;
            let source = Discountable::currency(trade.instrument());
            let value = if let Some(target) = state
                .get_market_data_reponse()
                .and_then(MarketData::base_currency)
                .filter(|target| *target != source)
            {
                value * state.get_exchange_rate(source, target)?
            } else {
                value
            };
            Ok((value, swap_rate))
        })();
        Recording::stop();

        let (value, swap_rate) = value?;
        state.value = Some(value);
        state.swap_rate = Some(swap_rate);
        Ok(value.value())
    }
}

impl HandleSensitivities<EuropeanSwaptionTrade<Recorded>, BlackSwaptionState>
    for ClosedFormBlackSwaptionPricer
{
    fn handle_sensitivities(
        &self,
        trade: &EuropeanSwaptionTrade<Recorded>,
        state: &mut BlackSwaptionState,
    ) -> Result<SensitivityMap> {
        if state.value.is_none() {
            self.handle_value(trade, state)?;
        }
        let value = state.value.ok_or_else(|| {
            QSError::UnexpectedErr("State does not contain price after value computation".into())
        })?;
        value.differentiate_accumulating()?;

        let mut identifiers = Vec::new();
        let mut exposures = Vec::new();
        let elements = state
            .market_data
            .as_ref()
            .ok_or_else(|| QSError::ValueNotSetErr("Swaption market data".into()))?
            .constructed_elements();
        for curve in elements.discount_curves().values() {
            for (label, pillar) in curve.curve().pillars().into_iter().flatten() {
                identifiers.push(label);
                exposures.push(pillar.derivative()?.value());
            }
        }
        for cube in elements.volatility_cubes().values() {
            for (label, pillar) in cube.cube().pillars().into_iter().flatten() {
                identifiers.push(label);
                exposures.push(pillar.derivative()?.value());
            }
        }
        for (label, exposure) in state.get_fx_sensitivities()? {
            identifiers.push(label);
            exposures.push(exposure);
        }

        Ok(SensitivityMap::default()
            .with_instrument_keys(&identifiers)
            .with_exposure(&exposures)
            .aggregate())
    }
}

impl Pricer for ClosedFormBlackSwaptionPricer {
    type Item = EuropeanSwaptionTrade<Recorded>;
    type Policy = dyn DiscountPolicy;

    fn evaluate(
        &self,
        trade: &Self::Item,
        requests: &[Request],
        context: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        Request::validate(requests)?;
        let evaluation_date = context.evaluation_date();
        let identifier = trade.instrument().identifier();
        for request in requests {
            if let Request::FairRate(target) = request {
                if *target != 0 {
                    return Err(QSError::InvalidValueErr(format!(
                        "Swaption fair rate supports only target 0 (the forward swap rate), got {target}"
                    )));
                }
            }
        }
        if trade.instrument().expiry_date() < evaluation_date {
            return Ok(EvaluationResults::new(evaluation_date, identifier)
                .with_price(0.0)
                .with_sensitivities(SensitivityMap::default()));
        }

        let market_data_request = self
            .market_data_request(trade)
            .ok_or_else(|| QSError::InvalidValueErr("Missing market data request".into()))?;
        let mut state = BlackSwaptionState {
            market_data: Some(context.handle_request(&market_data_request)?),
            ..BlackSwaptionState::default()
        };

        let mut results = EvaluationResults::new(evaluation_date, identifier);
        for request in requests {
            match request {
                Request::Value => {
                    let price = match state.value {
                        Some(value) => value.value(),
                        None => self.handle_value(trade, &mut state)?,
                    };
                    results = results.with_price(price);
                }
                Request::Sensitivities => {
                    results =
                        results.with_sensitivities(self.handle_sensitivities(trade, &mut state)?);
                }
                Request::FairRate(_) => {
                    if state.swap_rate.is_none() {
                        self.handle_value(trade, &mut state)?;
                    }
                    let swap_rate = state.swap_rate.ok_or_else(|| {
                        QSError::UnexpectedErr("Missing forward swap rate".into())
                    })?;
                    results = results.with_fair_rate(swap_rate.value());
                }
                _ => {}
            }
        }
        Ok(results)
    }

    fn market_data_request(&self, trade: &Self::Item) -> Option<MarketDataRequest> {
        let swaption: &EuropeanSwaption<Recorded> = trade.instrument();
        let forward_index = swaption.market_index();
        let mut seen = HashSet::new();
        seen.insert(forward_index.clone());
        let mut elements = vec![
            ConstructedElementRequest::DiscountCurve {
                market_index: forward_index.clone(),
            },
            ConstructedElementRequest::VolatilityCube {
                market_index: forward_index,
            },
        ];
        if let Some(policy) = &self.discount_policy {
            for discount_index in policy.discount_indices() {
                if seen.insert(discount_index.clone()) {
                    elements.push(ConstructedElementRequest::DiscountCurve {
                        market_index: discount_index,
                    });
                }
            }
        }
        Some(
            MarketDataRequest::default()
                .with_constructed_elements_request(elements)
                .with_fx_request(vec![FxRequest::single(Discountable::currency(swaption))]),
        )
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
    use std::{cell::RefCell, f64::consts::PI, rc::Rc};

    use crate::{
        ad::Recorded,
        core::{
            elements::curveelement::DiscountCurveElement,
            makeinstrument::MakeInstrument,
            marketdatahandling::constructedelementstore::ConstructedElementStore,
            pricer::Pricer,
            pricerconfiguration::{InstrumentType, PricerConfiguration, PricerImplementation},
            pricingcontext::PricingContext,
            request::Request,
            trade::{Side, Trade},
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::{
            cashflows::cashflowtype::CashflowType,
            rates::{
                capletfloorlet::{CapletFloorlet, CapletFloorletTrade, CapletFloorletType},
                europeanswaption::{EuropeanSwaptionTrade, SwaptionType},
                makeeuropeanswaption::MakeSwaption,
            },
        },
        math::interpolation::extrapolation::ExtrapolationPolicy,
        pricers::rates::closedformblackcapletpricer::ClosedFormBlackCapletPricer,
        quotes::{
            quote::{Quote, QuoteLevels},
            quotestore::QuoteStore,
        },
        rates::{
            compounding::Compounding, interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        time::{
            date::Date,
            daycounter::DayCounter,
            enums::{Frequency, TimeUnit},
            period::Period,
        },
        utils::errors::{QSError, Result},
        volatility::{
            smilemodel::{SabrSmileConfiguration, SmileModel},
            volatilitycubeconfiguration::VolatilityCubeConfiguration,
            volatilityindexing::{SmileType, VolatilityType},
            volatilitysurfaceconfiguration::VolatilitySurfaceConfiguration,
        },
    };

    use super::ClosedFormBlackSwaptionPricer;

    const NOTIONAL: f64 = 10_000_000.0;
    const CURVE_LABEL: &str = "SOFR_flat";

    fn reference_date() -> Date {
        Date::new(2025, 1, 2)
    }

    /// Builds a flat 3% SOFR market with the given cube and optional caplet surface.
    fn context(
        rate: f64,
        quotes: &[(&str, f64)],
        cube: VolatilityCubeConfiguration,
        surface: Option<VolatilitySurfaceConfiguration>,
    ) -> Result<PricingContext> {
        let mut store = QuoteStore::new(reference_date());
        for &(identifier, value) in quotes {
            store.add_quote(Quote::new(
                identifier.parse()?,
                QuoteLevels::with_mid(value),
            ));
        }
        let curve = FlatForwardTermStructure::new(
            reference_date(),
            Recorded::from(rate),
            RateDefinition::default(),
        )
        .with_pillar_label(CURVE_LABEL.into());
        let mut elements = ConstructedElementStore::default();
        elements.discount_curves_mut().insert(
            MarketIndex::SOFR,
            DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(curve))),
        );
        let mut context = PricingContext::new()
            .with_quote_store(store)
            .with_constructed_elements(elements)
            .with_volatility_cube_configurations(vec![cube]);
        if let Some(surface) = surface {
            context = context.with_volatility_surface_configurations(vec![surface]);
        }
        context.initialize()?;
        Ok(context)
    }

    /// A one-quote interpolated cube extrapolated flat, i.e. a flat volatility.
    fn flat_cube(volatility_type: VolatilityType, identifier: &str) -> VolatilityCubeConfiguration {
        VolatilityCubeConfiguration::new(
            MarketIndex::SOFR,
            volatility_type,
            SmileType::Strike,
            vec![identifier.to_string()],
        )
        .with_extrapolation_policy(ExtrapolationPolicy::Flat)
    }

    const SABR_QUOTES: [(&str, f64); 6] = [
        ("Swaption_USD_SOFR_1Y_5Y_ATM_Normal", 0.0090),
        ("SabrRho_Swaption_USD_SOFR_1Y_5Y", -0.25),
        ("SabrNu_Swaption_USD_SOFR_1Y_5Y", 0.45),
        ("Swaption_USD_SOFR_2Y_5Y_ATM_Normal", 0.0095),
        ("SabrRho_Swaption_USD_SOFR_2Y_5Y", -0.15),
        ("SabrNu_Swaption_USD_SOFR_2Y_5Y", 0.35),
    ];

    fn sabr_context(rate: f64, bump: Option<(&str, f64)>) -> Result<PricingContext> {
        let quotes: Vec<(&str, f64)> = SABR_QUOTES
            .iter()
            .map(|&(identifier, value)| {
                let amount = bump
                    .filter(|(label, _)| *label == identifier)
                    .map_or(0.0, |(_, amount)| amount);
                (identifier, value + amount)
            })
            .collect();
        let cube = VolatilityCubeConfiguration::new(
            MarketIndex::SOFR,
            VolatilityType::Normal,
            SmileType::Strike,
            quotes
                .iter()
                .map(|(identifier, _)| (*identifier).to_string())
                .collect(),
        )
        .with_smile_model(SmileModel::Sabr(SabrSmileConfiguration::new(0.0)?))
        .with_extrapolation_policy(ExtrapolationPolicy::Flat);
        context(rate, &quotes, cube, None)
    }

    fn swaption(
        option_type: SwaptionType,
        strike: f64,
        swap_tenor: Period,
        frequency: Frequency,
    ) -> Result<EuropeanSwaptionTrade<Recorded>> {
        let expiry = reference_date() + Period::new(1, TimeUnit::Years);
        let instrument = MakeSwaption::<Recorded>::default()
            .with_identifier("SWAPTION".into())
            .with_expiry(expiry)
            .with_swap_tenor_date(expiry + swap_tenor)
            .with_strike(strike)
            .with_notional(1.0)
            .with_rate_definition(RateDefinition::new(
                DayCounter::Actual360,
                Compounding::Simple,
                Frequency::Annual,
            ))
            .with_market_index(MarketIndex::SOFR)
            .with_currency(Currency::USD)
            .with_swaption_type(option_type)
            .with_fixed_leg_frequency(frequency)
            .with_floating_leg_frequency(frequency)
            .build()?;
        Ok(EuropeanSwaptionTrade::new(
            instrument,
            reference_date(),
            NOTIONAL,
            Side::LongReceive,
        ))
    }

    fn evaluate(
        trade: &EuropeanSwaptionTrade<Recorded>,
        requests: &[Request],
        context: &PricingContext,
    ) -> Result<(f64, f64)> {
        let results = ClosedFormBlackSwaptionPricer::new().evaluate(trade, requests, context)?;
        Ok((
            results.price().unwrap_or(f64::NAN),
            results.fair_rate().unwrap_or(f64::NAN),
        ))
    }

    /// Fixed-leg annuity `Σ τ_i·P(t_i)` per unit notional on the context curve.
    fn annuity(trade: &EuropeanSwaptionTrade<Recorded>, context: &PricingContext) -> Result<f64> {
        let element = context
            .constructed_elements()
            .discount_curves()
            .get(&MarketIndex::SOFR)
            .ok_or_else(|| QSError::NotFoundErr("SOFR curve".into()))?;
        let curve = element.curve();
        let mut annuity = 0.0;
        for cashflow in trade.instrument().underlying().fixed_leg().cashflows() {
            if let CashflowType::FixedRateCoupon(coupon) = cashflow {
                let accrual = coupon
                    .rate()
                    .day_counter()
                    .year_fraction(coupon.accrual_start_date(), coupon.accrual_end_date());
                annuity = accrual.mul_add(
                    curve.discount_factor(coupon.payment_date())?.value(),
                    annuity,
                );
            }
        }
        Ok(annuity)
    }

    fn option_time() -> Result<f64> {
        Ok(MarketIndex::SOFR
            .rate_index_details()?
            .rate_definition()
            .day_counter()
            .year_fraction(
                reference_date(),
                reference_date() + Period::new(1, TimeUnit::Years),
            ))
    }

    #[test]
    fn configuration_selects_black_closed_form_only() {
        let black = PricerConfiguration::new(
            InstrumentType::EuropeanSwaption,
            PricerImplementation::BlackClosedForm,
            Vec::new(),
        );
        assert!(ClosedFormBlackSwaptionPricer::from_configuration(&black).is_ok());
        let hull_white = PricerConfiguration::new(
            InstrumentType::EuropeanSwaption,
            PricerImplementation::HullWhiteClosedForm,
            Vec::new(),
        );
        assert!(ClosedFormBlackSwaptionPricer::from_configuration(&hull_white).is_err());
    }

    #[test]
    fn payer_minus_receiver_is_the_forward_swap_value() -> Result<()> {
        for (volatility_type, identifier, volatility) in [
            (
                VolatilityType::Black,
                "Swaption_USD_SOFR_1Y_5Y_Absolute_0.03_Black",
                0.25,
            ),
            (
                VolatilityType::Normal,
                "Swaption_USD_SOFR_1Y_5Y_Absolute_0.03_Normal",
                0.009,
            ),
        ] {
            let context = context(
                0.03,
                &[(identifier, volatility)],
                flat_cube(volatility_type.clone(), identifier),
                None,
            )?;
            let tenor = Period::new(5, TimeUnit::Years);
            let strike = 0.028;
            let payer = swaption(SwaptionType::Payer, strike, tenor, Frequency::Annual)?;
            let receiver = swaption(SwaptionType::Receiver, strike, tenor, Frequency::Annual)?;
            let (payer_value, swap_rate) =
                evaluate(&payer, &[Request::Value, Request::FairRate(0)], &context)?;
            let (receiver_value, _) = evaluate(&receiver, &[Request::Value], &context)?;
            let expected = NOTIONAL * annuity(&payer, &context)? * (swap_rate - strike);
            assert!(payer_value > 0.0 && receiver_value > 0.0);
            assert!(
                (payer_value - receiver_value - expected).abs() < 1e-6,
                "{volatility_type:?}: {payer_value} - {receiver_value} != {expected}"
            );
        }
        Ok(())
    }

    #[test]
    fn bachelier_atm_value_is_annuity_times_normal_volatility() -> Result<()> {
        let identifier = "Swaption_USD_SOFR_1Y_5Y_Absolute_0.03_Normal";
        let context = context(
            0.03,
            &[(identifier, 0.0085)],
            flat_cube(VolatilityType::Normal, identifier),
            None,
        )?;
        let tenor = Period::new(5, TimeUnit::Years);
        let probe = swaption(SwaptionType::Payer, 0.03, tenor, Frequency::Annual)?;
        let (_, swap_rate) = evaluate(&probe, &[Request::FairRate(0)], &context)?;
        let atm = swaption(SwaptionType::Receiver, swap_rate, tenor, Frequency::Annual)?;
        let (value, _) = evaluate(&atm, &[Request::Value], &context)?;
        let expected =
            NOTIONAL * annuity(&atm, &context)? * 0.0085 * (option_time()? / (2.0 * PI)).sqrt();
        assert!((value - expected).abs() < 1e-6, "{value} != {expected}");
        Ok(())
    }

    #[test]
    fn single_period_swaption_matches_black_caplet() -> Result<()> {
        let cube_quote = "Swaption_USD_SOFR_1Y_3M_Absolute_0.03_Black";
        let surface_quote = "CapletFloorlet_USD_SOFR_3M_1Y_Absolute_0.03_Straddle_Black";
        let surface = VolatilitySurfaceConfiguration::new(
            MarketIndex::SOFR,
            VolatilityType::Black,
            SmileType::Strike,
            vec![surface_quote.to_string()],
        )
        .with_extrapolation_policy(ExtrapolationPolicy::Flat);
        let context = context(
            0.03,
            &[(cube_quote, 0.22), (surface_quote, 0.22)],
            flat_cube(VolatilityType::Black, cube_quote),
            Some(surface),
        )?;
        let strike = 0.031;
        let trade = swaption(
            SwaptionType::Payer,
            strike,
            Period::new(3, TimeUnit::Months),
            Frequency::Quarterly,
        )?;
        let coupons: Vec<_> = trade
            .instrument()
            .underlying()
            .floating_leg()
            .cashflows()
            .iter()
            .filter_map(|cashflow| match cashflow {
                CashflowType::FloatingRateCoupon(coupon) => Some(coupon),
                _ => None,
            })
            .collect();
        let [coupon] = coupons.as_slice() else {
            return Err(QSError::UnexpectedErr(
                "expected one floating period".into(),
            ));
        };
        let caplet = CapletFloorlet::new(
            "CAPLET".into(),
            MarketIndex::SOFR,
            Currency::USD,
            trade.instrument().expiry_date(),
            coupon.accrual_start_date(),
            coupon.accrual_end_date(),
            coupon.payment_date(),
            CapletFloorletType::Caplet,
            crate::volatility::volatilityindexing::Strike::Absolute(strike),
        );
        let caplet_value = ClosedFormBlackCapletPricer::new()
            .evaluate(
                &CapletFloorletTrade::new(caplet, reference_date(), NOTIONAL, Side::LongReceive),
                &[Request::Value],
                &context,
            )?
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("missing caplet price".into()))?;
        let (swaption_value, _) = evaluate(&trade, &[Request::Value], &context)?;
        assert!(caplet_value > 0.0);
        assert!(
            (swaption_value - caplet_value).abs() < 1e-8 * caplet_value,
            "swaption {swaption_value} != caplet {caplet_value}"
        );
        Ok(())
    }

    #[test]
    fn sabr_cube_reprices_atm_quote_and_shows_a_smile() -> Result<()> {
        let context = sabr_context(0.03, None)?;
        let tenor = Period::new(5, TimeUnit::Years);
        let probe = swaption(SwaptionType::Payer, 0.03, tenor, Frequency::Annual)?;
        let (_, swap_rate) = evaluate(&probe, &[Request::FairRate(0)], &context)?;
        let annuity = annuity(&probe, &context)?;
        let atm = swaption(SwaptionType::Payer, swap_rate, tenor, Frequency::Annual)?;
        let (atm_value, _) = evaluate(&atm, &[Request::Value], &context)?;
        let expected = NOTIONAL * annuity * 0.0090 * (option_time()? / (2.0 * PI)).sqrt();
        assert!(
            (atm_value - expected).abs() < 1e-6,
            "{atm_value} != {expected}"
        );

        // With ρ < 0 the normal smile is skewed: low strikes carry more volatility.
        let implied_normal_volatility = |option_type, strike: f64| -> Result<f64> {
            let trade = swaption(option_type, strike, tenor, Frequency::Annual)?;
            let (value, _) = evaluate(&trade, &[Request::Value], &context)?;
            let undiscounted = value / (NOTIONAL * annuity);
            let mut low = 1e-6;
            let mut high = 0.05;
            for _ in 0..200 {
                let middle = f64::midpoint(low, high);
                let price = crate::models::utils::forward_option_price(
                    matches!(option_type, SwaptionType::Payer),
                    swap_rate,
                    strike,
                    middle,
                    option_time()?,
                    &VolatilityType::Normal,
                    0.0,
                )?;
                if price > undiscounted {
                    high = middle;
                } else {
                    low = middle;
                }
            }
            Ok(f64::midpoint(low, high))
        };
        let low_strike = implied_normal_volatility(SwaptionType::Receiver, swap_rate - 0.01)?;
        let high_strike = implied_normal_volatility(SwaptionType::Payer, swap_rate + 0.01)?;
        assert!(low_strike > 0.0090 && low_strike > high_strike);
        Ok(())
    }

    #[test]
    fn sabr_quote_and_curve_sensitivities_match_bump_and_reprice() -> Result<()> {
        let tenor = Period::new(5, TimeUnit::Years);
        let trade = swaption(
            SwaptionType::Payer,
            0.034,
            Period::new(5, TimeUnit::Years),
            Frequency::Annual,
        )?;
        let context = sabr_context(0.03, None)?;
        let results = ClosedFormBlackSwaptionPricer::new().evaluate(
            &trade,
            &[Request::Value, Request::Sensitivities],
            &context,
        )?;
        let sensitivities = results
            .sensitivities()
            .ok_or_else(|| QSError::UnexpectedErr("missing sensitivities".into()))?;
        let exposure = |label: &str| -> Result<f64> {
            sensitivities
                .instrument_keys()
                .iter()
                .position(|key| key == label)
                .map(|index| sensitivities.exposure()[index])
                .ok_or_else(|| QSError::NotFoundErr(format!("sensitivity {label}")))
        };
        let price = |context: &PricingContext| -> Result<f64> {
            Ok(evaluate(
                &swaption(SwaptionType::Payer, 0.034, tenor, Frequency::Annual)?,
                &[Request::Value],
                context,
            )?
            .0)
        };
        for (label, _) in SABR_QUOTES {
            let bump = 1e-6;
            let up = price(&sabr_context(0.03, Some((label, bump)))?)?;
            let down = price(&sabr_context(0.03, Some((label, -bump)))?)?;
            let finite_difference = (up - down) / (2.0 * bump);
            let ad = exposure(label)?;
            assert!(
                (ad - finite_difference).abs() <= 1e-5 * finite_difference.abs().max(1.0),
                "{label}: AD {ad} != FD {finite_difference}"
            );
        }
        // Curve risk includes the move of the SABR smile with the forward.
        let bump = 1e-6;
        let finite_difference = (price(&sabr_context(0.03 + bump, None)?)?
            - price(&sabr_context(0.03 - bump, None)?)?)
            / (2.0 * bump);
        let ad = exposure(CURVE_LABEL)?;
        assert!(
            (ad - finite_difference).abs() <= 1e-5 * finite_difference.abs(),
            "curve: AD {ad} != FD {finite_difference}"
        );
        Ok(())
    }
}
