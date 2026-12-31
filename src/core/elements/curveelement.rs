use std::cell::{Ref, RefCell, RefMut};

use crate::{
    ad::recorded::Recorded,
    core::{
        marketdatahandling::constructedelementstore::SharedElement,
        pillars::{PillarSource, Pillars},
    },
    indices::marketindex::MarketIndex,
    math::interpolation::interpolator::Interpolator,
    rates::{
        compounding::Compounding,
        yieldtermstructure::{
            discounttermstructure::DiscountTermStructure,
            interestratestermstructure::InterestRatesTermStructure,
        },
    },
    time::{date::Date, daycounter::DayCounter, enums::Frequency},
    utils::errors::{QSError, Result},
};

/// Trait representing a curve element that can be used in automatic
/// differentiation contexts. It combines the properties of an interest rates
/// term structure and pillars, and allows for cloning.
pub trait ADCurveElement:
    InterestRatesTermStructure<Recorded> + Pillars<Recorded> + Send + Sync
{
    /// Copies a curve with independent numeric pillars and detached AD nodes.
    /// Immutable calibration metadata may be shared between copies.
    ///
    /// # Errors
    /// Returns an error when the concrete curve does not support owned copies.
    fn clone_curve(&self) -> Result<Box<dyn ADCurveElement>> {
        Err(QSError::InvalidValueErr(
            "This curve does not support owned composition".into(),
        ))
    }

    /// Returns the IFT sensitivity matrix if available.
    fn ift_sensitivities(&self) -> Option<&[Vec<f64>]> {
        None
    }
}

impl InterestRatesTermStructure<Recorded> for Box<dyn ADCurveElement> {
    fn reference_date(&self) -> Date {
        self.as_ref().reference_date()
    }
    /// Returns the discount factor at a date under the curve conventions.
    fn discount_factor(&self, date: Date) -> Result<Recorded> {
        self.as_ref().discount_factor(date)
    }
    fn forward_rate(
        &self,
        start: Date,
        end: Date,
        comp: Compounding,
        freq: Frequency,
    ) -> Result<Recorded> {
        self.as_ref().forward_rate(start, end, comp, freq)
    }
    /// Returns the curve nodes in their interpolation order.
    fn nodes(&self) -> Option<Vec<(Date, Recorded)>> {
        self.as_ref().nodes()
    }
    fn day_counter(&self) -> Option<DayCounter> {
        self.as_ref().day_counter()
    }
    /// Returns the discount factor for a day-count year fraction.
    fn discount_factor_from_time(&self, time: f64) -> Result<Recorded> {
        self.as_ref().discount_factor_from_time(time)
    }
    /// Returns the forward rate between two day-count year fractions.
    fn forward_rate_from_time(&self, start: f64, end: f64) -> Result<Recorded> {
        self.as_ref().forward_rate_from_time(start, end)
    }
}

impl Pillars<Recorded> for Box<dyn ADCurveElement> {
    /// Returns the labelled inputs used to report market sensitivities.
    fn pillars(&self) -> Option<Vec<(String, &Recorded)>> {
        self.as_ref().pillars()
    }
    fn pillar_labels(&self) -> Option<Vec<String>> {
        self.as_ref().pillar_labels()
    }
    /// Registers current labelled market pillars as independent compiler inputs.
    fn register_pillars(&mut self) {
        self.as_mut().register_pillars();
    }
}

impl ADCurveElement for Box<dyn ADCurveElement> {
    fn clone_curve(&self) -> Result<Box<dyn ADCurveElement>> {
        self.as_ref().clone_curve()
    }
    fn ift_sensitivities(&self) -> Option<&[Vec<f64>]> {
        self.as_ref().ift_sensitivities()
    }
}

/// Market-index key and shared, AD-enabled discount or forwarding curve.
///
/// Cloning the element shares the same interior-mutable curve.
#[derive(Clone)]
pub struct DiscountCurveElement {
    market_index: MarketIndex,
    curve: SharedElement<dyn ADCurveElement>,
}

impl DiscountCurveElement {
    /// Associates a market index with a shared curve.
    #[must_use]
    pub const fn new(market_index: MarketIndex, curve: SharedElement<dyn ADCurveElement>) -> Self {
        Self {
            market_index,
            curve,
        }
    }

