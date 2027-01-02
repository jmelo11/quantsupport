use crate::{
    ad::recorded::Recorded,
    core::{
        collateral::DiscountPolicy,
        evaluation::evaluationresults::EvaluationResults,
        marketdatahandling::marketdata::{MarketDataProvider, MarketDataRequest},
        pricer::Pricer,
        pricerstate::PricerState,
        request::Request,
    },
    instruments::rates::capletfloorlet::{CapletFloorletTrade, CapletFloorletType},
    models::utils::{black_call_ad, black_put_ad},
    pricers::rates::optionlet::{Model, OptionletInputs, OptionletMarket, Position},
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::VolatilityType,
};

/// Prices a caplet or floorlet using the Black (log-normal) model.
///
/// Black expiry is the fixing date. The index day-count convention measures
/// the year fraction from valuation to fixing. The coupon day-count convention
/// measures the accrual fraction between the contractual start and end dates.
/// It defaults to the index convention and affects only the payoff amount.
/// Rates, strikes and annualized lognormal volatilities are decimals.
/// For a future fixing, unshifted Black requires nonnegative forwards and
/// strikes. At either zero boundary the payoff equals discounted intrinsic value.
///
/// For a past fixing, the pricer uses the observed rate when historical
/// fixings are enabled. On the fixing date it uses the projected rate.
/// In both cases it discounts the intrinsic payoff to the valuation date.
/// Payments before valuation have zero value. A [`DiscountPolicy`] can select
/// a separate curve for discounting the payment.
///
/// A relative strike of `0.01` means 101% of the projected rate. The pricer
/// resolves this strike before querying the surface and keeps it fixed when
/// calculating risk. Use a positive notional in the trade currency. The trade
/// side determines the sign of both value and sensitivities.
///
/// ## Example
///
/// This USD caplet pays on three-month Term SOFR above 4%. Pricing requires
/// a projection curve and a Black volatility surface for the index.
///
/// ```
/// use quantsupport::prelude::*;
///
/// let start = Date::new(2025, 7, 2);
/// let end = Date::new(2025, 10, 2);
/// let caplet = CapletFloorlet::new(
///     "USD-3M".into(), MarketIndex::TermSOFR3m, Currency::USD,
///     start, start, end, end, CapletFloorletType::Caplet, Strike::Absolute(0.04),
/// );
/// let trade = CapletFloorletTrade::new(
///     caplet, Date::new(2025, 1, 2), 1_000_000.0, Side::LongReceive,
/// );
/// let request = ClosedFormBlackCapletPricer::new().market_data_request(&trade).unwrap();
/// assert_eq!(request.constructed_elements_request().unwrap().len(), 2);
/// ```
#[derive(Default)]
pub struct ClosedFormBlackCapletPricer {
    discount_policy: Option<Box<dyn DiscountPolicy>>,
}

impl ClosedFormBlackCapletPricer {
    /// Creates a new [`ClosedFormBlackCapletPricer`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            discount_policy: None,
        }
    }
}

