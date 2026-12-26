use super::optionlet::{Model, OptionletInputs, OptionletMarket, Position};
use crate::{
    ad::Recorded,
    core::{
        collateral::DiscountPolicy,
        evaluationresults::EvaluationResults,
        marketdatahandling::marketdata::{MarketDataProvider, MarketDataRequest},
        pricer::Pricer,
        pricerstate::PricerState,
        request::Request,
    },
    instruments::rates::capletfloorlet::{CapletFloorletTrade, CapletFloorletType},
    models::utils::{black_call_ad, black_put_ad},
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::VolatilityType,
};

/// Prices a caplet or floorlet using the Black (log-normal) model.
///
/// The market index sets projection conventions and the option clock.
/// An explicit coupon day count overrides the payment accrual only.
/// Rates and strikes are decimals. The surface must supply Black volatility.
///
/// Option time runs from the evaluation date to fixing. Historical observations
/// determine fixed-but-unpaid payoffs; payments before evaluation are settled.
///
/// The effective strike is resolved from the instrument's `Strike` before
/// querying the volatility surface.
/// This pricer interprets `Strike::Relative(p)` multiplicatively as
/// `K = F * (1+p)`, unlike `Strike::resolve`'s additive convention.
/// Use `Strike::Absolute` when the contract specifies a strike rate directly.
///
/// When a [`DiscountPolicy`] is set, the pricer uses the CSA discount curve
/// for payment discounting instead of the instrument's `market_index` curve.
///
/// ## Example
/// ```rust
/// use quantsupport::prelude::*;
///
/// let pricer = ClosedFormBlackCapletPricer::new();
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
/// // Each caplet in the strip is priced individually:
/// //   let caplet_trade = CapletFloorletTrade::new(caplet, eval_date, notional);
/// //   let results = pricer.evaluate(&caplet_trade, &[Request::Value], &ctx);
/// ```
///
/// Supply a positive notional. The pricer applies the trade side once to
/// both price and risk. Remove any external sign adjustment.
pub struct ClosedFormBlackCapletPricer {
    discount_policy: Option<Box<dyn DiscountPolicy>>,
}

impl ClosedFormBlackCapletPricer {
    /// Creates a new [`ClosedFormBlackCapletPricer`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            discount_policy: None,
        }
    }
}

impl Default for ClosedFormBlackCapletPricer {
    fn default() -> Self {
        Self::new()
    }
}

pub(super) fn black_value(
    inputs: &OptionletInputs<'_>,
    market: &OptionletMarket,
) -> Result<Recorded> {
    let fixing_date = inputs.coupon.fixing_date();
    let time_to_fixing = inputs
        .index_day_counter
        .year_fraction(market.today, fixing_date);
    if time_to_fixing <= 0.0 {
        return inputs.intrinsic_value(market);
    }
    let surface = market
        .get_volatility_surface_element(&market.projection_index)?
        .surface();
    if surface.volatility_type() != VolatilityType::Black {
        return Err(QSError::InvalidValueErr(format!(
            "Black rate options require lognormal volatility for {}",
            market.projection_index
        )));
    }
    let volatility = surface.volatility_from_date(fixing_date, inputs.strike)?;
    if volatility.value().abs() < f64::EPSILON {
        return inputs.intrinsic_value(market);
    }
    let payoff = match inputs.coupon.payoff_type() {
        CapletFloorletType::Caplet => {
            black_call_ad(inputs.rate, inputs.strike, volatility, time_to_fixing)?
        }
        CapletFloorletType::Floorlet => {
            black_put_ad(inputs.rate, inputs.strike, volatility, time_to_fixing)?
        }
    };
    Ok(market.payment_discount(inputs.coupon)? * payoff * inputs.accrual)
}

impl Pricer for ClosedFormBlackCapletPricer {
    type Item = CapletFloorletTrade;
    type Policy = dyn DiscountPolicy;

    fn evaluate(
        &self,
        trade: &CapletFloorletTrade,
        requests: &[Request],
        ctx: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        Position::from(trade).evaluate(Model::Black, self.discount_policy(), requests, ctx)
    }

