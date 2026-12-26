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
    math::probability::normcdf::norm_cdf,
    utils::errors::{QSError, Result},
};

/// Prices a caplet or floorlet using the Hull-White one-factor model.
///
/// The caplet is represented as a zero-coupon bond option via the
/// Jamshidian decomposition:
///
/// $$
///   \text{Caplet}(0) = (1 + \tau K)\,\text{BondPut}(0;\, T,\, S,\, X)
/// $$
///
/// where $T$ is the accrual start, $S$ is the payment date,
/// $\tau$ is the index accrual fraction. A coupon day-count override scales
/// the payoff by the ratio of coupon to index accrual.
/// $K$ is the strike, and $X = 1/(1+\tau K)$.
///
/// `alpha` is in inverse years and `sigma` is absolute rate volatility per
/// square-root year. Times are measured from evaluation using index metadata,
/// not the instrument's separate fixing date. Relative strikes mean
/// `F * (1 + p)`. Evaluation requires finite alpha > 0 and finite sigma >= 0.
/// At zero volatility the rate option pays its discounted intrinsic value.
///
/// When a [`DiscountPolicy`] is set and yields a different discount index,
/// the pricer applies a deterministic ratio adjustment:
/// $\text{df}_{\text{disc}}(S) / \text{df}_{\text{fwd}}(S)$.
///
/// Supply a positive notional. The pricer applies the trade side once to
/// both price and risk. Remove any external sign adjustment.
pub struct ClosedFormHullWhiteCapletPricer {
    alpha: f64,
    sigma: f64,
    discount_policy: Option<Box<dyn DiscountPolicy>>,
}

impl ClosedFormHullWhiteCapletPricer {
    /// Creates a new [`ClosedFormHullWhiteCapletPricer`] with the given
    /// Hull-White parameters.
    #[must_use]
    pub fn new(alpha: f64, sigma: f64) -> Self {
        Self {
            alpha,
            sigma,
            discount_policy: None,
        }
    }
}

/// ZCB price standard deviation. `exp_m1` retains precision at small positive alpha.
fn bond_volatility(alpha: f64, sigma: f64, time_to_start: f64, time_to_payment: f64) -> f64 {
    let duration = -(-alpha * (time_to_payment - time_to_start)).exp_m1() / alpha;
    let variance_time = -(-2.0 * alpha * time_to_start).exp_m1() / (2.0 * alpha);
    sigma * duration * variance_time.sqrt()
}

fn bond_option_value(
    option_type: CapletFloorletType,
    strike_factor: f64,
    volatility: f64,
    discount_at_start: Recorded,
    discount_at_payment: Recorded,
) -> Recorded {
    let bond_strike = 1.0 / strike_factor;
    let discounted_strike = Recorded::from(bond_strike) * discount_at_start;
    let d1 = ((discount_at_payment / discounted_strike).ln()
        + Recorded::from(0.5 * volatility * volatility))
        / Recorded::from(volatility);
    let d2 = d1 - Recorded::from(volatility);
    let price = match option_type {
        // A caplet is a put on the underlying zero-coupon bond.
        CapletFloorletType::Caplet => {
            discounted_strike * norm_cdf(Recorded::zero() - d2)
                - discount_at_payment * norm_cdf(Recorded::zero() - d1)
        }
        CapletFloorletType::Floorlet => {
            discount_at_payment * norm_cdf(d1) - discounted_strike * norm_cdf(d2)
        }
    };
    Recorded::from(strike_factor) * price
}

