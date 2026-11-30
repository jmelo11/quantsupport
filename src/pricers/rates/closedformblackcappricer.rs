use crate::{
    ad::{Recorded, Recording},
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
        request::{HandleSensitivities, HandleValue, Request},
        trade::Trade,
    },
    instruments::rates::{capfloor::CapFloorTrade, capletfloorlet::CapletFloorletType},
    models::utils::forward_option_price,
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::{Strike, VolatilityType},
};
use std::collections::HashSet;

/// Prices a cap/floor strip by summing Black or Bachelier caplet/floorlet values.
///
/// The forward rate for the period is derived from the discount curve using
/// the rate conventions in the market index metadata, not an instrument-level
/// rate definition. Accrual uses that index's day count. Option expiry is measured
/// from evaluation to fixing; historical fixings determine fixed-but-unpaid payoffs.
///
/// The surface's volatility type selects the formula: Black-76 (on forwards
/// and strikes displaced by the surface's shift) for Black surfaces and
/// Bachelier for Normal surfaces. Each caplet queries the surface with its
/// projected forward, so SABR smiles move with the curve.
///
/// The effective strike is resolved from the instrument's [`Strike`] before
/// querying the volatility surface.
/// `Strike::Relative(p)` means `F * (1 + p)` here, unlike the additive
/// `Strike::resolve` helper.
///
/// When a [`DiscountPolicy`] is set, the pricer uses the CSA discount curve
/// for payment discounting instead of the instrument's `market_index` curve.
///
/// ## Example
/// ```rust
/// use quantsupport::prelude::*;
///
/// let pricer = ClosedFormBlackCapPricer::new();
///
/// // Build a cap/floor strip:
/// let cap = MakeCapFloor::default()
///     .with_identifier("CAP-3Y".to_string())
///     .with_start_date(Date::new(2024, 1, 1))
///     .with_maturity_date(Date::new(2027, 1, 1))
///     .with_strike(0.04)
///     .with_notional(5_000_000.0)
///     .with_market_index(MarketIndex::SOFR)
///     .with_currency(Currency::USD)
///     .with_cap_floor_type(CapFloorType::Cap)
///     .with_frequency(Frequency::Quarterly)
///     .build()
///     .expect("failed to build cap");
///
/// let trade = CapFloorTrade::new(
///     cap, Date::new(2023, 12, 29), 5_000_000.0, Side::LongReceive,
/// );
/// assert_eq!(trade.notional(), 5_000_000.0);
/// ```
pub struct ClosedFormBlackCapPricer {
    discount_policy: Option<Box<dyn DiscountPolicy>>,
}

impl ClosedFormBlackCapPricer {
    /// Creates a new [`ClosedFormBlackCapPricer`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            discount_policy: None,
        }
    }
}

impl Default for ClosedFormBlackCapPricer {
    fn default() -> Self {
        Self::new()
    }
}

/// State for Black caplet/floorlet pricing.
#[derive(Default)]
struct BlackCapState {
    value: Option<Recorded>,
    market_data: Option<MarketData>,
}

impl PricerState for BlackCapState {
    fn get_market_data_reponse(&self) -> Option<&MarketData> {
        self.market_data.as_ref()
    }

    fn get_market_data_reponse_mut(&mut self) -> Option<&mut MarketData> {
        self.market_data.as_mut()
    }
}