    fn market_data_request(&self, trade: &CapletFloorletTrade) -> Option<MarketDataRequest> {
        Some(Position::from(trade).market_data_request(Model::Black, self.discount_policy()))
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
        instruments::rates::capletfloorlet::{
            CapletFloorlet, CapletFloorletTrade, CapletFloorletType,
        },
        math::probability::normcdf::norm_cdf,
        pricers::rates::closedformblackcapletpricer::ClosedFormBlackCapletPricer,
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

    use crate::{
        core::evaluationresults::EvaluationResults,
        instruments::rates::capfloor::{CapFloor, CapFloorTrade, CapFloorType},
        pricers::rates::{
            closedformblackcappricer::ClosedFormBlackCapPricer,
            closedformhullwhitecapletpricer::ClosedFormHullWhiteCapletPricer,
            closedformhullwhitecappricer::ClosedFormHullWhiteCapPricer,
        },
    };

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
        let caplet = CapletFloorlet::new(
            "SOFR3M_CAPLET".to_string(),
            market_index,
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            CapletFloorletType::Caplet,
            Strike::Absolute(strike),
        );
        let trade =
            CapletFloorletTrade::new(caplet.clone(), trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapletPricer::new();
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

    #[test]
    fn caplet_accrual_override_scales_price_without_changing_forward_or_volatility_time(
    ) -> Result<()> {
        use crate::time::daycounter::DayCounter;
        let reference = Date::new(2026, 10, 2);
        let start = reference + Period::new(6, TimeUnit::Months);
        let end = start + Period::new(3, TimeUnit::Months);
        let index = MarketIndex::TermSOFR3m;
        let (market_data, _, _) =
            setup_caplet_market_data(reference, start, end, &index, 0.04, 0.2, 0.05)?;
        let provider = SimpleMarketDataProvider {
            evaluation_date: reference,
            market_data,
        };
        let caplet = CapletFloorlet::new(
            "CAPLET-DC".into(),
            index,
            Currency::USD,
            start,
            start,
            end,
            end,
            CapletFloorletType::Caplet,
            Strike::Absolute(0.05),
        );
        let mut prices = Vec::new();
        for instrument in [
            caplet.clone(),
            caplet.with_day_counter(DayCounter::Actual365),
        ] {
            let trade =
                CapletFloorletTrade::new(instrument, reference, 1_000_000.0, Side::LongReceive);
            let result = ClosedFormBlackCapletPricer::new().evaluate(
                &trade,
                &[Request::Value],
                &provider,
            )?;
            prices.push(result.price().unwrap());
        }
        assert!(prices[0] > 0.0);
        assert!((prices[1] / prices[0] - 360.0 / 365.0).abs() < 1e-12);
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

        let caplet = CapletFloorlet::new(
            "SOFR3M_CAPLET".to_string(),
            market_index.clone(),
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            CapletFloorletType::Caplet,
            Strike::Absolute(strike),
        );
        let trade =
            CapletFloorletTrade::new(caplet.clone(), trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapletPricer::new();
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

        let caplet = CapletFloorlet::new(
            "SOFR3M_CAPLET".to_string(),
            market_index,
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            CapletFloorletType::Caplet,
            Strike::Absolute(strike),
        );
        let trade = CapletFloorletTrade::new(caplet, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapletPricer::new();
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

        let caplet = CapletFloorlet::new(
            "SOFR3M_FLOORLET".to_string(),
            market_index,
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            CapletFloorletType::Floorlet,
            Strike::Absolute(strike),
        );
        let trade = CapletFloorletTrade::new(caplet, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapletPricer::new();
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

        let caplet = CapletFloorlet::new(
            "SOFR3M_CAPLET_ATM".to_string(),
            market_index,
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            CapletFloorletType::Caplet,
            Strike::Atm,
        );
        let trade = CapletFloorletTrade::new(caplet, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapletPricer::new();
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

        let caplet = CapletFloorlet::new(
            "SOFR3M_CAPLET_REL".to_string(),
            market_index,
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            CapletFloorletType::Caplet,
            Strike::Relative(spread),
        );
        let trade = CapletFloorletTrade::new(caplet, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormBlackCapletPricer::new();
        let results = pricer.evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".to_string()))?;

        println!("Relative-strike caplet price: {price}");
        assert!(price > 0.0);

        Ok(())
    }

    // -----------------------------------------------------------------------
    // Stress tests
    // -----------------------------------------------------------------------

    /// Prices a test caplet or floorlet for the supplied market and strike.
    fn price_capletfloorlet(
        kind: CapletFloorletType,
        strike: f64,
        flat_vol: f64,
        anchor_strike: f64,
    ) -> Result<f64> {
        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(6, TimeUnit::Months);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let market_index = MarketIndex::TermSOFR3m;
        let notional = 1_000_000.0;

        let (market_data, _curve, _surface) = setup_caplet_market_data(
            trade_date,
            start_date,
            end_date,
            &market_index,
            0.04,
            flat_vol,
            anchor_strike,
        )?;
        let instrument = CapletFloorlet::new(
            "STRESS".to_string(),
            market_index,
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            kind,
            Strike::Absolute(strike),
        );
        let trade = CapletFloorletTrade::new(instrument, trade_date, notional, Side::LongReceive);
        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };
        ClosedFormBlackCapletPricer::new()
            .evaluate(&trade, &[Request::Value], &provider)?
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".to_string()))
    }

    /// Caplet - Floorlet must equal the discounted FRA value
    /// `N * alpha * df_pay * (F - K)` for every strike and vol.
    #[test]
    fn caplet_floorlet_parity_matches_fra_value() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(6, TimeUnit::Months);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let notional = 1_000_000.0;
        let rate_def = RateDefinition::default();

        let discount_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(0.04),
            RateDefinition::default(),
        );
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

        for strike in [0.02, 0.04, 0.07] {
            for vol in [0.05, 0.20, 0.80] {
                let caplet = price_capletfloorlet(CapletFloorletType::Caplet, strike, vol, strike)?;
                let floorlet =
                    price_capletfloorlet(CapletFloorletType::Floorlet, strike, vol, strike)?;
                let fra = notional * alpha * df_pay * (fwd - strike);
                assert!(
                    (caplet - floorlet - fra).abs() < 1e-6,
                    "parity violated at K={strike}, vol={vol}: C={caplet}, F={floorlet}, FRA={fra}"
                );
            }
        }
        Ok(())
    }

    /// Low vol drives an ITM caplet to its intrinsic (discounted FRA) value
    /// and an OTM caplet to zero; extreme vol keeps the price below the
    /// no-arbitrage cap `N * alpha * df_pay * F`.
    #[test]
    fn caplet_boundary_conditions_at_extreme_vols() -> Result<()> {
        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(6, TimeUnit::Months);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let notional = 1_000_000.0;
        let rate_def = RateDefinition::default();

        let discount_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(0.04),
            RateDefinition::default(),
        );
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

        // ITM caplet at tiny vol converges to intrinsic.
        let itm_strike = 0.02;
        let itm = price_capletfloorlet(CapletFloorletType::Caplet, itm_strike, 1e-6, itm_strike)?;
        let intrinsic = notional * alpha * df_pay * (fwd - itm_strike);
        assert!(
            (itm - intrinsic).abs() / intrinsic < 1e-8,
            "low-vol ITM caplet {itm} should equal intrinsic {intrinsic}"
        );

        // OTM caplet at tiny vol is worthless.
        let otm = price_capletfloorlet(CapletFloorletType::Caplet, 0.08, 1e-6, 0.08)?;
        assert!(otm.abs() < 1e-8, "low-vol OTM caplet {otm} should be zero");

        // Extreme vol: price approaches (but never exceeds) the forward leg value.
        let cap_bound = notional * alpha * df_pay * fwd;
        let extreme = price_capletfloorlet(CapletFloorletType::Caplet, 0.04, 5.0, 0.04)?;
        assert!(extreme > 0.9 * cap_bound && extreme <= cap_bound + 1e-6);

        // Monotone in vol.
        let mut prev = 0.0;
        for vol in [0.05, 0.1, 0.2, 0.4, 0.8] {
            let price = price_capletfloorlet(CapletFloorletType::Caplet, 0.04, vol, 0.04)?;
            assert!(price > prev, "caplet price must increase in vol");
            prev = price;
        }
        Ok(())
    }

    fn optionlet_provider() -> Result<SimpleMarketDataProvider> {
        use crate::quotes::fxstore::{FxRateRecord, FxStore};
        let today = Date::new(2025, 1, 2);
        let start = Date::new(2025, 7, 2);
        let end = Date::new(2025, 10, 2);
        let (data, _, _) =
            setup_caplet_market_data(today, start, end, &MarketIndex::TermSOFR3m, 0.04, 0.2, 0.04)?;
        let fx = FxStore::from_records([FxRateRecord::new(Currency::USD, Currency::EUR, 0.9)]);
        Ok(SimpleMarketDataProvider {
            evaluation_date: today,
            market_data: data.with_base_currency(Currency::EUR).with_fx_store(fx),
        })
    }

    fn optionlet(kind: CapletFloorletType, fixing: Date) -> CapletFloorlet {
        CapletFloorlet::new(
            "TEST".into(),
            MarketIndex::TermSOFR3m,
            Currency::USD,
            fixing,
            Date::new(2025, 7, 2),
            Date::new(2025, 10, 2),
            Date::new(2025, 10, 2),
            kind,
            Strike::Absolute(0.04),
        )
    }

    fn assert_scale(reference: &EvaluationResults, result: &EvaluationResults, scale: f64) {
        let expected = reference.price().unwrap() * scale;
        assert!(expected.abs() > 0.0);
        assert!((result.price().unwrap() - expected).abs() < 1e-8);
        let risk = result.sensitivities().unwrap();
        let base_risk = reference.sensitivities().unwrap();
        assert_eq!(base_risk.instrument_keys(), risk.instrument_keys());
        assert!(risk
            .instrument_keys()
            .iter()
            .any(|label| label == "USD/EUR"));
        assert!(risk.exposure().iter().any(|value| value.abs() > 0.0));
        for (original, actual) in base_risk.exposure().iter().zip(risk.exposure()) {
            assert!((original * scale - actual).abs() < 1e-7);
        }
    }

    fn check_optionlet_sign_and_requests(
        single: &impl Pricer<Item = CapletFloorletTrade>,
        strip: &impl Pricer<Item = CapFloorTrade>,
        provider: &SimpleMarketDataProvider,
    ) -> Result<()> {
        let today = provider.evaluation_date();
        let requests = [Request::Value, Request::Sensitivities];
        let repeated = [
            Request::Sensitivities,
            Request::Value,
            Request::Sensitivities,
        ];
        for (kind, strip_kind) in [
            (CapletFloorletType::Caplet, CapFloorType::Cap),
            (CapletFloorletType::Floorlet, CapFloorType::Floor),
        ] {
            let coupon = optionlet(kind, Date::new(2025, 7, 2));
            let trade = |side| CapletFloorletTrade::new(coupon.clone(), today, 1_000_000.0, side);
            let long = single.evaluate(&trade(Side::LongReceive), &requests, provider)?;
            let short = single.evaluate(&trade(Side::PayShort), &repeated, provider)?;
            assert_scale(&long, &short, -1.0);

            let instrument = CapFloor::new(
                "DOUBLE".into(),
                vec![coupon.clone(), coupon.clone()],
                coupon.market_index(),
                Currency::USD,
                coupon.start_accrual_date(),
                coupon.end_accrual_date(),
                strip_kind,
                coupon.strike(),
            );
            let position = |side| CapFloorTrade::new(instrument.clone(), today, 1_000_000.0, side);
            let long_strip = strip.evaluate(&position(Side::LongReceive), &requests, provider)?;
            let short_strip = strip.evaluate(&position(Side::PayShort), &repeated, provider)?;
            assert_scale(&long, &long_strip, 2.0);
            assert_scale(&long, &short_strip, -2.0);

            let override_trade = CapletFloorletTrade::new(
                coupon.with_day_counter(crate::time::daycounter::DayCounter::Actual365),
                today,
                1_000_000.0,
                Side::LongReceive,
            );
            assert_scale(
                &long,
                &single.evaluate(&override_trade, &requests, provider)?,
                360.0 / 365.0,
            );
        }
        Ok(())
    }

    #[test]
    fn both_engines_sign_price_and_each_risk_once_in_reporting_currency() -> Result<()> {
        let provider = optionlet_provider()?;
        check_optionlet_sign_and_requests(
            &ClosedFormBlackCapletPricer::new(),
            &ClosedFormBlackCapPricer::new(),
            &provider,
        )?;
        check_optionlet_sign_and_requests(
            &ClosedFormHullWhiteCapletPricer::new(0.05, 0.01),
            &ClosedFormHullWhiteCapPricer::new(0.05, 0.01),
            &provider,
        )
    }

    fn check_fixings(pricer: &impl Pricer<Item = CapletFloorletTrade>) -> Result<()> {
        let mut provider = optionlet_provider()?;
        let today = provider.evaluation_date();
        let past = Date::new(2024, 12, 31);
        let trade = |fixing, side| {
            CapletFloorletTrade::new(
                optionlet(CapletFloorletType::Caplet, fixing),
                today,
                1_000_000.0,
                side,
            )
        };
        let requests = [Request::Value, Request::Sensitivities];
        let long = trade(past, Side::LongReceive);
        assert!(pricer.evaluate(&long, &requests, &provider).is_err());
        let today_trade = trade(today, Side::LongReceive);
        assert!(pricer
            .evaluate(&today_trade, &requests, &provider)?
            .price()
            .unwrap()
            .is_finite());
        let data = &provider.market_data;
        provider.market_data = MarketData::new(
            HashMap::from([(MarketIndex::TermSOFR3m, BTreeMap::from([(past, 0.06)]))]),
            data.constructed_elements().clone(),
        )
        .with_base_currency(Currency::EUR)
        .with_fx_store(data.fx_store().unwrap().clone());
        let fixed = pricer.evaluate(&long, &requests, &provider)?;
        let short = pricer.evaluate(&trade(past, Side::PayShort), &requests, &provider)?;
        assert_scale(&fixed, &short, -1.0);
        provider.evaluation_date = Date::new(2025, 10, 3);
        let settled = pricer.evaluate(&long, &requests, &provider)?;
        assert_eq!(settled.price(), Some(0.0));
        assert!(settled.sensitivities().unwrap().exposure().is_empty());
        Ok(())
    }

    #[test]
    fn fixing_and_payment_boundaries_are_shared_across_models() -> Result<()> {
        check_fixings(&ClosedFormBlackCapletPricer::new())?;
        check_fixings(&ClosedFormHullWhiteCapletPricer::new(0.05, 0.01))
    }

    #[test]
    fn invalid_model_inputs_are_rejected_and_zero_volatility_is_finite() -> Result<()> {
        let mut provider = optionlet_provider()?;
        let coupon = optionlet(CapletFloorletType::Caplet, Date::new(2025, 7, 2));
        let trade = CapletFloorletTrade::new(
            coupon,
            provider.evaluation_date(),
            1_000_000.0,
            Side::LongReceive,
        );
        let requests = [Request::Value, Request::Sensitivities];
        for (alpha, sigma) in [
            (0.0, 0.01),
            (0.05, -0.01),
            (f64::NAN, 0.01),
            (0.05, f64::INFINITY),
        ] {
            let engine = ClosedFormHullWhiteCapletPricer::new(alpha, sigma);
            assert!(matches!(
                engine.evaluate(&trade, &requests, &provider),
                Err(QSError::InvalidValueErr(_))
            ));
        }
        for (alpha, sigma) in [(0.05, 0.0), (1e-16, 0.01)] {
            let engine = ClosedFormHullWhiteCapletPricer::new(alpha, sigma);
            let result = engine.evaluate(&trade, &requests, &provider)?;
            assert!(result.price().unwrap().is_finite());
            assert!(result
                .sensitivities()
                .unwrap()
                .exposure()
                .iter()
                .all(|value| value.is_finite()));
        }
        let index = MarketIndex::TermSOFR3m;
        let normal = InterpolatedVolatilitySurface::new(
            provider.evaluation_date(),
            index.clone(),
            BTreeMap::new(),
            VolatilityType::Normal,
            SmileType::Strike,
        );
        provider
            .market_data
            .constructed_elements_mut()
            .volatility_surfaces_mut()
            .insert(
                index.clone(),
                VolatilitySurfaceElement::new(index, Rc::new(RefCell::new(normal))),
            );
        let black = ClosedFormBlackCapletPricer::new();
        assert!(matches!(black.evaluate(&trade, &requests, &provider),
            Err(QSError::InvalidValueErr(message)) if message.contains("lognormal")));
        Ok(())
    }

    #[test]
    fn held_curve_read_returns_an_error_and_allows_retry() -> Result<()> {
        let provider = optionlet_provider()?;
        let coupon = optionlet(CapletFloorletType::Caplet, Date::new(2025, 7, 2));
        let index = coupon.market_index();
        let curve = provider
            .market_data
            .constructed_elements()
            .discount_curves()[&index]
            .curve();
        assert_eq!(curve.reference_date(), provider.evaluation_date());
        let trade = CapletFloorletTrade::new(
            coupon,
            provider.evaluation_date(),
            1_000_000.0,
            Side::LongReceive,
        );
        let pricer = ClosedFormHullWhiteCapletPricer::new(0.05, 0.01);
        let failure = pricer.evaluate(&trade, &[Request::Value], &provider);
        assert!(
            matches!(failure, Err(QSError::EvaluationErr(message)) if message.contains(&index.to_string()) && message.contains("borrowed"))
        );
        drop(curve);
        let value =
            pricer.evaluate(&trade, &[Request::Value, Request::Sensitivities], &provider)?;
        assert!(value.price().unwrap() > 0.0);
        assert!(value.sensitivities().is_some());
        Ok(())
    }
}
