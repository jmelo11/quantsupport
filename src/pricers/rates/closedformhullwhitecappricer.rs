use super::optionlet::{Model, Position};
use crate::{
    core::{
        collateral::DiscountPolicy,
        evaluationresults::EvaluationResults,
        marketdatahandling::marketdata::{MarketDataProvider, MarketDataRequest},
        pricer::Pricer,
        request::Request,
    },
    instruments::rates::capfloor::CapFloorTrade,
    utils::errors::Result,
};

/// Prices a cap or floor strip using the Hull-White one-factor model.
///
/// Each constituent caplet/floorlet is priced via the Jamshidian
/// bond-option decomposition and the results are summed.
/// See [`super::closedformhullwhitecapletpricer::ClosedFormHullWhiteCapletPricer`]
/// for the single-period formula.
///
/// `alpha` is in inverse years and `sigma` is absolute rate volatility per
/// square-root year. Index metadata supplies accrual/rate conventions.
/// Option times run from evaluation to accrual start and relative strikes
/// mean `F * (1 + p)`. A coupon day count overrides only payment accrual.
/// Evaluation requires finite alpha > 0 and finite sigma >= 0. At zero
/// volatility each coupon pays its discounted intrinsic value.
///
/// Supply a positive notional. The pricer applies the trade side once to
/// both price and risk. Remove any external sign adjustment.
pub struct ClosedFormHullWhiteCapPricer {
    alpha: f64,
    sigma: f64,
    discount_policy: Option<Box<dyn DiscountPolicy>>,
}

impl ClosedFormHullWhiteCapPricer {
    /// Creates a new [`ClosedFormHullWhiteCapPricer`] with the given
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

impl Pricer for ClosedFormHullWhiteCapPricer {
    type Item = CapFloorTrade;
    type Policy = dyn DiscountPolicy;