impl HandleValue<CapFloorTrade, BlackCapState> for ClosedFormBlackCapPricer {
    fn handle_value(&self, trade: &CapFloorTrade, state: &mut BlackCapState) -> Result<f64> {
        let caplets = trade.instrument().caplet_floorlets();
        let cap = trade.instrument();
        let index = cap.market_index();
        let discount_index = if let Some(policy) = &self.discount_policy {
            policy.accept(cap)?
        } else {
            index.clone()
        };
        let rate_def = index.rate_index_details()?.rate_definition();
        let evaluation_date = state
            .get_discount_curve_element(&index)?
            .curve()
            .reference_date();

        Recording::start();
        Recording::checkpoint();
        state.register_pillars()?;
        let mut npv = Recorded::zero();
        for c in caplets {
            let fixing_date = c.fixing_date();
            let start_date = c.start_accrual_date();
            let end_date = c.end_accrual_date();
            let payment_date = c.payment_date();
            if payment_date < evaluation_date {
                continue;
            }
            let yf = c
                .day_counter()
                .unwrap_or_else(|| rate_def.day_counter())
                .year_fraction(start_date, end_date);

            // Remaining option time from the market evaluation date
            let tau = rate_def
                .day_counter()
                .year_fraction(evaluation_date, fixing_date)
                .max(0.0);

            // Forward rate using the conventions from the caplet's rate definition
            let fwd: Recorded = if fixing_date < evaluation_date
                && state
                    .get_market_data_reponse()
                    .is_some_and(MarketData::anchor_fixings)
            {
                Recorded::from(state.get_fixing(&index, fixing_date)?)
            } else {
                state
                    .get_discount_curve_element(&index)?
                    .curve()
                    .forward_rate(
                        start_date,
                        end_date,
                        rate_def.compounding(),
                        rate_def.frequency(),
                    )?
            };

            // Resolve effective strike from the instrument's strike specification
            let effective_strike = match c.strike() {
                Strike::Absolute(k) => k,
                Strike::Atm => fwd.value(),
                Strike::Relative(pct) => fwd.value() * (1.0 + pct),
            };

            // Payment discounting uses CSA collateral curve when a discount policy is provided.
            let df_pay = state
                .get_discount_curve_element(&discount_index)?
                .curve()
                .discount_factor(payment_date)?;

            // The surface's convention selects Black (optionally shifted) or Bachelier.
            let (vol, volatility_type, shift) = if tau <= 0.0 {
                (Recorded::zero(), VolatilityType::Black, 0.0)
            } else {
                let element = state.get_volatility_surface_element(&index)?;
                let surface = element.surface();
                (
                    surface.volatility_with_forward(fixing_date, effective_strike, fwd)?,
                    surface.volatility_type(),
                    surface.volatility_shift(),
                )
            };

            let undiscounted = forward_option_price(
                matches!(c.payoff_type(), CapletFloorletType::Caplet),
                fwd,
                effective_strike,
                vol,
                tau,
                &volatility_type,
                shift,
            )?;

            let value = df_pay * undiscounted * yf * trade.notional();
            npv += value;
        }
        let source = Discountable::currency(cap);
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
        Ok(npv.value())
    }
}

impl HandleSensitivities<CapFloorTrade, BlackCapState> for ClosedFormBlackCapPricer {
    fn handle_sensitivities(
        &self,
        trade: &CapFloorTrade,
        state: &mut BlackCapState,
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

        let cap = trade.instrument();
        let index = cap.market_index();
        let policy_discount_index = if let Some(policy) = &self.discount_policy {
            Some(policy.accept(cap)?)
        } else {
            None
        };

        let mut ids = Vec::new();
        let mut exposures = Vec::new();

        // Discount curve sensitivities
        let discount_index = policy_discount_index.as_ref().unwrap_or(&index);
        for (label, pillar) in state
            .get_discount_curve_element(discount_index)?
            .curve()
            .pillars()
            .unwrap_or_default()
        {
            ids.push(label);
            exposures.push(pillar.derivative()?.value());
        }

        // Forward curve sensitivities
        let fwd_index = trade.instrument().market_index();
        if &fwd_index != discount_index {
            for (label, pillar) in state
                .get_discount_curve_element(&fwd_index)?
                .curve()
                .pillars()
                .unwrap_or_default()
            {
                ids.push(label);
                exposures.push(pillar.derivative()?.value());
            }
        }

        // Volatility surface sensitivities
        for (label, pillar) in state
            .get_volatility_surface_element(&index)?
            .surface()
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

        Ok(SensitivityMap::default()
            .with_instrument_keys(&ids)
            .with_exposure(&exposures)
            .aggregate())
    }
}

impl Pricer for ClosedFormBlackCapPricer {
    type Item = CapFloorTrade;
    type Policy = dyn DiscountPolicy;

