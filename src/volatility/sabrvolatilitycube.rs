//! SABR volatility cube: one SABR smile per option expiry and underlying tenor.

use std::{cell::RefCell, collections::HashSet, rc::Rc};

use crate::{
    ad::{scalar::InnerScalar, Recorded},
    core::{
        elements::volatilitycubelement::ADVolatilityCubeElement,
        marketdatahandling::constructedelementstore::SharedElement, pillars::Pillars,
    },
    indices::marketindex::MarketIndex,
    math::interpolation::{bilinear::BilinearValue, extrapolation::ExtrapolationPolicy},
    time::{date::Date, period::Period},
    utils::errors::{QSError, Result},
    volatility::{
        sabrnode::SabrNode,
        smilemodel::SabrSmileConfiguration,
        volatilitycube::VolatilityCube,
        volatilityindexing::{F64Key, SmileType, VolatilityType},
    },
};

/// Volatility cube whose smile at each expiry and tenor is a SABR smile.
///
/// Each node holds an ATM volatility, `ρ` and `ν`; `β` and the shift are
/// shared by the cube. A query interpolates the three node inputs bilinearly
/// in expiry and tenor (with the configured extrapolation policy), implies
/// `α` from the interpolated ATM volatility at the supplied forward swap
/// rate, and evaluates the Hagan smile at the requested absolute strike.
/// Expiry and tenor times use `Period::period_in_year`; date expiries use
/// calendar days / 365. Each expiry may carry a different set of tenors.
///
/// The cube needs a forward to evaluate any strike, so it answers only
/// [`VolatilityCube::volatility_with_forward`]. Its risk pillars are the ATM
/// volatility, `ρ` and `ν` quotes of every node.
#[derive(Clone)]
pub struct SabrVolatilityCube<T: InnerScalar> {
    reference_date: Date,
    market_index: MarketIndex,
    volatility_type: VolatilityType,
    configuration: SabrSmileConfiguration,
    nodes: Vec<(Period, Period, SabrNode<T>)>,
    labels: Option<Vec<String>>,
    calibration_instrument_ids: Option<Vec<String>>,
    extrapolation_policy: ExtrapolationPolicy,
}

impl<T: InnerScalar> SabrVolatilityCube<T> {
    /// Creates a SABR cube from `(expiry, tenor, inputs)` nodes.
    ///
    /// # Errors
    /// Returns an error for an empty node list, non-positive or duplicate
    /// coordinates, or an invalid SABR configuration.
    pub fn new(
        reference_date: Date,
        market_index: MarketIndex,
        volatility_type: VolatilityType,
        configuration: SabrSmileConfiguration,
        nodes: Vec<(Period, Period, SabrNode<T>)>,
    ) -> Result<Self> {
        configuration.validate()?;
        if nodes.is_empty() {
            return Err(QSError::InvalidValueErr(format!(
                "SABR volatility cube for {market_index} requires at least one node"
            )));
        }
        let mut coordinates = HashSet::new();
        for (expiry, tenor, _) in &nodes {
            let (expiry, tenor) = (expiry.period_in_year(), tenor.period_in_year());
            if expiry <= 0.0
                || tenor <= 0.0
                || !coordinates.insert((F64Key::new(expiry), F64Key::new(tenor)))
            {
                return Err(QSError::InvalidValueErr(format!(
                    "SABR cube nodes for {market_index} need positive, distinct expiry-tenor coordinates"
                )));
            }
        }
        Ok(Self {
            reference_date,
            market_index,
            volatility_type,
            configuration,
            nodes,
            labels: None,
            calibration_instrument_ids: None,
            extrapolation_policy: ExtrapolationPolicy::Reject,
        })
    }

    /// Sets the policy for expiries outside the node range.
    #[must_use]
    pub const fn with_extrapolation_policy(mut self, policy: ExtrapolationPolicy) -> Self {
        self.extrapolation_policy = policy;
        self
    }

    /// Attaches the sensitivity labels: ATM volatility, `ρ` and `ν` per node.
    ///
    /// # Errors
    /// Returns an error unless there are three labels per node.
    pub fn with_labels(mut self, labels: &[String]) -> Result<Self> {
        if labels.len() != 3 * self.nodes.len() {
            return Err(QSError::InvalidValueErr(format!(
                "SABR cube for {} needs three labels per node",
                self.market_index
            )));
        }
        self.labels = Some(labels.to_owned());
        Ok(self)
    }

    /// Attaches source option identifiers, normally the ATM quotes.
    #[must_use]
    pub fn with_calibration_instrument_ids(mut self, identifiers: &[String]) -> Self {
        self.calibration_instrument_ids = Some(identifiers.to_owned());
        self
    }

    /// Returns the shared SABR configuration (`β` and shift).
    #[must_use]
    pub const fn configuration(&self) -> &SabrSmileConfiguration {
        &self.configuration
    }

    /// Returns the nodes as `(expiry, tenor, inputs)` triples.
    #[must_use]
    pub fn nodes(&self) -> &[(Period, Period, SabrNode<T>)] {
        &self.nodes
    }
}

impl<T: InnerScalar + BilinearValue> VolatilityCube<T> for SabrVolatilityCube<T> {
    fn volatility_from_period(&self, _expiry: Period, _maturity: Period, _key: f64) -> Result<T> {
        Err(QSError::InvalidValueErr(format!(
            "SABR volatility cube for {} evaluates strikes against a forward; query it with volatility_with_forward",
            self.market_index
        )))
    }