pub(super) fn hull_white_value(
    inputs: &OptionletInputs<'_>,
    market: &OptionletMarket,
    alpha: f64,
    sigma: f64,
) -> Result<Recorded> {
    let coupon = inputs.coupon;
    let clock = inputs.index_day_counter;
    let start_date = coupon.start_accrual_date();
    let time_to_start = clock.year_fraction(market.today, start_date);
    let time_to_payment = clock.year_fraction(market.today, coupon.payment_date());
    if time_to_start <= 0.0 || sigma == 0.0 {
        return inputs.intrinsic_value(market);
    }
    let volatility = bond_volatility(alpha, sigma, time_to_start, time_to_payment);
    let index_accrual = clock.year_fraction(start_date, coupon.end_accrual_date());
    let strike_factor = index_accrual.mul_add(inputs.strike, 1.0);
    if index_accrual <= 0.0 || strike_factor <= 0.0 || !volatility.is_finite() || volatility < 0.0 {
        return Err(QSError::InvalidValueErr(
            "Invalid Hull-White accrual, bond strike or bond volatility".into(),
        ));
    }
    if volatility == 0.0 {
        return inputs.intrinsic_value(market);
    }
    let projection = market
        .get_discount_curve_element(&market.projection_index)?
        .curve();
    let discount_at_start = projection.discount_factor(start_date)?;
    let discount_at_payment = projection.discount_factor(coupon.payment_date())?;
    let value = bond_option_value(
        coupon.payoff_type(),
        strike_factor,
        volatility,
        discount_at_start,
        discount_at_payment,
    ) * (inputs.accrual / index_accrual);
    if market.projection_index == market.discount_index {
        Ok(value)
    } else {
        Ok(value * market.payment_discount(coupon)? / discount_at_payment)
    }
}

impl Pricer for ClosedFormHullWhiteCapletPricer {
    type Item = CapletFloorletTrade;
    type Policy = dyn DiscountPolicy;

    fn evaluate(
        &self,
        trade: &CapletFloorletTrade,
        requests: &[Request],
        ctx: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        Position::from(trade).evaluate(
            Model::HullWhite {
                alpha: self.alpha,
                sigma: self.sigma,
            },
            self.discount_policy(),
            requests,
            ctx,
        )
    }