    fn evaluate(
        &self,
        trade: &CapFloorTrade,
        requests: &[Request],
        ctx: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        let eval_date = ctx.evaluation_date();
        let caplet = trade.instrument();
        let identifier = caplet.identifier();
        if caplet
            .caplet_floorlets()
            .iter()
            .all(|c| c.payment_date() < eval_date)
        {
            return Ok(EvaluationResults::new(eval_date, identifier)
                .with_price(0.0)
                .with_sensitivities(SensitivityMap::default()));
        }

        let md_request = self
            .market_data_request(trade)
            .ok_or_else(|| QSError::InvalidValueErr("Missing market data request".into()))?
            .with_fixings_request(if ctx.anchor_fixings() {
                caplet
                    .caplet_floorlets()
                    .iter()
                    .filter(|c| c.fixing_date() < eval_date && c.payment_date() >= eval_date)
                    .map(|c| FixingRequest::new(c.market_index(), c.fixing_date()))
                    .collect()
            } else {
                Vec::new()
            });

        let mut results = EvaluationResults::new(eval_date, identifier);
        let mut state = BlackCapState {
            value: None,
            market_data: Some(ctx.handle_request(&md_request)?),
        };

        for request in requests {
            match request {
                Request::Value => {
                    let price = self.handle_value(trade, &mut state)?;
                    results = results.with_price(price);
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

    fn market_data_request(&self, trade: &CapFloorTrade) -> Option<MarketDataRequest> {
        let index = trade.instrument().market_index();
        let mut elements = vec![
            ConstructedElementRequest::DiscountCurve {
                market_index: index.clone(),
            },
            ConstructedElementRequest::VolatilitySurface {
                market_index: index.clone(),
            },
        ];
        let fixings = Vec::new();

        let mut seen_indices = HashSet::new();
        seen_indices.insert(index);

        if let Some(policy) = &self.discount_policy {
            for policy_index in policy.discount_indices() {
                if seen_indices.insert(policy_index.clone()) {
                    elements.push(ConstructedElementRequest::DiscountCurve {
                        market_index: policy_index,
                    });
                }
            }
        }

        let mut request = MarketDataRequest::default()
            .with_constructed_elements_request(elements)
            .with_fixings_request(fixings);
        let mut fx = request.fx_request().cloned().unwrap_or_default();
        fx.push(FxRequest::single(Discountable::currency(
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
    use std::{
        cell::RefCell,
        collections::{BTreeMap, HashMap},
        rc::Rc,
    };

    use super::ClosedFormBlackCapPricer;
    use crate::{
        ad::Recorded,
        core::{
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
        indices::marketindex::MarketIndex,
        instruments::rates::{
            capfloor::{CapFloor, CapFloorTrade, CapFloorType},
            capletfloorlet::{CapletFloorlet, CapletFloorletType},
        },
        math::probability::normcdf::norm_cdf,
        rates::{
            compounding::Compounding,
            interestrate::RateDefinition,
            yieldtermstructure::{
                flatforwardtermstructure::FlatForwardTermStructure,
                interestratestermstructure::InterestRatesTermStructure,
            },
        },
        time::{date::Date, enums::TimeUnit, period::Period},
        utils::errors::{QSError, Result},
        volatility::{
            interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
            volatilityindexing::{F64Key, SmileType, Strike, VolatilityType},
            volatilitysurface::VolatilitySurface,
        },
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

    /// Builds market data for caplet tests.
    ///
    /// The volatility surface is a 2x2 grid bracketing (start_date, anchor_strike)
    /// so that bilinear interpolation succeeds.
    ///
    /// Returns `(MarketData, discount_curve, vol_surface)`.
    fn setup_caplet_market_data(
        trade_date: Date,
        start_date: Date,
        end_date: Date,
        market_index: &MarketIndex,
        risk_free_rate: f64,
        flat_vol: f64,
        anchor_strike: f64,
    ) -> Result<(
        MarketData,
        FlatForwardTermStructure<Recorded>,
        Rc<RefCell<InterpolatedVolatilitySurface<Recorded>>>,
    )> {
        let discount_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(risk_free_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("discount_rate".to_string());

        let days_to_start = start_date - trade_date;
        let days_before_start = days_to_start / 2;
        let days_after_start = days_to_start + (end_date - start_date);

        let strike_lo = anchor_strike * 0.5;
        let strike_hi = anchor_strike * 1.5;

        let mut surface_points = BTreeMap::new();
        surface_points.insert(
            Period::new(
                i32::try_from(days_before_start).unwrap_or(0),
                TimeUnit::Days,
            ),
            BTreeMap::from([
                (F64Key::new(strike_lo), Recorded::from(flat_vol)),
                (F64Key::new(strike_hi), Recorded::from(flat_vol)),
            ]),
        );
        surface_points.insert(
            Period::new(i32::try_from(days_after_start).unwrap_or(0), TimeUnit::Days),
            BTreeMap::from([
                (F64Key::new(strike_lo), Recorded::from(flat_vol)),
                (F64Key::new(strike_hi), Recorded::from(flat_vol)),
            ]),
        );

        let labels = vec![
            "vol_t0_lo".to_string(),
            "vol_t0_hi".to_string(),
            "vol_t1_lo".to_string(),
            "vol_t1_hi".to_string(),
        ];

        let vol_surface = Rc::new(RefCell::new(
            InterpolatedVolatilitySurface::new(
                trade_date,
                market_index.clone(),
                surface_points,
                VolatilityType::Black,
                SmileType::Strike,
            )
            .with_labels(&labels),
        ));

        let mut constructed_elements = ConstructedElementStore::default();
        constructed_elements.discount_curves_mut().insert(
            market_index.clone(),
            DiscountCurveElement::new(
                market_index.clone(),
                Rc::new(RefCell::new(discount_curve.clone())),
            ),
        );
        constructed_elements.volatility_surfaces_mut().insert(
            market_index.clone(),
            VolatilitySurfaceElement::new(market_index.clone(), vol_surface.clone()),
        );

        let market_data = MarketData::new(HashMap::new(), constructed_elements);
        Ok((market_data, discount_curve, vol_surface))
    }

    /// Builds a one-period [`CapFloor`] strip for testing.
    fn make_single_period_cap(
        identifier: &str,
        market_index: MarketIndex,
        start_date: Date,
        end_date: Date,
        cap_floor_type: CapFloorType,
        strike: Strike,
    ) -> CapFloor {
        let caplet_type = match cap_floor_type {
            CapFloorType::Cap => CapletFloorletType::Caplet,
            CapFloorType::Floor => CapletFloorletType::Floorlet,
        };
        let caplet = CapletFloorlet::new(
            format!("{identifier}:{start_date}-{end_date}"),
            market_index.clone(),
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            caplet_type,
            strike,
        );
        CapFloor::new(
            identifier.to_string(),
            vec![caplet],
            market_index,
            Currency::USD,
            start_date,
            end_date,
            cap_floor_type,
            strike,
        )
    }

    #[test]
    fn black_caplet_price_matches_closed_form() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(6, TimeUnit::Months);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let market_index = MarketIndex::TermSOFR3m;

        let notional = 1_000_000.0;
        let strike = 0.05;
        let risk_free_rate = 0.04;
        let flat_vol = 0.20;

        let (market_data, discount_curve, vol_surface) = setup_caplet_market_data(
            trade_date,
            start_date,
            end_date,
            &market_index,
            risk_free_rate,
            flat_vol,
            strike,
        )?;

        let rate_def = RateDefinition::default();
        let cap = make_single_period_cap(
            "CAP-3M",
            market_index,
            start_date,
            end_date,
            CapFloorType::Cap,
            Strike::Absolute(strike),
        );
        let trade = CapFloorTrade::new(cap, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapPricer::new();
        let results = pricer.evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".to_string()))?;

        // Compute closed-form Black caplet price using curve.forward_rate
        let tau = rate_def.day_counter().year_fraction(trade_date, start_date);
        let alpha = rate_def.day_counter().year_fraction(start_date, end_date);
        let df_pay = discount_curve.discount_factor(end_date)?.value();
        let fwd = discount_curve
            .forward_rate(
                start_date,
                end_date,
                Compounding::Simple,
                rate_def.frequency(),
            )?
            .value();
        let vol = vol_surface
            .borrow()
            .volatility_from_date(start_date, strike)?
            .value();
        let vol_sqrt_tau = vol * tau.sqrt();
        let d1 = ((fwd / strike).ln() + 0.5 * vol * vol * tau) / vol_sqrt_tau;
        let d2 = d1 - vol_sqrt_tau;
        let closed_form = notional * alpha * df_pay * (fwd * norm_cdf(d1) - strike * norm_cdf(d2));

        println!("Pricer price: {price}");
        println!("Closed-form price: {closed_form}");
        assert!((price - closed_form).abs() < 1e-4);

        Ok(())
    }

    /// Verifies that the AD-computed sensitivities match:
    ///   - **Vega** (closed-form): `N · α · df_pay · F · φ(d1) · √τ`
    ///     (sum of all vol-pillar adjoints equals the total Black vega because the
    ///     bilinear interpolation weights sum to 1 at any interior grid point)
    ///   - **Rate sensitivity** (bump-and-reprice): finite-difference derivative
    ///     of the price with respect to the flat discount rate `r`.
    #[test]
    fn black_caplet_sensitivities_match_closed_form() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(6, TimeUnit::Months);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let market_index = MarketIndex::TermSOFR3m;

        let notional = 1.0; // unit notional for easy comparison
        let strike = 0.05;
        let risk_free_rate = 0.04;
        let flat_vol = 0.20;
        let rate_def = RateDefinition::default();

        // Price + AD sensitivities
        let (market_data, discount_curve, vol_surface) = setup_caplet_market_data(
            trade_date,
            start_date,
            end_date,
            &market_index,
            risk_free_rate,
            flat_vol,
            strike,
        )?;

        let cap = make_single_period_cap(
            "CAP-3M",
            market_index.clone(),
            start_date,
            end_date,
            CapFloorType::Cap,
            Strike::Absolute(strike),
        );
        let trade = CapFloorTrade::new(cap, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapPricer::new();
        let results =
            pricer.evaluate(&trade, &[Request::Value, Request::Sensitivities], &provider)?;

        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".to_string()))?;
        let sens = results
            .sensitivities()
            .ok_or_else(|| QSError::UnexpectedErr("Missing sensitivities".to_string()))?;
        let tau = rate_def.day_counter().year_fraction(trade_date, start_date);
        let alpha = rate_def.day_counter().year_fraction(start_date, end_date);
        let df_pay = discount_curve.discount_factor(end_date)?.value();
        let fwd = discount_curve
            .forward_rate(
                start_date,
                end_date,
                Compounding::Simple,
                rate_def.frequency(),
            )?
            .value();
        let vol = vol_surface
            .borrow()
            .volatility_from_date(start_date, strike)?
            .value();
        let vol_sqrt_tau = vol * tau.sqrt();
        let d1 = ((fwd / strike).ln() + 0.5 * vol * vol * tau) / vol_sqrt_tau;

        // φ(d1) = standard-normal PDF
        let phi_d1 = (-0.5 * d1 * d1).exp() / (2.0 * std::f64::consts::PI).sqrt();
        let closed_form_vega = notional * alpha * df_pay * fwd * phi_d1 * tau.sqrt();

        // AD vega = sum over all vol-pillar adjoints
        // (bilinear weights sum to 1, so the aggregated derivative equals total vega)
        let ad_vega_total: f64 = ["vol_t0_lo", "vol_t0_hi", "vol_t1_lo", "vol_t1_hi"]
            .iter()
            .filter_map(|&k| {
                sens.instrument_keys()
                    .iter()
                    .zip(sens.exposure().iter().copied())
                    .find(|(key, _)| key.as_str() == k)
                    .map(|(_, v)| v)
            })
            .sum();

        println!("Closed-form vega: {closed_form_vega:.8}");
        println!("AD vega (sum):    {ad_vega_total:.8}");
        assert!(
            (ad_vega_total - closed_form_vega).abs() < 1e-8,
            "vega mismatch: ad={ad_vega_total}, cf={closed_form_vega}"
        );

        // ── Bump-and-reprice rate sensitivity ─────────────────────────────────
        let bump = 1e-5_f64;

        let (md_up, _, _) = setup_caplet_market_data(
            trade_date,
            start_date,
            end_date,
            &market_index,
            risk_free_rate + bump,
            flat_vol,
            strike,
        )?;
        let (md_dn, _, _) = setup_caplet_market_data(
            trade_date,
            start_date,
            end_date,
            &market_index,
            risk_free_rate - bump,
            flat_vol,
            strike,
        )?;

        let price_up = pricer
            .evaluate(
                &trade,
                &[Request::Value],
                &SimpleMarketDataProvider {
                    evaluation_date: trade_date,
                    market_data: md_up,
                },
            )?
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price_up".to_string()))?;

        let price_dn = pricer
            .evaluate(
                &trade,
                &[Request::Value],
                &SimpleMarketDataProvider {
                    evaluation_date: trade_date,
                    market_data: md_dn,
                },
            )?
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price_dn".to_string()))?;

        let fd_rate_sens = (price_up - price_dn) / (2.0 * bump);

        let ad_rate_sens = sens
            .instrument_keys()
            .iter()
            .zip(sens.exposure().iter().copied())
            .find(|(k, _)| k.as_str() == "discount_rate")
            .map(|(_, v)| v)
            .ok_or_else(|| {
                QSError::NotFoundErr("discount_rate sensitivity not found".to_string())
            })?;

        println!("FD rate sensitivity: {fd_rate_sens:.8}");
        println!("AD rate sensitivity: {ad_rate_sens:.8}");
        assert!(
            (ad_rate_sens - fd_rate_sens).abs() < 1e-5,
            "rate sensitivity mismatch: ad={ad_rate_sens}, fd={fd_rate_sens}"
        );

        // Sanity: price is positive and sensitivities were found
        assert!(price > 0.0);

        Ok(())
    }

    #[test]
    fn black_caplet_sensitivities_are_non_empty() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(6, TimeUnit::Months);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let market_index = MarketIndex::TermSOFR3m;

        let notional = 1_000_000.0;
        let strike = 0.05;

        let (market_data, _discount_curve, _vol_surface) = setup_caplet_market_data(
            trade_date,
            start_date,
            end_date,
            &market_index,
            0.04,
            0.20,
            strike,
        )?;

        let cap = make_single_period_cap(
            "CAP-3M",
            market_index,
            start_date,
            end_date,
            CapFloorType::Cap,
            Strike::Absolute(strike),
        );
        let trade = CapFloorTrade::new(cap, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapPricer::new();
        let results =
            pricer.evaluate(&trade, &[Request::Value, Request::Sensitivities], &provider)?;

        assert!(results.price().is_some());
        let sens = results
            .sensitivities()
            .ok_or_else(|| QSError::UnexpectedErr("Missing sensitivities".to_string()))?;
        assert_eq!(sens.instrument_keys().len(), sens.exposure().len());

        Ok(())
    }

    #[test]
    fn black_floorlet_price_positive() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(6, TimeUnit::Months);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let market_index = MarketIndex::TermSOFR3m;

        let notional = 1_000_000.0;
        // Strike above fwd so floor has intrinsic value
        let strike = 0.08;

        let (market_data, _discount_curve, _vol_surface) = setup_caplet_market_data(
            trade_date,
            start_date,
            end_date,
            &market_index,
            0.04,
            0.20,
            strike,
        )?;

        let cap = make_single_period_cap(
            "FLOOR-3M",
            market_index,
            start_date,
            end_date,
            CapFloorType::Floor,
            Strike::Absolute(strike),
        );
        let trade = CapFloorTrade::new(cap, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapPricer::new();
        let results = pricer.evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".to_string()))?;

        println!("Floorlet price: {price}");
        assert!(price > 0.0);

        Ok(())
    }

    #[test]
    fn black_caplet_atm_strike_prices_positive() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(6, TimeUnit::Months);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let market_index = MarketIndex::TermSOFR3m;

        let notional = 1_000_000.0;
        let anchor_strike = 0.04; // approximately the forward rate at 4% flat
        let risk_free_rate = 0.04;

        let (market_data, _discount_curve, _vol_surface) = setup_caplet_market_data(
            trade_date,
            start_date,
            end_date,
            &market_index,
            risk_free_rate,
            0.20,
            anchor_strike,
        )?;

        let cap = make_single_period_cap(
            "CAP-3M-ATM",
            market_index,
            start_date,
            end_date,
            CapFloorType::Cap,
            Strike::Atm,
        );
        let trade = CapFloorTrade::new(cap, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapPricer::new();
        let results = pricer.evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".to_string()))?;

        println!("ATM caplet price: {price}");
        assert!(price > 0.0);

        Ok(())
    }

    #[test]
    fn black_caplet_relative_strike_prices_positive() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(6, TimeUnit::Months);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let market_index = MarketIndex::TermSOFR3m;

        let notional = 1_000_000.0;
        // Spread over forward: effective strike = F + 0.01
        // Forward is ~0.04, so effective strike ~0.05 which is in our grid
        let spread = 0.01_f64;
        let anchor_strike = 0.05; // centre the vol grid around the expected effective strike

        let (market_data, _discount_curve, _vol_surface) = setup_caplet_market_data(
            trade_date,
            start_date,
            end_date,
            &market_index,
            0.04,
            0.20,
            anchor_strike,
        )?;

        let cap = make_single_period_cap(
            "CAP-3M-REL",
            market_index,
            start_date,
            end_date,
            CapFloorType::Cap,
            Strike::Relative(spread),
        );
        let trade = CapFloorTrade::new(cap, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapPricer::new();
        let results = pricer.evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".to_string()))?;

        println!("Relative-strike caplet price: {price}");
        assert!(price > 0.0);

        Ok(())
    }
}
