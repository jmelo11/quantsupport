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
    pricers::rates::optionlet::{Model, OptionletInputs, OptionletMarket, Position},
    utils::errors::{QSError, Result},
};

/// Prices a caplet or floorlet using the Hull-White one-factor model.
///
/// For a future fixing the index must quote simple interest. A caplet
/// is a put on a zero-coupon bond and a floorlet is a call.
/// For an index accrual fraction `tau` and decimal strike `K`, the bond
/// strike is `1 / (1 + tau * K)`. Multiply the bond option price by
/// `1 + tau * K` for the value per unit of notional. A coupon day-count
/// override scales that value by the ratio of coupon to index accrual.
///
/// For a reset on or before valuation, discount the intrinsic payoff. With
/// anchoring enabled, require earlier history and use today's publication
/// when available. Forecast today's rate until publication. For a
/// future fixing, the bond option expires on the fixing date. The volatility
/// of the accrual return depends on both accrual dates. For delayed settlement
/// the payment-forward measure changes the expected rate through the covariance
/// of the accrual and payment bonds. Model times use the index day count.
///
/// A relative strike `p` means `forward * (1 + p)`. Mean reversion `alpha`
/// is positive and measured in inverse years. Short-rate volatility `sigma`
/// is nonnegative and measured in absolute rate units per square-root year.
/// Both must be finite. Zero volatility gives discounted intrinsic value.
///
/// The projection curve determines the forward. A [`DiscountPolicy`] can
/// select another curve to discount the payoff on its payment date.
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

/// Returns the log bond standard deviation and the adjustment to the
/// expected gross accrual factor under the payment-forward measure.
/// With identical accrual end and payment dates the adjustment is one.
fn payment_measure_parameters(
    alpha: f64,
    sigma: f64,
    fixing: f64,
    accrual_start: f64,
    accrual_end: f64,
    payment: f64,
) -> (f64, f64) {
    // B(fixing, maturity) - B(fixing, start) equals the loading from
    // accrual start multiplied by the decay from fixing to accrual start.
    let loading = |maturity: f64| -(-alpha * (maturity - accrual_start)).exp_m1() / alpha;
    let variance_time = -(-2.0 * alpha * fixing).exp_m1() / (2.0 * alpha);
    let decay = (-alpha * (accrual_start - fixing)).exp();
    let state_std_dev = sigma * variance_time.sqrt() * decay;
    let bond_volatility = loading(accrual_end) * state_std_dev;
    let payment_volatility = loading(payment) * state_std_dev;
    let adjustment = (bond_volatility * (bond_volatility - payment_volatility)).exp();
    (bond_volatility, adjustment)
}

fn bond_option_value(
    option_type: CapletFloorletType,
    strike_factor: f64,
    volatility: f64,
    discount_at_start: Recorded,
    discount_at_end: Recorded,
) -> Recorded {
    let bond_strike = 1.0 / strike_factor;
    let discounted_strike = Recorded::from(bond_strike) * discount_at_start;
    let d1 = ((discount_at_end / discounted_strike).ln()
        + Recorded::from(0.5 * volatility * volatility))
        / Recorded::from(volatility);
    let d2 = d1 - Recorded::from(volatility);
    let price = match option_type {
        // A caplet is a put on the underlying zero-coupon bond.
        CapletFloorletType::Caplet => {
            discounted_strike * norm_cdf(Recorded::zero() - d2)
                - discount_at_end * norm_cdf(Recorded::zero() - d1)
        }
        CapletFloorletType::Floorlet => {
            discount_at_end * norm_cdf(d1) - discounted_strike * norm_cdf(d2)
        }
    };
    Recorded::from(strike_factor) * price
}

