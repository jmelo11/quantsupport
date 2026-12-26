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
/// A caplet is a put on a zero-coupon bond and a floorlet is a call.
/// For an index accrual fraction `tau` and decimal strike `K`, the bond
/// strike is `1 / (1 + tau * K)`. Multiply the bond option price by
/// `1 + tau * K` for the value per unit of notional. A coupon day-count
/// override scales that value by the ratio of coupon to index accrual.
///
/// The fixing date determines when the payoff becomes intrinsic. For a
/// future fixing, the bond option expires at the accrual start and the bond
/// matures on the payment date. The index day-count convention measures
/// both times from valuation. The standard bond-option identity assumes
/// fixing at accrual start and payment at accrual end.
///
/// A relative strike `p` means `forward * (1 + p)`. Mean reversion `alpha`
/// is positive and measured in inverse years. Short-rate volatility `sigma`
/// is nonnegative and measured in absolute rate units per square-root year.
/// Both must be finite. Zero volatility gives discounted intrinsic value.
///
/// When [`DiscountPolicy`] selects another payment curve, the pricer scales
/// the result by the payment-date discount factor on that curve divided by
/// the corresponding factor on the projection curve.
///
/// Use a positive notional in the trade currency. The trade side determines
/// the sign of both value and sensitivities.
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

/// Standard deviation of the log forward bond price at option expiry.
/// `exp_m1` retains precision at small positive mean reversion.
fn bond_volatility(
    alpha: f64,
    sigma: f64,
    time_to_accrual_start: f64,
    time_to_payment: f64,
) -> f64 {
    let bond_loading = -(-alpha * (time_to_payment - time_to_accrual_start)).exp_m1() / alpha;
    let variance_time = -(-2.0 * alpha * time_to_accrual_start).exp_m1() / (2.0 * alpha);
    sigma * bond_loading * variance_time.sqrt()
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
    let index_day_counter = inputs.index_day_counter;
    let start_date = coupon.start_accrual_date();
    let time_to_accrual_start = index_day_counter.year_fraction(market.today, start_date);
    let time_to_payment = index_day_counter.year_fraction(market.today, coupon.payment_date());
    if time_to_accrual_start <= 0.0 || sigma == 0.0 {
        return inputs.intrinsic_value(market);
    }
    let volatility = bond_volatility(alpha, sigma, time_to_accrual_start, time_to_payment);
    let index_accrual_fraction =
        index_day_counter.year_fraction(start_date, coupon.end_accrual_date());
    let strike_factor = index_accrual_fraction.mul_add(inputs.strike, 1.0);
    if index_accrual_fraction <= 0.0
        || strike_factor <= 0.0
        || !volatility.is_finite()
        || volatility < 0.0
    {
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
    ) * (inputs.coupon_accrual_fraction / index_accrual_fraction);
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
    use crate::{prelude::*, pricers::rates::optionlet::test_support::*};

    use super::ClosedFormHullWhiteCapletPricer;

    fn trade(kind: CapletFloorletType, strike: f64) -> CapletFloorletTrade {
        let start = Date::new(2026, 1, 2);
        let coupon = quarterly_coupon(start, kind, Strike::Absolute(strike));
        CapletFloorletTrade::new(coupon, today(), NOTIONAL_USD, Side::LongReceive)
    }

    fn price(kind: CapletFloorletType, strike: f64) -> Result<f64> {
        let engine = ClosedFormHullWhiteCapletPricer::new(MEAN_REVERSION, SHORT_RATE_VOL);
        let result = engine.evaluate(
            &trade(kind, strike),
            &[Request::Value],
            &flat_market(SIMPLE_RATE),
        )?;
        Ok(result.price().unwrap())
    }

    #[test]
    fn caplet_and_floorlet_match_scalar_hull_white_bond_options() -> Result<()> {
        let curve = FlatForwardTermStructure::new(today(), SIMPLE_RATE, RateDefinition::default());
        let model = HullWhite::new(MEAN_REVERSION, &curve);
        // One year to reset and 90 more days to payment, both on ACT/360.
        let time_to_accrual_start = 365.0 / 360.0;
        let time_to_payment = 455.0 / 360.0;
        let caplet = model.caplet_price(
            0.05,
            time_to_accrual_start,
            time_to_payment,
            SHORT_RATE_VOL,
            &curve,
        )?;
        let floorlet = model.floorlet_price(
            0.03,
            time_to_accrual_start,
            time_to_payment,
            SHORT_RATE_VOL,
            &curve,
        )?;
        assert!((price(CapletFloorletType::Caplet, 0.05)? - NOTIONAL_USD * caplet).abs() < 1e-6);
        assert!(
            (price(CapletFloorletType::Floorlet, 0.03)? - NOTIONAL_USD * floorlet).abs() < 1e-6
        );
        Ok(())
    }

    #[test]
    fn hw_caplet_sensitivities_bump_and_reprice() -> Result<()> {
        let engine = ClosedFormHullWhiteCapletPricer::new(MEAN_REVERSION, SHORT_RATE_VOL);
        check_curve_risk(
            &engine,
            &trade(CapletFloorletType::Caplet, 0.05),
            flat_market,
        )
    }

    #[test]
    fn hw_caplet_put_call_parity() -> Result<()> {
        let strike = 0.04;
        let caplet = price(CapletFloorletType::Caplet, strike)?;
        let floorlet = price(CapletFloorletType::Floorlet, strike)?;
        let reset_discount = discount(Date::new(2026, 1, 2));
        let payment_discount = discount(Date::new(2026, 4, 2));
        let repayment = (90.0_f64 / 360.0).mul_add(strike, 1.0);
        let fra = NOTIONAL_USD * (reset_discount - repayment * payment_discount);
        assert!((caplet - floorlet - fra).abs() < 1e-6);
        Ok(())
    }
}