impl OptionletInputs<'_> {
    /// Returns the discounted Black payoff per unit of notional.
    pub fn black_value(&self, market: &OptionletMarket) -> Result<Recorded> {
        let coupon = self.coupon();
        let rate = self.rate();
        let strike = self.strike();
        let fixing_date = coupon.fixing_date();
        let time_to_fixing = self
            .index_day_counter()
            .year_fraction(market.today(), fixing_date);
        if time_to_fixing <= 0.0 {
            return self.intrinsic_value(market);
        }
        if !rate.value().is_finite() || rate.value() < 0.0 || !strike.is_finite() || strike < 0.0 {
            return Err(QSError::InvalidValueErr(
                "Unshifted Black requires a finite nonnegative forward and strike".into(),
            ));
        }
        let surface = market
            .get_volatility_surface_element(market.projection_index())?
            .surface();
        if surface.volatility_type() != VolatilityType::Black {
            return Err(QSError::InvalidValueErr(format!(
                "Black rate options require lognormal volatility for {}",
                market.projection_index()
            )));
        }
        if rate.value() == 0.0 || strike == 0.0 {
            return self.intrinsic_value(market);
        }
        let volatility = surface.volatility_from_date(fixing_date, strike)?;
        if !volatility.value().is_finite() || volatility.value() < 0.0 {
            return Err(QSError::InvalidValueErr(
                "Black volatility must be finite and nonnegative".into(),
            ));
        }
        if volatility.value().abs() < f64::EPSILON {
            return self.intrinsic_value(market);
        }
        let payoff = match coupon.payoff_type() {
            CapletFloorletType::Caplet => black_call_ad(rate, strike, volatility, time_to_fixing)?,
            CapletFloorletType::Floorlet => black_put_ad(rate, strike, volatility, time_to_fixing)?,
        };
        Ok(
            market.discount_payment(coupon.payment_date(), payoff)?
                * self.coupon_accrual_fraction(),
        )
    }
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
    use super::ClosedFormBlackCapletPricer;
    use crate::{
        core::{
            pricer::Pricer,
            request::Request,
            trade::{Side, Trade},
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::rates::capletfloorlet::{
            CapletFloorlet, CapletFloorletTrade, CapletFloorletType,
        },
        pricers::rates::optionlet::test_support::{
            black_market, black_price_and_vega, check_curve_risk, discount, flat_market, forward,
            parallel_vega, quarterly_coupon, today, BLACK_VOL, NOTIONAL_USD, SIMPLE_RATE,
        },
        time::{date::Date, daycounter::DayCounter},
        utils::errors::{QSError, Result},
        volatility::volatilityindexing::Strike,
    };

    fn trade(kind: CapletFloorletType, strike: Strike) -> CapletFloorletTrade {
        let coupon = quarterly_coupon(Date::new(2025, 7, 2), kind, strike);
        CapletFloorletTrade::new(coupon, today(), NOTIONAL_USD, Side::LongReceive)
    }

    fn price(trade: &CapletFloorletTrade, volatility: f64) -> Result<f64> {
        let market = black_market(SIMPLE_RATE, volatility);
        ClosedFormBlackCapletPricer::new()
            .evaluate(trade, &[Request::Value], &market)?
            .price()
            .ok_or_else(|| QSError::ValueNotSetErr("caplet price".into()))
    }

    #[test]
    fn unshifted_black_handles_zero_and_rejects_negative_forwards_and_strikes() -> crate::TestResult
    {
        let engine = ClosedFormBlackCapletPricer::new();
        let requests = [Request::Value, Request::Sensitivities];
        for kind in [CapletFloorletType::Caplet, CapletFloorletType::Floorlet] {
            for (rate, strike) in [(-0.01, 0.04), (0.04, -0.01)] {
                let option = trade(kind, Strike::Absolute(strike));
                let market = black_market(rate, BLACK_VOL);
                assert!(matches!(
                    engine.evaluate(&option, &requests, &market),
                    Err(QSError::InvalidValueErr(_))
                ));
            }
            let option = trade(kind, Strike::Absolute(0.04));
            let result = engine.evaluate(&option, &requests, &black_market(0.0, BLACK_VOL))?;
            let expected = match kind {
                CapletFloorletType::Caplet => 0.0,
                CapletFloorletType::Floorlet => NOTIONAL_USD * 0.04 * 92.0 / 360.0,
            };
            assert!((result.price().ok_or("missing price")? - expected).abs() < 1e-8);
            assert!(result
                .sensitivities()
                .ok_or("missing sensitivities")?
                .exposure()
                .iter()
                .all(|risk| risk.is_finite()));
        }
        Ok(())
    }

    #[test]
    fn black_caplet_price_matches_closed_form() -> Result<()> {
        let caplet = trade(CapletFloorletType::Caplet, Strike::Absolute(0.05));
        let (expected, _) = black_price_and_vega(caplet.instrument(), 0.05);
        assert!((price(&caplet, BLACK_VOL)? - expected).abs() < 1e-4);
        Ok(())
    }

    #[test]
    fn black_floorlet_matches_discounted_put() -> Result<()> {
        let floorlet = trade(CapletFloorletType::Floorlet, Strike::Absolute(0.08));
        let (expected, _) = black_price_and_vega(floorlet.instrument(), 0.08);
        assert!((price(&floorlet, BLACK_VOL)? - expected).abs() < 1e-4);
        Ok(())
    }

    #[test]
    fn atm_and_relative_strikes_are_proportional_to_the_forward() -> Result<()> {
        for (strike, multiple) in [(Strike::ATM, 1.0), (Strike::Relative(0.01), 1.01)] {
            let caplet = trade(CapletFloorletType::Caplet, strike);
            let coupon = caplet.instrument();
            let (expected, _) = black_price_and_vega(coupon, multiple * forward(coupon));
            assert!(
                (price(&caplet, BLACK_VOL)? - expected).abs() < 1e-4,
                "{strike:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn term_sofr_uses_act_360_even_when_the_curve_uses_act_365_fixed() -> crate::TestResult {
        // Both curves imply 1% growth from 2 January to 2 April (90 days).
        // The Term SOFR fixing is projected today at 1% / (90/360) = 4%.
        let strike = 0.03;
        let coupon = quarterly_coupon(
            today(),
            CapletFloorletType::Caplet,
            Strike::Absolute(strike),
        );
        let trade = CapletFloorletTrade::new(coupon, today(), NOTIONAL_USD, Side::LongReceive);
        let expected = NOTIONAL_USD * (90.0 / 360.0) * (0.04 - strike) / 1.01;

        for (curve_day_counter, curve_rate) in [
            (DayCounter::Actual360, 0.04),
            (DayCounter::Actual365, 0.04 * 365.0 / 360.0),
        ] {
            let market = flat_market(curve_rate, curve_day_counter);
            let result =
                ClosedFormBlackCapletPricer::new().evaluate(&trade, &[Request::Value], &market)?;
            let price = result.price().ok_or("discounted caplet payoff")?;
            assert!(
                (price - expected).abs() < 1e-8,
                "{curve_day_counter:?} curve gave {price}, expected {expected}"
            );
        }
        Ok(())
    }

    #[test]
    fn coupon_day_count_changes_only_accrual_with_an_earlier_fixing() -> Result<()> {
        let start = Date::new(2025, 7, 2);
        let end = Date::new(2025, 10, 2);
        let caplet = CapletFloorlet::new(
            "EARLY-FIXING".into(),
            MarketIndex::TermSOFR3m,
            Currency::USD,
            start - 2,
            start,
            end,
            end,
            CapletFloorletType::Caplet,
            Strike::Absolute(0.05),
        );
        let (expected, _) = black_price_and_vega(&caplet, 0.05);
        let trade = CapletFloorletTrade::new(
            caplet.with_day_counter(DayCounter::Actual365),
            today(),
            NOTIONAL_USD,
            Side::LongReceive,
        );
        let adjusted = price(&trade, BLACK_VOL)?;
        assert!((adjusted / expected - 360.0 / 365.0).abs() < 1e-10);
        Ok(())
    }

    #[test]
    fn black_caplet_vega_matches_parallel_surface_shift() -> crate::TestResult {
        let caplet = trade(CapletFloorletType::Caplet, Strike::Absolute(0.05));
        let results = ClosedFormBlackCapletPricer::new().evaluate(
            &caplet,
            &[Request::Value, Request::Sensitivities],
            &black_market(SIMPLE_RATE, BLACK_VOL),
        )?;
        let (_, expected) = black_price_and_vega(caplet.instrument(), 0.05);
        assert!(results.price().ok_or("missing price")? > 0.0);
        assert!((parallel_vega(&results)? - expected).abs() < 0.01);
        Ok(())
    }

    #[test]
    fn black_caplet_curve_risk_matches_central_difference() -> Result<()> {
        let caplet = trade(CapletFloorletType::Caplet, Strike::Absolute(0.05));
        check_curve_risk(&ClosedFormBlackCapletPricer::new(), &caplet, |rate| {
            black_market(rate, BLACK_VOL)
        })
    }

    #[test]
    fn caplet_floorlet_parity_matches_fra_value() -> Result<()> {
        for strike in [0.02, 0.04, 0.07] {
            let caplet = trade(CapletFloorletType::Caplet, Strike::Absolute(strike));
            let floorlet = trade(CapletFloorletType::Floorlet, Strike::Absolute(strike));
            let coupon = caplet.instrument();
            let accrual = DayCounter::Actual360
                .year_fraction(coupon.start_accrual_date(), coupon.end_accrual_date());
            let fra = NOTIONAL_USD
                * accrual
                * discount(coupon.payment_date())
                * (forward(coupon) - strike);
            for volatility in [0.05, 0.20, 0.80] {
                let difference = price(&caplet, volatility)? - price(&floorlet, volatility)?;
                assert!(
                    (difference - fra).abs() < 1e-6,
                    "strike {strike}, volatility {volatility}, difference {difference}, FRA {fra}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn caplet_boundary_conditions_at_extreme_vols() -> Result<()> {
        let caplet = |strike| trade(CapletFloorletType::Caplet, Strike::Absolute(strike));
        let start_discount = discount(Date::new(2025, 7, 2));
        let payment_discount = discount(Date::new(2025, 10, 2));
        let cap_bound = NOTIONAL_USD * (start_discount - payment_discount);
        let intrinsic =
            (NOTIONAL_USD * (92.0 / 360.0) * payment_discount).mul_add(-0.02, cap_bound);
        for volatility in [0.0, 1e-6] {
            assert!((price(&caplet(0.02), volatility)? - intrinsic).abs() / intrinsic < 1e-8);
            assert!(price(&caplet(0.08), volatility)?.abs() < 1e-8);
        }
        let extreme = price(&caplet(0.04), 5.0)?;
        assert!(extreme > 0.9 * cap_bound && extreme <= cap_bound + 1e-6);
        Ok(())
    }

    #[test]
    fn caplet_premium_increases_with_black_volatility() -> Result<()> {
        let caplet = trade(CapletFloorletType::Caplet, Strike::Absolute(0.04));
        let mut previous = 0.0;
        for volatility in [0.05, 0.1, 0.2, 0.4, 0.8] {
            let premium = price(&caplet, volatility)?;
            assert!(premium > previous, "volatility {volatility}");
            previous = premium;
        }
        Ok(())
    }
}

// Exercise the shared fixing, settlement and trade-side rules through both engines.
#[cfg(test)]
mod lifecycle_tests {
    use std::{
        cell::RefCell,
        collections::{BTreeMap, HashMap},
        rc::Rc,
    };

    use super::ClosedFormBlackCapletPricer;
    use crate::{
        core::{
            elements::volatilitysurfaceelement::VolatilitySurfaceElement,
            evaluation::evaluationresults::EvaluationResults,
            marketdatahandling::marketdata::{MarketData, MarketDataProvider},
            pricer::Pricer,
            request::Request,
            trade::Side,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::rates::{
            capfloor::{CapFloor, CapFloorTrade, CapFloorType},
            capletfloorlet::{CapletFloorlet, CapletFloorletTrade, CapletFloorletType},
        },
        pricers::rates::{
            closedformblackcappricer::ClosedFormBlackCapPricer,
            closedformhullwhitecapletpricer::ClosedFormHullWhiteCapletPricer,
            closedformhullwhitecappricer::ClosedFormHullWhiteCapPricer,
            optionlet::test_support::{
                black_market, discount, today, FlatMarket, BLACK_VOL, NOTIONAL_USD, SIMPLE_RATE,
            },
        },
        quotes::fxstore::{FXRateRecord, FXStore},
        time::{date::Date, daycounter::DayCounter},
        utils::errors::QSError,
        volatility::{
            surfaces::interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
            volatilityindexing::{SmileType, Strike, VolatilityType},
        },
    };

    fn optionlet_provider() -> FlatMarket {
        let fx = FXStore::from_records([FXRateRecord::new(Currency::USD, Currency::EUR, 0.9)]);
        black_market(SIMPLE_RATE, BLACK_VOL).with_reporting_currency(Currency::EUR, fx)
    }

    fn optionlet(kind: CapletFloorletType, fixing_date: Date) -> CapletFloorlet {
        CapletFloorlet::new(
            "TEST".into(),
            MarketIndex::TermSOFR3m,
            Currency::USD,
            fixing_date,
            Date::new(2025, 7, 2),
            Date::new(2025, 10, 2),
            Date::new(2025, 10, 2),
            kind,
            Strike::Absolute(0.04),
        )
    }

    fn assert_scale(
        reference: &EvaluationResults,
        result: &EvaluationResults,
        scale: f64,
    ) -> crate::TestResult {
        let expected = reference.price().ok_or("missing reference price")? * scale;
        assert!(expected.abs() > 0.0);
        assert!((result.price().ok_or("missing result price")? - expected).abs() < 1e-8);
        let risk = result
            .sensitivities()
            .ok_or("missing result sensitivities")?;
        let base_risk = reference
            .sensitivities()
            .ok_or("missing reference sensitivities")?;
        assert_eq!(base_risk.instrument_keys(), risk.instrument_keys());
        assert!(risk
            .instrument_keys()
            .iter()
            .any(|label| label == "USD/EUR"));
        assert!(risk.exposure().iter().any(|value| value.abs() > 0.0));
        for (original, actual) in base_risk.exposure().iter().zip(risk.exposure()) {
            assert!(original.mul_add(scale, -actual).abs() < 1e-7);
        }
        Ok(())
    }

    fn check_optionlet_sign_and_requests(
        single: &impl Pricer<Item = CapletFloorletTrade>,
        strip: &impl Pricer<Item = CapFloorTrade>,
        provider: &FlatMarket,
    ) -> crate::TestResult {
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
            let short = single.evaluate(&trade(Side::ShortPay), &repeated, provider)?;
            assert_scale(&long, &short, -1.0)?;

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
            let short_strip = strip.evaluate(&position(Side::ShortPay), &repeated, provider)?;
            assert_scale(&long, &long_strip, 2.0)?;
            assert_scale(&long, &short_strip, -2.0)?;

            let override_trade = CapletFloorletTrade::new(
                coupon.with_day_counter(DayCounter::Actual365),
                today,
                1_000_000.0,
                Side::LongReceive,
            );
            assert_scale(
                &long,
                &single.evaluate(&override_trade, &requests, provider)?,
                360.0 / 365.0,
            )?;
        }
        Ok(())
    }

    #[test]
    fn both_engines_sign_price_and_each_risk_once_in_reporting_currency() -> crate::TestResult {
        let provider = optionlet_provider();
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

    fn check_fixings(pricer: &impl Pricer<Item = CapletFloorletTrade>) -> crate::TestResult {
        let mut provider = optionlet_provider();
        let today = provider.evaluation_date();
        let past = Date::new(2024, 12, 31);
        let trade = |fixing_date, side| {
            CapletFloorletTrade::new(
                optionlet(CapletFloorletType::Caplet, fixing_date),
                today,
                1_000_000.0,
                side,
            )
        };
        let requests = [Request::Value, Request::Sensitivities];
        let long = trade(past, Side::LongReceive);
        assert!(pricer.evaluate(&long, &requests, &provider).is_err());
        let today_trade = trade(today, Side::LongReceive);
        let today_value = pricer.evaluate(&today_trade, &requests, &provider)?;
        // The simple 4% curve projects a rate below the 4% strike.
        assert_eq!(today_value.price(), Some(0.0));
        let data = provider.market_data();
        *provider.market_data_mut() = MarketData::new(
            HashMap::from([(MarketIndex::TermSOFR3m, BTreeMap::from([(past, 0.06)]))]),
            data.constructed_elements().clone(),
        )
        .with_base_currency(Currency::EUR)
        .with_fx_store(data.fx_store().ok_or("missing FX store")?.clone());
        let fixed = pricer.evaluate(&long, &requests, &provider)?;
        let short = pricer.evaluate(&trade(past, Side::ShortPay), &requests, &provider)?;
        assert_scale(&fixed, &short, -1.0)?;
        let payment_date = Date::new(2025, 10, 2);
        let accrual = DayCounter::Actual360.year_fraction(Date::new(2025, 7, 2), payment_date);
        let expected_eur = NOTIONAL_USD * accrual * (0.06 - 0.04) * discount(payment_date) * 0.9;
        let fixed_value = fixed.price().ok_or("missing fixed caplet price")?;
        assert!((fixed_value - expected_eur).abs() < 1e-8);
        provider.set_evaluation_date(Date::new(2025, 10, 3));
        let settled = pricer.evaluate(&long, &requests, &provider)?;
        assert_eq!(settled.price(), Some(0.0));
        let settled_risk = settled
            .sensitivities()
            .ok_or("missing settled caplet risk")?;
        assert_eq!(settled_risk.exposure(), [] as [f64; 0]);
        Ok(())
    }

    #[test]
    fn fixing_and_payment_boundaries_are_shared_across_models() -> crate::TestResult {
        check_fixings(&ClosedFormBlackCapletPricer::new())?;
        check_fixings(&ClosedFormHullWhiteCapletPricer::new(0.05, 0.01))
    }

    #[test]
    fn hull_white_rejects_invalid_parameters_and_handles_degenerate_limits() -> crate::TestResult {
        let provider = optionlet_provider();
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
            assert!(result.price().ok_or("missing price")?.is_finite());
            assert!(result
                .sensitivities()
                .ok_or("missing sensitivities")?
                .exposure()
                .iter()
                .all(|value| value.is_finite()));
        }
        Ok(())
    }

    #[test]
    fn black_rejects_normal_volatility_even_for_a_valid_coupon() {
        let mut provider = optionlet_provider();
        let coupon = optionlet(CapletFloorletType::Caplet, Date::new(2025, 7, 2));
        let trade = CapletFloorletTrade::new(coupon, today(), NOTIONAL_USD, Side::LongReceive);
        let requests = [Request::Value, Request::Sensitivities];
        let index = MarketIndex::TermSOFR3m;
        let normal = InterpolatedVolatilitySurface::new(
            provider.evaluation_date(),
            index.clone(),
            BTreeMap::new(),
            VolatilityType::Normal,
            SmileType::Strike,
        );
        provider
            .market_data_mut()
            .constructed_elements_mut()
            .volatility_surfaces_mut()
            .insert(
                index.clone(),
                VolatilitySurfaceElement::new(index, Rc::new(RefCell::new(normal))),
            );
        let black = ClosedFormBlackCapletPricer::new();
        assert!(matches!(black.evaluate(&trade, &requests, &provider),
            Err(QSError::InvalidValueErr(message)) if message.contains("lognormal")));
    }

    #[test]
    fn held_curve_read_returns_an_error_and_allows_retry() -> crate::TestResult {
        let provider = optionlet_provider();
        let coupon = optionlet(CapletFloorletType::Caplet, Date::new(2025, 7, 2));
        let index = coupon.market_index();
        let curve = provider
            .market_data()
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
        assert!(value.price().ok_or("missing price")? > 0.0);
        assert!(value.sensitivities().is_some());
        Ok(())
    }
}