impl OptionletInputs<'_> {
    /// Returns the discounted Hull–White payoff per unit of notional.
    pub fn hull_white_value(
        &self,
        market: &OptionletMarket,
        alpha: f64,
        sigma: f64,
    ) -> Result<Recorded> {
        let coupon = self.coupon();
        let index_day_counter = self.index_day_counter();
        let start_date = coupon.start_accrual_date();
        if coupon.fixing_date() > start_date || coupon.payment_date() < coupon.fixing_date() {
            return Err(QSError::InvalidValueErr(
                "Hull-White fixing must be on or before accrual start and payment".into(),
            ));
        }
        let time = |date| index_day_counter.year_fraction(market.today(), date);
        let time_to_fixing = time(coupon.fixing_date());
        if time_to_fixing <= 0.0 || sigma == 0.0 {
            return self.intrinsic_value(market);
        }
        let end_date = coupon.end_accrual_date();
        let (volatility, adjustment) = payment_measure_parameters(
            alpha,
            sigma,
            time_to_fixing,
            time(start_date),
            time(end_date),
            time(coupon.payment_date()),
        );
        let index_accrual_fraction =
            index_day_counter.year_fraction(start_date, coupon.end_accrual_date());
        let strike_factor = index_accrual_fraction.mul_add(self.strike(), 1.0);
        if index_accrual_fraction <= 0.0
            || strike_factor <= 0.0
            || !adjustment.is_finite()
            || adjustment <= 0.0
            || !volatility.is_finite()
            || volatility < 0.0
        {
            return Err(QSError::InvalidValueErr(
                "Invalid Hull-White accrual, bond strike or bond volatility".into(),
            ));
        }
        if volatility == 0.0 {
            return self.intrinsic_value(market);
        }
        let projection = market
            .get_discount_curve_element(market.projection_index())?
            .curve();
        let discount_at_start = projection.discount_factor(start_date)?;
        let discount_at_end = projection.discount_factor(end_date)?;
        let value = bond_option_value(
            coupon.payoff_type(),
            strike_factor,
            volatility,
            discount_at_start * adjustment,
            discount_at_end,
        ) * (self.coupon_accrual_fraction() / index_accrual_fraction);
        if market.uses_projection_for_discounting() && coupon.payment_date() == end_date {
            Ok(value)
        } else {
            Ok(market.discount_payment(coupon.payment_date(), value)? / discount_at_end)
        }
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
            &flat_market(SIMPLE_RATE, DayCounter::Actual360),
        )?;
        result
            .price()
            .ok_or_else(|| QSError::ValueNotSetErr("caplet price".into()))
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
        assert!(
            NOTIONAL_USD
                .mul_add(-caplet, price(CapletFloorletType::Caplet, 0.05)?)
                .abs()
                < 1e-6
        );
        assert!(
            NOTIONAL_USD
                .mul_add(-floorlet, price(CapletFloorletType::Floorlet, 0.03)?)
                .abs()
                < 1e-6
        );
        Ok(())
    }

    #[test]
    fn compounded_index_cannot_be_replicated_by_a_caplet_bond_option() -> crate::TestResult {
        let start = Date::new(2026, 1, 2);
        let end = Date::new(2026, 4, 2);
        let option = CapletFloorlet::new(
            "compound".into(),
            MarketIndex::CDI,
            Currency::BRL,
            start,
            start,
            end,
            end,
            CapletFloorletType::Caplet,
            Strike::Absolute(0.04),
        );
        let trade = CapletFloorletTrade::new(option, today(), 1_000_000.0, Side::LongReceive);
        let engine = ClosedFormHullWhiteCapletPricer::new(MEAN_REVERSION, SHORT_RATE_VOL);
        let error = engine
            .evaluate(
                &trade,
                &[Request::Value],
                &flat_market(SIMPLE_RATE, DayCounter::Actual360),
            )
            .err()
            .ok_or("expected an error")?;
        assert!(
            error.to_string().contains("simple interest index"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn earlier_fixing_shortens_the_option_and_reduces_the_bond_loading() -> crate::TestResult {
        let fixing = Date::new(2025, 7, 2);
        let start = Date::new(2026, 1, 2);
        let end = Date::new(2026, 4, 2);
        let option = CapletFloorlet::new(
            "early reset".into(),
            MarketIndex::TermSOFR3m,
            Currency::USD,
            fixing,
            start,
            end,
            end,
            CapletFloorletType::Caplet,
            Strike::ATM,
        );
        let trade = CapletFloorletTrade::new(option, today(), NOTIONAL_USD, Side::LongReceive);
        let engine = ClosedFormHullWhiteCapletPricer::new(MEAN_REVERSION, SHORT_RATE_VOL);
        let actual = engine
            .evaluate(
                &trade,
                &[Request::Value],
                &flat_market(SIMPLE_RATE, DayCounter::Actual360),
            )?
            .price()
            .ok_or("missing price")?;

        // At the money the gross return equals the repayment factor. The
        // option has 181 days to fixing and bonds mature 184 and 274 days later.
        let loading = |days: f64| (1.0 - (-MEAN_REVERSION * days / 360.0).exp()) / MEAN_REVERSION;
        let deviation =
            SHORT_RATE_VOL * (loading(362.0) / 2.0).sqrt() * (loading(274.0) - loading(184.0));
        let expected =
            NOTIONAL_USD * discount(start) * 2.0f64.mul_add((deviation / 2.0).norm_cdf(), -1.0);
        assert!((actual - expected).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn delayed_payment_preserves_accrual_and_adjusts_the_forward() -> crate::TestResult {
        let start = Date::new(2026, 1, 2);
        let end = Date::new(2026, 4, 2);
        let payment = Date::new(2026, 4, 7);
        let strike = 0.03;
        let price = |sigma, kind| -> crate::TestResult<f64> {
            let option = CapletFloorlet::new(
                "delayed".into(),
                MarketIndex::TermSOFR3m,
                Currency::USD,
                start,
                start,
                end,
                payment,
                kind,
                Strike::Absolute(strike),
            );
            let trade = CapletFloorletTrade::new(option, today(), NOTIONAL_USD, Side::LongReceive);
            let engine = ClosedFormHullWhiteCapletPricer::new(MEAN_REVERSION, sigma);
            Ok(engine
                .evaluate(
                    &trade,
                    &[Request::Value],
                    &flat_market(SIMPLE_RATE, DayCounter::Actual360),
                )?
                .price()
                .ok_or("missing price")?)
        };
        let gross = discount(start) / discount(end);
        let repayment = 1.0 + strike * 90.0 / 360.0;
        let pv = NOTIONAL_USD * discount(payment);
        for sigma in [0.0, 1e-8] {
            let cap = price(sigma, CapletFloorletType::Caplet)?;
            assert!(pv.mul_add(-(gross - repayment), cap).abs() < 1e-6);
        }
        // The extra bond loading over the five-day lag changes the expected gross rate.
        let loading = |days: f64| (1.0 - (-MEAN_REVERSION * days / 360.0).exp()) / MEAN_REVERSION;
        let variance = SHORT_RATE_VOL.powi(2) * loading(730.0) / 2.0;
        let adjustment = (-variance * loading(90.0) * (loading(95.0) - loading(90.0))).exp();
        let cap = price(SHORT_RATE_VOL, CapletFloorletType::Caplet)?;
        let floor = price(SHORT_RATE_VOL, CapletFloorletType::Floorlet)?;
        assert!(
            pv.mul_add(-gross.mul_add(adjustment, -repayment), cap - floor)
                .abs()
                < 1e-6
        );
        Ok(())
    }

    #[test]
    fn hw_caplet_sensitivities_bump_and_reprice() -> Result<()> {
        let engine = ClosedFormHullWhiteCapletPricer::new(MEAN_REVERSION, SHORT_RATE_VOL);
        check_curve_risk(&engine, &trade(CapletFloorletType::Caplet, 0.05), |rate| {
            flat_market(rate, DayCounter::Actual360)
        })
    }

    #[test]
    fn hw_caplet_put_call_parity() -> Result<()> {
        let strike = 0.04;
        let caplet = price(CapletFloorletType::Caplet, strike)?;
        let floorlet = price(CapletFloorletType::Floorlet, strike)?;
        let reset_discount = discount(Date::new(2026, 1, 2));
        let payment_discount = discount(Date::new(2026, 4, 2));
        let repayment = (90.0_f64 / 360.0).mul_add(strike, 1.0);
        let fra = NOTIONAL_USD * f64::mul_add(repayment, -payment_discount, reset_discount);
        assert!((caplet - floorlet - fra).abs() < 1e-6);
        Ok(())
    }
}