    fn market_data_request(&self, trade: &CapletFloorletTrade) -> Option<MarketDataRequest> {
        Some(Position::from(trade).market_data_request(
            Model::HullWhite {
                alpha: self.alpha,
                sigma: self.sigma,
            },
            self.discount_policy(),
        ))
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
    use std::{cell::RefCell, collections::HashMap, rc::Rc};

    use crate::{
        ad::Recorded,
        core::{
            elements::curveelement::DiscountCurveElement,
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
        models::hullwhite::hullwhitemodel::HullWhite,
        pricers::rates::closedformhullwhitecapletpricer::ClosedFormHullWhiteCapletPricer,
        rates::{
            interestrate::RateDefinition,
            yieldtermstructure::{
                flatforwardtermstructure::FlatForwardTermStructure,
                interestratestermstructure::InterestRatesTermStructure,
            },
        },
        time::{date::Date, daycounter::DayCounter, enums::TimeUnit, period::Period},
        utils::errors::{QSError, Result},
        volatility::volatilityindexing::Strike,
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

    /// Builds market data with a flat Recorded discount curve.
    fn setup_hw_market_data(
        trade_date: Date,
        market_index: &MarketIndex,
        risk_free_rate: f64,
    ) -> (MarketData, FlatForwardTermStructure<Recorded>) {
        let discount_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(risk_free_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("discount_rate".to_string());

        let mut constructed_elements = ConstructedElementStore::default();
        constructed_elements.discount_curves_mut().insert(
            market_index.clone(),
            DiscountCurveElement::new(
                market_index.clone(),
                Rc::new(RefCell::new(discount_curve.clone())),
            ),
        );

        let market_data = MarketData::new(HashMap::new(), constructed_elements);
        (market_data, discount_curve)
    }

    /// Builds an f64 flat curve for use with `HullWhite::caplet_price`.
    fn flat_f64_curve(ref_date: Date, rate: f64) -> FlatForwardTermStructure<f64> {
        FlatForwardTermStructure::new(ref_date, rate, RateDefinition::default())
    }

    #[test]
    fn hw_caplet_matches_closed_form() -> Result<()> {
        let alpha = 0.1_f64;
        let sigma = 0.01;
        let r = 0.04;
        let strike = 0.05;
        let notional = 1_000_000.0;

        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(1, TimeUnit::Years);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let market_index = MarketIndex::TermSOFR3m;

        // DC = Actual360 (from TermSOFR3m rate_definition)
        let dc = DayCounter::Actual360;
        let t = dc.year_fraction(trade_date, start_date);
        let big_s = dc.year_fraction(trade_date, end_date);

        // Reference: HullWhite model closed-form caplet price
        let f64_curve = flat_f64_curve(trade_date, r);
        let hw = HullWhite::new(alpha, &f64_curve);
        let hw_price = hw.caplet_price(strike, t, big_s, sigma, &f64_curve)?;

        // Pricer
        let (market_data, _) = setup_hw_market_data(trade_date, &market_index, r);
        let caplet = CapletFloorlet::new(
            "HW_CAPLET".to_string(),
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

        let pricer = ClosedFormHullWhiteCapletPricer::new(alpha, sigma);
        let results = pricer.evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".into()))?;

        let expected = hw_price * notional;
        println!("Pricer price:      {price}");
        println!("HW closed-form:    {expected}");
        assert!(
            (price - expected).abs() < 1e-6,
            "caplet price mismatch: pricer={price}, hw={expected}"
        );
        Ok(())
    }

    #[test]
    fn hw_floorlet_matches_closed_form() -> Result<()> {
        let alpha = 0.1_f64;
        let sigma = 0.01;
        let r = 0.04;
        let strike = 0.03;
        let notional = 1_000_000.0;

        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(1, TimeUnit::Years);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let market_index = MarketIndex::TermSOFR3m;

        let dc = DayCounter::Actual360;
        let t = dc.year_fraction(trade_date, start_date);
        let big_s = dc.year_fraction(trade_date, end_date);

        let f64_curve = flat_f64_curve(trade_date, r);
        let hw = HullWhite::new(alpha, &f64_curve);
        let hw_price = hw.floorlet_price(strike, t, big_s, sigma, &f64_curve)?;

        let (market_data, _) = setup_hw_market_data(trade_date, &market_index, r);
        let floorlet = CapletFloorlet::new(
            "HW_FLOORLET".to_string(),
            market_index,
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            CapletFloorletType::Floorlet,
            Strike::Absolute(strike),
        );
        let trade = CapletFloorletTrade::new(floorlet, trade_date, notional, Side::LongReceive);
        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormHullWhiteCapletPricer::new(alpha, sigma);
        let results = pricer.evaluate(&trade, &[Request::Value], &provider)?;
        let price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".into()))?;

        let expected = hw_price * notional;
        println!("Pricer price:      {price}");
        println!("HW closed-form:    {expected}");
        assert!(
            (price - expected).abs() < 1e-6,
            "floorlet price mismatch: pricer={price}, hw={expected}"
        );
        Ok(())
    }

    #[test]
    fn hw_caplet_sensitivities_bump_and_reprice() -> Result<()> {
        let alpha = 0.1_f64;
        let sigma = 0.01;
        let r = 0.04;
        let strike = 0.05;
        let notional = 1.0;
        let bump = 1e-5;

        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(1, TimeUnit::Years);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let market_index = MarketIndex::TermSOFR3m;

        let caplet = CapletFloorlet::new(
            "HW_CAPLET".to_string(),
            market_index.clone(),
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            CapletFloorletType::Caplet,
            Strike::Absolute(strike),
        );
        let trade = CapletFloorletTrade::new(caplet, trade_date, notional, Side::LongReceive);
        let pricer = ClosedFormHullWhiteCapletPricer::new(alpha, sigma);

        // AD sensitivities
        let (md, _) = setup_hw_market_data(trade_date, &market_index, r);
        let results = pricer.evaluate(
            &trade,
            &[Request::Value, Request::Sensitivities],
            &SimpleMarketDataProvider {
                evaluation_date: trade_date,
                market_data: md,
            },
        )?;
        let sens = results
            .sensitivities()
            .ok_or_else(|| QSError::UnexpectedErr("Missing sensitivities".into()))?;

        let ad_rate_sens = sens
            .instrument_keys()
            .iter()
            .zip(sens.exposure().iter().copied())
            .find(|(k, _)| k.as_str() == "discount_rate")
            .map(|(_, v)| v)
            .ok_or_else(|| QSError::NotFoundErr("discount_rate not found".into()))?;

        // Bump-and-reprice
        let (md_up, _) = setup_hw_market_data(trade_date, &market_index, r + bump);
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
            .unwrap();

        let (md_dn, _) = setup_hw_market_data(trade_date, &market_index, r - bump);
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
            .unwrap();

        let fd_sens = (price_up - price_dn) / (2.0 * bump);

        println!("AD rate sens: {ad_rate_sens:.8}");
        println!("FD rate sens: {fd_sens:.8}");
        assert!(
            (ad_rate_sens - fd_sens).abs() < 1e-4,
            "rate sensitivity mismatch: ad={ad_rate_sens}, fd={fd_sens}"
        );
        Ok(())
    }

    #[test]
    fn hw_caplet_put_call_parity() -> Result<()> {
        let alpha = 0.1_f64;
        let sigma = 0.01;
        let r = 0.04;
        let strike = 0.04; // ATM for clean parity
        let notional = 1_000_000.0;

        let trade_date = Date::new(2025, 1, 2);
        let start_date = trade_date + Period::new(1, TimeUnit::Years);
        let end_date = start_date + Period::new(3, TimeUnit::Months);
        let market_index = MarketIndex::TermSOFR3m;

        let pricer = ClosedFormHullWhiteCapletPricer::new(alpha, sigma);

        let caplet = CapletFloorlet::new(
            "HW_CAPLET".to_string(),
            market_index.clone(),
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            CapletFloorletType::Caplet,
            Strike::Absolute(strike),
        );
        let floorlet = CapletFloorlet::new(
            "HW_FLOORLET".to_string(),
            market_index.clone(),
            Currency::USD,
            start_date,
            start_date,
            end_date,
            end_date,
            CapletFloorletType::Floorlet,
            Strike::Absolute(strike),
        );

        let (md, discount_curve) = setup_hw_market_data(trade_date, &market_index, r);

        let cap_trade = CapletFloorletTrade::new(caplet, trade_date, notional, Side::LongReceive);
        let floor_trade =
            CapletFloorletTrade::new(floorlet, trade_date, notional, Side::LongReceive);

        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data: md,
        };

        let cap_price = pricer
            .evaluate(&cap_trade, &[Request::Value], &provider)?
            .price()
            .unwrap();
        let floor_price = pricer
            .evaluate(&floor_trade, &[Request::Value], &provider)?
            .price()
            .unwrap();

        // Put-call parity: Caplet - Floorlet = notional * tau * (F - K) * df_pay
        let rate_def = RateDefinition::default();
        let dc = rate_def.day_counter();
        let tau = dc.year_fraction(start_date, end_date);
        let fwd = discount_curve
            .forward_rate(
                start_date,
                end_date,
                rate_def.compounding(),
                rate_def.frequency(),
            )?
            .value();
        let df_pay = discount_curve.discount_factor(end_date)?.value();
        let parity_rhs = notional * tau * (fwd - strike) * df_pay;

        let parity_lhs = cap_price - floor_price;
        println!("Caplet - Floorlet: {parity_lhs:.6}");
        println!("tau*(F-K)*df*N:    {parity_rhs:.6}");
        assert!(
            (parity_lhs - parity_rhs).abs() < 1e-2,
            "put-call parity violated: lhs={parity_lhs}, rhs={parity_rhs}"
        );
        Ok(())
    }
}