    fn evaluate(
        &self,
        trade: &CapFloorTrade,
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

    fn market_data_request(&self, trade: &CapFloorTrade) -> Option<MarketDataRequest> {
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
        instruments::rates::{
            capfloor::{CapFloor, CapFloorTrade, CapFloorType},
            capletfloorlet::{CapletFloorlet, CapletFloorletType},
        },
        models::hullwhite::hullwhitemodel::HullWhite,
        pricers::rates::closedformhullwhitecappricer::ClosedFormHullWhiteCapPricer,
        rates::{
            interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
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

    /// Builds flat forward and discount curves for Hull-White cap valuation tests.
    fn setup_hw_cap_market_data(
        trade_date: Date,
        market_index: &MarketIndex,
        risk_free_rate: f64,
    ) -> MarketData {
        let discount_curve = FlatForwardTermStructure::new(
            trade_date,
            Recorded::from(risk_free_rate),
            RateDefinition::default(),
        )
        .with_pillar_label("discount_rate".to_string());

        let mut constructed_elements = ConstructedElementStore::default();
        constructed_elements.discount_curves_mut().insert(
            market_index.clone(),
            DiscountCurveElement::new(market_index.clone(), Rc::new(RefCell::new(discount_curve))),
        );

        MarketData::new(HashMap::new(), constructed_elements)
    }

    /// Builds a scalar flat curve for independent Hull-White price checks.
    fn flat_f64_curve(ref_date: Date, rate: f64) -> FlatForwardTermStructure<f64> {
        FlatForwardTermStructure::new(ref_date, rate, RateDefinition::default())
    }

    #[test]
    fn hw_cap_price_equals_sum_of_caplet_prices() -> Result<()> {
        let alpha = 0.1_f64;
        let sigma = 0.01;
        let r = 0.04;
        let strike = 0.05;
        let notional = 1_000_000.0;

        let trade_date = Date::new(2025, 1, 2);
        let market_index = MarketIndex::TermSOFR3m;
        let dc = DayCounter::Actual360;

        // Build a 4-period caplet strip (quarterly, 1Y–2Y)
        let mut caplets = Vec::new();
        let mut date = trade_date + Period::new(1, TimeUnit::Years);
        for i in 0..4 {
            let start = date;
            let end = start + Period::new(3, TimeUnit::Months);
            caplets.push(CapletFloorlet::new(
                format!("CAPLET_{i}"),
                market_index.clone(),
                Currency::USD,
                start,
                start,
                end,
                end,
                CapletFloorletType::Caplet,
                Strike::Absolute(strike),
            ));
            date = end;
        }

        let start_date = trade_date + Period::new(1, TimeUnit::Years);
        let end_date = date;
        let cap = CapFloor::new(
            "HW_CAP".to_string(),
            caplets.clone(),
            market_index.clone(),
            Currency::USD,
            start_date,
            end_date,
            CapFloorType::Cap,
            Strike::Absolute(strike),
        );
        let trade = CapFloorTrade::new(cap, trade_date, notional, Side::LongReceive);

        let market_data = setup_hw_cap_market_data(trade_date, &market_index, r);
        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormHullWhiteCapPricer::new(alpha, sigma);
        let results = pricer.evaluate(&trade, &[Request::Value], &provider)?;
        let cap_price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".into()))?;

        // Sum of individual HW caplet prices
        let f64_curve = flat_f64_curve(trade_date, r);
        let hw = HullWhite::new(alpha, &f64_curve);
        let mut expected = 0.0;
        for c in &caplets {
            let t = dc.year_fraction(trade_date, c.start_accrual_date());
            let big_s = dc.year_fraction(trade_date, c.payment_date());
            expected += hw.caplet_price(strike, t, big_s, sigma, &f64_curve)?;
        }
        expected *= notional;

        println!("Cap pricer price:         {cap_price}");
        println!("Sum of HW caplet prices:  {expected}");
        assert!(
            (cap_price - expected).abs() < 1e-4,
            "cap price mismatch: pricer={cap_price}, sum={expected}"
        );
        Ok(())
    }

    #[test]
    fn hw_floor_price_equals_sum_of_floorlet_prices() -> Result<()> {
        let alpha = 0.1_f64;
        let sigma = 0.01;
        let r = 0.04;
        let strike = 0.03;
        let notional = 1_000_000.0;

        let trade_date = Date::new(2025, 1, 2);
        let market_index = MarketIndex::TermSOFR3m;
        let dc = DayCounter::Actual360;

        let mut floorlets = Vec::new();
        let mut date = trade_date + Period::new(1, TimeUnit::Years);
        for i in 0..4 {
            let start = date;
            let end = start + Period::new(3, TimeUnit::Months);
            floorlets.push(CapletFloorlet::new(
                format!("FLOORLET_{i}"),
                market_index.clone(),
                Currency::USD,
                start,
                start,
                end,
                end,
                CapletFloorletType::Floorlet,
                Strike::Absolute(strike),
            ));
            date = end;
        }

        let start_date = trade_date + Period::new(1, TimeUnit::Years);
        let end_date = date;
        let floor = CapFloor::new(
            "HW_FLOOR".to_string(),
            floorlets.clone(),
            market_index.clone(),
            Currency::USD,
            start_date,
            end_date,
            CapFloorType::Floor,
            Strike::Absolute(strike),
        );
        let trade = CapFloorTrade::new(floor, trade_date, notional, Side::LongReceive);

        let market_data = setup_hw_cap_market_data(trade_date, &market_index, r);
        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormHullWhiteCapPricer::new(alpha, sigma);
        let results = pricer.evaluate(&trade, &[Request::Value], &provider)?;
        let floor_price = results
            .price()
            .ok_or_else(|| QSError::UnexpectedErr("Missing price".into()))?;

        let f64_curve = flat_f64_curve(trade_date, r);
        let hw = HullWhite::new(alpha, &f64_curve);
        let mut expected = 0.0;
        for c in &floorlets {
            let t = dc.year_fraction(trade_date, c.start_accrual_date());
            let big_s = dc.year_fraction(trade_date, c.payment_date());
            expected += hw.floorlet_price(strike, t, big_s, sigma, &f64_curve)?;
        }
        expected *= notional;

        println!("Floor pricer price:         {floor_price}");
        println!("Sum of HW floorlet prices:  {expected}");
        assert!(
            (floor_price - expected).abs() < 1e-4,
            "floor price mismatch: pricer={floor_price}, sum={expected}"
        );
        Ok(())
    }

    #[test]
    fn hw_cap_sensitivities_non_empty() -> Result<()> {
        let alpha = 0.1_f64;
        let sigma = 0.01;
        let r = 0.04;
        let strike = 0.05;
        let notional = 1_000_000.0;

        let trade_date = Date::new(2025, 1, 2);
        let market_index = MarketIndex::TermSOFR3m;

        let mut caplets = Vec::new();
        let mut date = trade_date + Period::new(1, TimeUnit::Years);
        for i in 0..4 {
            let start = date;
            let end = start + Period::new(3, TimeUnit::Months);
            caplets.push(CapletFloorlet::new(
                format!("CAPLET_{i}"),
                market_index.clone(),
                Currency::USD,
                start,
                start,
                end,
                end,
                CapletFloorletType::Caplet,
                Strike::Absolute(strike),
            ));
            date = end;
        }

        let start_date = trade_date + Period::new(1, TimeUnit::Years);
        let end_date = date;
        let cap = CapFloor::new(
            "HW_CAP".to_string(),
            caplets,
            market_index.clone(),
            Currency::USD,
            start_date,
            end_date,
            CapFloorType::Cap,
            Strike::Absolute(strike),
        );
        let trade = CapFloorTrade::new(cap, trade_date, notional, Side::LongReceive);

        let market_data = setup_hw_cap_market_data(trade_date, &market_index, r);
        let provider = SimpleMarketDataProvider {
            evaluation_date: trade_date,
            market_data,
        };

        let pricer = ClosedFormHullWhiteCapPricer::new(alpha, sigma);
        let results =
            pricer.evaluate(&trade, &[Request::Value, Request::Sensitivities], &provider)?;

        let price = results.price().unwrap();
        assert!(price > 0.0, "cap price should be positive");

        let sens = results
            .sensitivities()
            .ok_or_else(|| QSError::UnexpectedErr("Missing sensitivities".into()))?;
        assert!(
            !sens.instrument_keys().is_empty(),
            "sensitivities should not be empty"
        );
        println!(
            "Cap sensitivities: {:?} = {:?}",
            sens.instrument_keys(),
            sens.exposure()
        );
        Ok(())
    }
}
