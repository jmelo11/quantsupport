use crate::{
    ad::{scalar::Scalar, Recorded},
    core::{
        instrument::Instrument,
        request::LegsProvider,
        trade::{Side, Trade},
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    instruments::cashflows::leg::Leg,
    time::date::Date,
    utils::errors::Result,
    xva::makecontigentclaim::IntoContingentClaims,
};

/// A [`Swap`] represents a vanilla fixed-float interest rate swap with two legs:
/// a fixed-rate leg and a floating-rate leg.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Swap<T: Scalar> {
    identifier: String,
    legs: [Leg<T>; 2],
    forward_index: MarketIndex,
    currency: Currency,
}

impl<T> Swap<T>
where
    T: Scalar,
{
    /// Creates a new [`Swap`].
    ///
    /// `legs[0]` is the fixed leg; `legs[1]` is the floating leg.
    #[must_use]
    pub const fn new(
        identifier: String,
        fixed_leg: Leg<T>,
        floating_leg: Leg<T>,
        forward_index: MarketIndex,
        currency: Currency,
    ) -> Self {
        Self {
            identifier,
            legs: [fixed_leg, floating_leg],
            forward_index,
            currency,
        }
    }

    /// Returns a reference to the fixed leg (leg 0).
    #[must_use]
    pub const fn fixed_leg(&self) -> &Leg<T> {
        &self.legs[0]
    }

    /// Returns a reference to the floating leg (leg 1).
    #[must_use]
    pub const fn floating_leg(&self) -> &Leg<T> {
        &self.legs[1]
    }

    /// Returns the associated market index.
    #[must_use]
    pub fn forward_index(&self) -> MarketIndex {
        self.forward_index.clone()
    }

    /// Returns the currency of the swap.
    #[must_use]
    pub const fn currency(&self) -> Currency {
        self.currency
    }
}

impl<T> Instrument for Swap<T>
where
    T: Scalar,
{
    fn identifier(&self) -> String {
        self.identifier.clone()
    }
}

impl<T> LegsProvider<T> for Swap<T>
where
    T: Scalar,
{
    fn legs(&self) -> &[Leg<T>] {
        &self.legs
    }
}

/// Represents a trade of an interest rate swap.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SwapTrade<T: Scalar> {
    instrument: Swap<T>,
    trade_date: Date,
    notional: f64,
    side: Side,
}

impl<T> LegsProvider<T> for SwapTrade<T>
where
    T: Scalar,
{
    fn legs(&self) -> &[Leg<T>] {
        self.instrument.legs()
    }
}

impl<T> SwapTrade<T>
where
    T: Scalar,
{
    /// Creates a new [`SwapTrade`].
    #[must_use]
    pub const fn new(instrument: Swap<T>, trade_date: Date, notional: f64, side: Side) -> Self {
        Self {
            instrument,
            trade_date,
            notional,
            side,
        }
    }

    /// Returns the notional amount of the trade.
    #[must_use]
    pub const fn notional(&self) -> f64 {
        self.notional
    }
}

impl<T> Trade<Swap<T>> for SwapTrade<T>
where
    T: Scalar,
{
    fn instrument(&self) -> &Swap<T> {
        &self.instrument
    }

    fn trade_date(&self) -> Date {
        self.trade_date
    }

    fn side(&self) -> Side {
        self.side
    }
}

impl From<Swap<f64>> for Swap<Recorded> {
    fn from(value: Swap<f64>) -> Self {
        let [fixed_leg, floating_leg] = value.legs;
        Self::new(
            value.identifier,
            fixed_leg.into(),
            floating_leg.into(),
            value.forward_index,
            value.currency,
        )
    }
}

impl From<Swap<Recorded>> for Swap<f64> {
    fn from(value: Swap<Recorded>) -> Self {
        let [fixed_leg, floating_leg] = value.legs;
        Self::new(
            value.identifier,
            fixed_leg.into(),
            floating_leg.into(),
            value.forward_index,
            value.currency,
        )
    }
}

