use crate::{
    ad::{scalar::Scalar, Recorded},
    core::{
        collateral::Discountable,
        instrument::{AssetClass, Instrument},
        request::LegsProvider,
        trade::{Side, Trade},
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    instruments::cashflows::leg::Leg,
    rates::interestrate::InterestRate,
    time::date::Date,
};

/// A [`FixedRateDeposit`] represents a fixed-rate cash deposit with a single payment at
/// the end (capital plus interest).
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct FixedRateDeposit<T: Scalar> {
    identifier: String,
    units: f64,
    leg: Leg<T>,
    discount_index: Option<MarketIndex>,
    start_date: Date,
    maturity_date: Date,
    currency: Currency,
}

impl<T> FixedRateDeposit<T>
where
    T: Scalar,
{
    /// Creates a new [`FixedRateDeposit`].
    #[must_use]
    pub const fn new(
        identifier: String,
        units: f64,
        leg: Leg<T>,
        discount_index: Option<MarketIndex>,
        start_date: Date,
        maturity_date: Date,
        currency: Currency,
    ) -> Self {
        Self {
            identifier,
            units,
            leg,
            discount_index,
            start_date,
            maturity_date,
            currency,
        }
    }

    /// Returns the units of the deposit.
    #[must_use]
    pub const fn units(&self) -> f64 {
        self.units
    }

    /// Return the interest rate of the deposit.
    #[must_use]
    pub const fn rate(&self) -> Option<InterestRate<T>> {
        self.leg.interest_rate()
    }

    /// Returns a reference to the inner leg.
    #[must_use]
    pub const fn leg(&self) -> &Leg<T> {
        &self.leg
    }

    /// Returns the start date.
    #[must_use]
    pub const fn start_date(&self) -> Date {
        self.start_date
    }

    /// Returns the end date.
    #[must_use]
    pub const fn maturity_date(&self) -> Date {
        self.maturity_date
    }
}

impl<T> Discountable for FixedRateDeposit<T>
where
    T: Scalar,
{
    fn currency(&self) -> Currency {
        self.currency
    }

    fn asset_class(&self) -> AssetClass {
        AssetClass::FixedIncome
    }

    fn discount_index(&self) -> Option<MarketIndex> {
        self.discount_index.clone()
    }
}

impl<T> Instrument for FixedRateDeposit<T>
where
    T: Scalar,
{
    fn identifier(&self) -> String {
        self.identifier.clone()
    }
}

impl<T> LegsProvider<T> for FixedRateDeposit<T>
where
    T: Scalar,
{
    fn legs(&self) -> &[Leg<T>] {
        std::slice::from_ref(&self.leg)
    }
}

/// Represents a trade of a deposit instrument.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct FixedRateDepositTrade<T: Scalar> {
    instrument: FixedRateDeposit<T>,
    trade_date: Date,
    notional: f64,
    side: Side,
}

impl<T> LegsProvider<T> for FixedRateDepositTrade<T>
where
    T: Scalar,
{
    fn legs(&self) -> &[Leg<T>] {
        self.instrument.legs()
    }
}

impl<T> FixedRateDepositTrade<T>
where
    T: Scalar,
{
    /// Creates a new [`FixedRateDepositTrade`].
    #[must_use]
    pub const fn new(
        instrument: FixedRateDeposit<T>,
        trade_date: Date,
        notional: f64,
        side: Side,
    ) -> Self {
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

impl<T> Trade<FixedRateDeposit<T>> for FixedRateDepositTrade<T>
where
    T: Scalar,
{
    fn instrument(&self) -> &FixedRateDeposit<T> {
        &self.instrument
    }

    fn trade_date(&self) -> Date {
        self.trade_date
    }

    fn side(&self) -> Side {
        self.side
    }
}

impl From<FixedRateDeposit<f64>> for FixedRateDeposit<Recorded> {
    fn from(value: FixedRateDeposit<f64>) -> Self {
        Self::new(
            value.identifier,
            value.units,
            value.leg.into(),
            value.discount_index,
            value.start_date,
            value.maturity_date,
            value.currency,
        )
    }
}

impl From<FixedRateDeposit<Recorded>> for FixedRateDeposit<f64> {
    fn from(value: FixedRateDeposit<Recorded>) -> Self {
        Self::new(
            value.identifier,
            value.units,
            value.leg.into(),
            value.discount_index,
            value.start_date,
            value.maturity_date,
            value.currency,
        )
    }
}

impl From<FixedRateDepositTrade<f64>> for FixedRateDepositTrade<Recorded> {
    fn from(value: FixedRateDepositTrade<f64>) -> Self {
        Self::new(
            value.instrument.into(),
            value.trade_date,
            value.notional,
            value.side,
        )
    }
}

impl From<FixedRateDepositTrade<Recorded>> for FixedRateDepositTrade<f64> {
    fn from(value: FixedRateDepositTrade<Recorded>) -> Self {
        Self::new(
            value.instrument.into(),
            value.trade_date,
            value.notional,
            value.side,
        )
    }
}
