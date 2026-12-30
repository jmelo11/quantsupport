use crate::{
    core::{
        collateral::DiscountPolicy,
        evaluationresults::EvaluationResults,
        marketdatahandling::marketdata::{MarketDataProvider, MarketDataRequest},
        pricer::Pricer,
        request::Request,
    },
    instruments::rates::capfloor::CapFloorTrade,
    pricers::rates::optionlet::{Model, Position},
    utils::errors::Result,
};

/// Prices a cap or floor strip using the Hull-White one-factor model.
///
/// The price sums the values of the individual coupons. With anchoring
/// enabled, an unpaid coupon fixing today uses the published rate when
/// available and the forward until publication.
/// See [`super::closedformhullwhitecapletpricer::ClosedFormHullWhiteCapletPricer`]
/// for the single-period formula.
///
/// For each future fixing, the index day-count convention determines
/// time to fixing, both accrual dates and payment. A coupon day-count override
/// changes only the accrual fraction used to scale the payoff. Relative
/// strikes are proportional to each coupon's forward rate.
///
/// Mean reversion `alpha` is positive and measured in inverse years.
/// Short-rate volatility `sigma` is nonnegative and measured in absolute
/// rate units per square-root year. Both parameters must be finite.
/// At zero volatility each coupon is worth its discounted intrinsic value.
///
/// Use a positive notional in the trade currency. The trade side determines
/// the sign of both value and sensitivities.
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
    use crate::{prelude::*, pricers::rates::optionlet::test_support::*};

    use super::ClosedFormHullWhiteCapPricer;

    #[test]
    fn quarterly_cap_and_floor_match_sums_of_hull_white_bond_options() -> crate::TestResult {
        let engine = ClosedFormHullWhiteCapPricer::new(MEAN_REVERSION, SHORT_RATE_VOL);
        let market = flat_market(SIMPLE_RATE, DayCounter::Actual360);
        let curve = FlatForwardTermStructure::new(today(), SIMPLE_RATE, RateDefinition::default());
        let model = HullWhite::new(MEAN_REVERSION, &curve);
        let index_day_counter = DayCounter::Actual360;
        for (kind, strike) in [(CapFloorType::Cap, 0.05), (CapFloorType::Floor, 0.03)] {
            let trade = quarterly_strip(kind, Strike::Absolute(strike));
            let result = engine.evaluate(&trade, &[Request::Value], &market)?;
            let mut expected = 0.0;
            for coupon in trade.instrument().caplet_floorlets() {
                let time_to_accrual_start =
                    index_day_counter.year_fraction(today(), coupon.start_accrual_date());
                let time_to_payment =
                    index_day_counter.year_fraction(today(), coupon.payment_date());
                let premium = match kind {
                    CapFloorType::Cap => model.caplet_price(
                        strike,
                        time_to_accrual_start,
                        time_to_payment,
                        SHORT_RATE_VOL,
                        &curve,
                    )?,
                    CapFloorType::Floor => model.floorlet_price(
                        strike,
                        time_to_accrual_start,
                        time_to_payment,
                        SHORT_RATE_VOL,
                        &curve,
                    )?,
                };
                expected += premium;
            }
            let price = result.price().ok_or("missing price")?;
            assert!(
                NOTIONAL_USD.mul_add(-expected, price).abs() < 1e-4,
                "{kind:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn quarterly_cap_curve_risk_matches_central_difference() -> Result<()> {
        let engine = ClosedFormHullWhiteCapPricer::new(MEAN_REVERSION, SHORT_RATE_VOL);
        let trade = quarterly_strip(CapFloorType::Cap, Strike::Absolute(0.05));
        check_curve_risk(&engine, &trade, |rate| {
            flat_market(rate, DayCounter::Actual360)
        })
    }
}