impl From<SwapTrade<f64>> for SwapTrade<Recorded> {
    fn from(value: SwapTrade<f64>) -> Self {
        Self::new(
            value.instrument.into(),
            value.trade_date,
            value.notional,
            value.side,
        )
    }
}

impl From<SwapTrade<Recorded>> for SwapTrade<f64> {
    fn from(value: SwapTrade<Recorded>) -> Self {
        Self::new(
            value.instrument.into(),
            value.trade_date,
            value.notional,
            value.side,
        )
    }
}

impl SwapTrade<f64> {
    /// Decomposes the swap trade into contingent claims using the
    /// instrument's own identifier as the trade id.
    ///
    /// # Errors
    /// Returns an error if claim construction fails.
    pub fn into_contingent_claims(
        &self,
    ) -> Result<Vec<crate::xva::contigentclaim::ContingentClaim>> {
        let trade_id = self.instrument().identifier();
        self.legs().into_contingent_claims(&trade_id)
    }
}

#[cfg(test)]
mod tests {
    use crate::prelude::*;

    fn swap_trade() -> Result<SwapTrade<f64>> {
        let start = Date::new(2026, 1, 15);
        let swap = MakeSwap::<f64>::default()
            .with_identifier("USD_IRS_30Y".into())
            .with_start_date(start)
            .with_maturity_date(start.advance(30, TimeUnit::Years)?)
            .with_fixed_rate(0.0378)
            .with_notional(10_000_000.0)
            .with_rate_definition(RateDefinition::new(
                DayCounter::Actual360,
                Compounding::Simple,
                Frequency::Semiannual,
            ))
            .with_currency(Currency::USD)
            .with_market_index(MarketIndex::SOFR)
            .with_side(Side::LongReceive)
            .with_fixed_leg_frequency(Frequency::Quarterly)
            .with_floating_leg_frequency(Frequency::Semiannual)
            .build()?;
        Ok(SwapTrade::new(swap, start, 10_000_000.0, Side::LongReceive))
    }

    #[test]
    fn portable_swap_retains_resolved_fixings_and_requires_both_legs() -> crate::TestResult {
        let trade = swap_trade()?;
        let first_coupon = trade
            .instrument()
            .floating_leg()
            .cashflows()
            .iter()
            .find_map(|flow| {
                if let CashflowType::FloatingRateCoupon(coupon) = flow {
                    Some(coupon)
                } else {
                    None
                }
            })
            .ok_or("Missing floating swap coupon")?;
        first_coupon.set_fixing(0.028);
        let mut saved = serde_json::to_value(&trade)?;
        let restored: SwapTrade<f64> = serde_json::from_value(saved.clone())?;
        assert!(restored.instrument().floating_leg().cashflows().iter().any(|flow|
            matches!(flow, CashflowType::FloatingRateCoupon(coupon) if coupon.fixing() == Some(0.028))
        ));
        assert_eq!(serde_json::to_value(restored)?, saved);
        saved["instrument"]["legs"] = serde_json::json!([]);
        assert!(serde_json::from_value::<SwapTrade<f64>>(saved).is_err());
        Ok(())
    }

    #[test]
    fn borrowed_swap_legs_keep_each_claim_in_contract_order() -> Result<()> {
        let trade = swap_trade()?;
        let actual = trade.into_contingent_claims()?;
        let mut expected = Vec::new();
        for leg in trade.legs() {
            expected.extend(leg.into_contingent_claims("USD_IRS_30Y")?);
        }
        assert_eq!(actual.len(), expected.len());
        assert!(!actual.is_empty());
        for (claim, original) in actual.iter().zip(expected) {
            assert_eq!(claim.trade_id(), original.trade_id());
            assert_eq!(claim.leg_id(), original.leg_id());
            assert_eq!(claim.payment_date(), original.payment_date());
            assert_eq!(claim.side(), original.side());
            assert_eq!(claim.notional(), original.notional());
            assert_eq!(
                claim.simulation_requests().len(),
                original.simulation_requests().len()
            );
            assert_eq!(
                std::mem::discriminant(claim.evaluation_strategy()),
                std::mem::discriminant(original.evaluation_strategy())
            );
        }
        Ok(())
    }
}