    /// Returns the market index associated with the discount curve element.
    #[must_use]
    pub const fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }

    /// Returns a reference to the curve associated with the discount curve element.
    /// Drop this guard before pricing. Registration needs exclusive access to
    /// the shared pillars, including when a cloned element supplies the curve.
    #[must_use]
    pub fn curve(&self) -> Ref<'_, dyn ADCurveElement> {
        self.curve.borrow()
    }

    /// Extracts a plain `f64` discount term structure from the AD-enabled
    /// curve nodes. Useful for feeding models and simulations that operate on
    /// `f64` (e.g. Hull-White calibration and Monte Carlo path generation).
    ///
    /// The result uses the supplied day counter, log-linear discount-factor
    /// interpolation, and enabled extrapolation, regardless of the source
    /// curve's interpolation policy. Derivative connections are not retained.
    ///
    /// # Errors
    /// Returns an error if the curve exposes no nodes or if the term
    /// structure cannot be constructed.
    pub fn to_f64_term_structure(
        &self,
        day_counter: DayCounter,
    ) -> Result<DiscountTermStructure<f64>> {
        let curve = self.curve();
        let nodes = curve
            .nodes()
            .ok_or_else(|| QSError::InvalidValueErr("Curve has no nodes".into()))?;
        let (dates, dfs): (Vec<_>, Vec<f64>) =
            nodes.into_iter().map(|(d, df)| (d, df.value())).unzip();
        DiscountTermStructure::<f64>::new(dates, dfs, day_counter, Interpolator::LogLinear, true)
    }

    /// Returns a mutable reference to the curve associated with the discount curve element.
    #[must_use]
    pub fn curve_mut(&mut self) -> RefMut<'_, dyn ADCurveElement> {
        self.curve.borrow_mut()
    }
}

impl PillarSource for DiscountCurveElement {
    fn pillar_source(&self) -> (&MarketIndex, &'static str, &RefCell<dyn Pillars<Recorded>>) {
        (&self.market_index, "discount curve", self.curve.as_ref())
    }
}

/// Market-index key and shared dividend-discount curve.
#[derive(Clone)]
pub struct DividendCurveElement {
    market_index: MarketIndex,
    curve: SharedElement<dyn ADCurveElement>,
}

impl DividendCurveElement {
    /// Associates a market index with a shared dividend curve.
    #[must_use]
    pub const fn new(market_index: MarketIndex, curve: SharedElement<dyn ADCurveElement>) -> Self {
        Self {
            market_index,
            curve,
        }
    }

    /// Returns the market index associated with the dividend curve element.
    #[must_use]
    pub const fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }

    /// Returns a reference to the curve associated with the dividend curve element.
    /// Drop this guard before pricing. Registration needs exclusive access to
    /// the shared pillars, including when a cloned element supplies the curve.
    #[must_use]
    pub fn curve(&self) -> Ref<'_, dyn ADCurveElement> {
        self.curve.borrow()
    }

    /// Returns a mutable reference to the curve associated with the dividend curve element.
    #[must_use]
    pub fn curve_mut(&mut self) -> RefMut<'_, dyn ADCurveElement> {
        self.curve.borrow_mut()
    }
}

impl PillarSource for DividendCurveElement {
    fn pillar_source(&self) -> (&MarketIndex, &'static str, &RefCell<dyn Pillars<Recorded>>) {
        (&self.market_index, "dividend curve", self.curve.as_ref())
    }
}

/// Struct representing a credit (survival) curve element.
///
/// Survival probabilities are exposed through the standard term-structure
/// interface: `discount_factor(d)` returns the survival probability `S(d)`.
#[derive(Clone)]
pub struct CreditCurveElement {
    market_index: MarketIndex,
    recovery: f64,
    curve: SharedElement<dyn ADCurveElement>,
}

impl CreditCurveElement {
    /// Creates a new [`CreditCurveElement`] with the specified market index,
    /// recovery rate, and survival curve.
    #[must_use]
    pub const fn new(
        market_index: MarketIndex,
        recovery: f64,
        curve: SharedElement<dyn ADCurveElement>,
    ) -> Self {
        Self {
            market_index,
            recovery,
            curve,
        }
    }

    /// Returns the market index associated with the credit curve element.
    #[must_use]
    pub const fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }

    /// Returns the recovery rate assumed when the curve was bootstrapped.
    #[must_use]
    pub const fn recovery(&self) -> f64 {
        self.recovery
    }

    /// Returns a reference to the survival curve.
    /// Drop this guard before pricing. Registration needs exclusive access to
    /// the shared pillars, including when a cloned element supplies the curve.
    #[must_use]
    pub fn curve(&self) -> Ref<'_, dyn ADCurveElement> {
        self.curve.borrow()
    }

    /// Returns a mutable reference to the survival curve.
    #[must_use]
    pub fn curve_mut(&mut self) -> RefMut<'_, dyn ADCurveElement> {
        self.curve.borrow_mut()
    }
}

impl PillarSource for CreditCurveElement {
    fn pillar_source(&self) -> (&MarketIndex, &'static str, &RefCell<dyn Pillars<Recorded>>) {
        (&self.market_index, "credit curve", self.curve.as_ref())
    }
}