    fn volatility_with_forward_from_period(
        &self,
        expiry: Period,
        maturity: Period,
        key: f64,
        forward: T,
    ) -> Result<T> {
        let time = expiry.period_in_year();
        let points: Vec<_> = self
            .nodes
            .iter()
            .map(|(node_expiry, node_tenor, node)| {
                (
                    node_expiry.period_in_year(),
                    node_tenor.period_in_year(),
                    *node,
                )
            })
            .collect();
        let node = SabrNode::interpolate(
            &points,
            time,
            maturity.period_in_year(),
            self.extrapolation_policy,
        )
        .ok_or_else(|| {
            QSError::InterpolationErr(format!(
                "Could not interpolate SABR parameters for expiry {expiry} and tenor {maturity} on {}",
                self.market_index
            ))
        })?;
        node.volatility(
            &self.configuration,
            forward,
            key,
            time.max(0.0),
            &self.volatility_type,
        )
        .map_err(|error| {
            error.context(format!(
                "evaluating SABR volatility on {} at expiry {expiry}, tenor {maturity} and strike {key}",
                self.market_index
            ))
        })
    }

    fn volatility_shift(&self) -> f64 {
        self.configuration.shift()
    }

    fn volatility_type(&self) -> VolatilityType {
        self.volatility_type.clone()
    }

    fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }

    fn reference_date(&self) -> Date {
        self.reference_date
    }

    fn smile_type(&self) -> SmileType {
        SmileType::Strike
    }

    fn calibration_instrument_ids(&self) -> Option<Vec<String>> {
        self.calibration_instrument_ids.clone()
    }
}

impl Pillars<Recorded> for SabrVolatilityCube<Recorded> {
    fn pillars(&self) -> Option<Vec<(String, &Recorded)>> {
        self.labels.as_ref().map(|labels| {
            labels
                .iter()
                .cloned()
                .zip(self.nodes.iter().flat_map(|(_, _, node)| node.values()))
                .collect()
        })
    }

    fn pillar_labels(&self) -> Option<Vec<String>> {
        self.labels.clone()
    }

    fn register_pillars(&mut self) {
        for (_, _, node) in &mut self.nodes {
            for value in node.values_mut() {
                value.register_input();
            }
        }
    }
}

impl ADVolatilityCubeElement for SabrVolatilityCube<Recorded> {
    fn clone_cube(&self) -> Result<SharedElement<dyn ADVolatilityCubeElement>> {
        let mut market = self.clone();
        for (_, _, node) in &mut market.nodes {
            for value in node.values_mut() {
                *value = Recorded::constant(value.value());
            }
        }
        Ok(Rc::new(RefCell::new(market)))
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        indices::marketindex::MarketIndex,
        time::{date::Date, enums::TimeUnit, period::Period},
        utils::errors::Result,
        volatility::{
            sabr::SabrShape, sabrnode::SabrNode, smilemodel::SabrSmileConfiguration,
            volatilitycube::VolatilityCube, volatilityindexing::VolatilityType,
        },
    };

    use super::SabrVolatilityCube;

    #[test]
    fn interpolates_node_inputs_in_expiry_and_tenor() -> Result<()> {
        let years = |n| Period::new(n, TimeUnit::Years);
        let cube = SabrVolatilityCube::new(
            Date::new(2025, 1, 2),
            MarketIndex::SOFR,
            VolatilityType::Black,
            SabrSmileConfiguration::new(0.5)?.with_shift(0.01)?,
            vec![
                (years(1), years(2), SabrNode::new(0.20, -0.3, 0.5)),
                (years(1), years(10), SabrNode::new(0.18, -0.1, 0.3)),
                (years(5), years(2), SabrNode::new(0.24, -0.3, 0.5)),
                (years(5), years(10), SabrNode::new(0.22, -0.1, 0.3)),
            ],
        )?;
        // Centre of the grid: ATM 0.21, ρ −0.2, ν 0.4.
        let shape = SabrShape::new(0.5, -0.2, 0.4)?.with_shift(0.01)?;
        let alpha = shape.alpha_from_atm(0.21, 0.025, 3.0, &VolatilityType::Black)?;
        let expected = shape.with_alpha(alpha)?.implied_volatility(
            0.025,
            0.04,
            3.0,
            &VolatilityType::Black,
        )?;
        let actual = cube.volatility_with_forward_from_period(years(3), years(6), 0.04, 0.025)?;
        assert!((actual - expected).abs() < 1e-15);
        assert!((cube.volatility_shift() - 0.01).abs() < 1e-15);
        assert!(cube
            .volatility_from_period(years(3), years(6), 0.04)
            .is_err());
        Ok(())
    }

    #[test]
    fn rejects_duplicate_coordinates() -> Result<()> {
        let node = SabrNode::new(0.2, 0.0, 0.3);
        let duplicate = SabrVolatilityCube::new(
            Date::new(2025, 1, 2),
            MarketIndex::SOFR,
            VolatilityType::Black,
            SabrSmileConfiguration::new(1.0)?,
            vec![
                (
                    Period::new(1, TimeUnit::Years),
                    Period::new(5, TimeUnit::Years),
                    node,
                ),
                (
                    Period::new(12, TimeUnit::Months),
                    Period::new(60, TimeUnit::Months),
                    node,
                ),
            ],
        );
        assert!(duplicate.is_err());
        Ok(())
    }
}
