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

/// Prices a cap/floor strip by summing Black caplet/floorlet values.
///
/// Each optionlet expires on its fixing date. The index day-count convention
/// determines time to expiry. A coupon day-count override changes only the
/// accrual fraction used to scale the payoff. Rates, strikes and annualized
/// Black volatilities are decimals. With historical fixings enabled, past
/// observations determine fixed but unpaid coupons. A published rate
/// for today overrides the projected rate, even when the publication is zero.
///
/// For future fixings, the pricer resolves `Strike::ATM` to each coupon's forward and
/// `Strike::Relative(p)` to `forward * (1 + p)` before querying the surface.
/// A [`DiscountPolicy`] can select a separate payment curve.
///
/// Use a positive notional in the trade currency. The trade side determines
/// the sign of both value and sensitivities.
///
/// ## Example
/// ```rust
/// use quantsupport::prelude::*;
///
/// let pricer = ClosedFormBlackCapPricer::new();
///
/// let cap = MakeCapFloor::default()
///     .with_identifier("CAP-3Y".to_string())
///     .with_start_date(Date::new(2024, 1, 1))
///     .with_maturity_date(Date::new(2027, 1, 1))
///     .with_strike(0.04)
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
/// assert_eq!(trade.instrument().caplet_floorlets().len(), 12);
/// assert!(pricer.market_data_request(&trade).is_some());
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

impl Pricer for ClosedFormBlackCapPricer {
    type Item = CapFloorTrade;
    type Policy = dyn DiscountPolicy;

    fn evaluate(
        &self,
        trade: &CapFloorTrade,
        requests: &[Request],
        ctx: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        Position::from(trade).evaluate(Model::Black, self.discount_policy(), requests, ctx)
    }

    fn market_data_request(&self, trade: &CapFloorTrade) -> Option<MarketDataRequest> {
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
    use crate::{prelude::*, pricers::rates::optionlet::test_support::*};

    #[test]
    fn quarterly_cap_and_floor_match_discounted_black_payoffs() -> crate::TestResult {
        let market = black_market(SIMPLE_RATE, BLACK_VOL);
        for (kind, strike) in [(CapFloorType::Cap, 0.05), (CapFloorType::Floor, 0.08)] {
            let trade = quarterly_strip(kind, Strike::Absolute(strike));
            let results = ClosedFormBlackCapPricer::new().evaluate(
                &trade,
                &[Request::Value, Request::Sensitivities],
                &market,
            )?;
            let mut premium = 0.0;
            let mut vega = 0.0;
            for coupon in trade.instrument().caplet_floorlets() {
                let (coupon_price, coupon_vega) = black_price_and_vega(coupon, strike);
                premium += coupon_price;
                vega += coupon_vega;
            }
            assert!(
                (results.price().ok_or("missing price")? - premium).abs() < 1e-4,
                "{kind:?}"
            );
            assert!((parallel_vega(&results)? - vega).abs() < 0.01, "{kind:?}");
        }
        Ok(())
    }

    #[test]
    fn atm_and_relative_caps_resolve_a_strike_at_each_reset() -> crate::TestResult {
        let market = black_market(SIMPLE_RATE, BLACK_VOL);
        // Flat simple spot rates produce different forwards at each reset.
        for (strike, multiple) in [(Strike::ATM, 1.0), (Strike::Relative(0.01), 1.01)] {
            let trade = quarterly_strip(CapFloorType::Cap, strike);
            let expected: f64 = trade
                .instrument()
                .caplet_floorlets()
                .iter()
                .map(|coupon| black_price_and_vega(coupon, multiple * forward(coupon)).0)
                .sum();
            let results =
                ClosedFormBlackCapPricer::new().evaluate(&trade, &[Request::Value], &market)?;
            assert!(
                (results.price().ok_or("missing price")? - expected).abs() < 1e-4,
                "{strike:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn quarterly_cap_curve_risk_matches_central_difference() -> Result<()> {
        let trade = quarterly_strip(CapFloorType::Cap, Strike::Absolute(0.05));
        check_curve_risk(&ClosedFormBlackCapPricer::new(), &trade, |rate| {
            black_market(rate, BLACK_VOL)
        })
    }
}
