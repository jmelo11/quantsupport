//! SABR volatility surface: one SABR smile per option expiry.

use std::{cell::RefCell, rc::Rc};

use crate::{
    ad::{scalar::InnerScalar, Recorded},
    core::{
        elements::volatilitysurfaceelement::ADVolatilitySurfaceElement,
        marketdatahandling::constructedelementstore::SharedElement, pillars::Pillars,
    },
    indices::marketindex::MarketIndex,
    math::interpolation::{bilinear::BilinearValue, extrapolation::ExtrapolationPolicy},
    time::{date::Date, period::Period},
    utils::errors::{QSError, Result},
    volatility::{
        sabrnode::SabrNode,
        smilemodel::SabrSmileConfiguration,
        volatilityindexing::{SmileType, VolatilityType},
        volatilitysurface::VolatilitySurface,
    },
};

/// Volatility surface whose smile at each expiry is a SABR smile.
///
/// Each node holds an ATM volatility, `ρ` and `ν`; `β` and the shift are
/// shared by the surface. A query at expiry `T` interpolates the three node
/// inputs linearly in `T` (with the configured extrapolation policy), implies
/// `α` from the interpolated ATM volatility at the supplied forward, and
/// evaluates the Hagan smile at the requested absolute strike. Expiry times
/// use `Period::period_in_year`; date expiries use calendar days / 365.
///
/// The surface needs a forward to evaluate any strike, so it answers only
/// [`VolatilitySurface::volatility_with_forward`]. Its risk pillars are the
/// ATM volatility, `ρ` and `ν` quotes of every node.
#[derive(Clone)]
pub struct SabrVolatilitySurface<T: InnerScalar> {
    reference_date: Date,
    market_index: MarketIndex,
    volatility_type: VolatilityType,
    configuration: SabrSmileConfiguration,
    nodes: Vec<(Period, SabrNode<T>)>,
    labels: Option<Vec<String>>,
    calibration_instrument_ids: Option<Vec<String>>,
    extrapolation_policy: ExtrapolationPolicy,
}

impl<T: InnerScalar> SabrVolatilitySurface<T> {
    /// Creates a SABR surface from nodes ordered by increasing expiry.
    ///
    /// # Errors
    /// Returns an error for an empty node list, non-increasing positive
    /// expiries, or an invalid SABR configuration.
    pub fn new(
        reference_date: Date,
        market_index: MarketIndex,
        volatility_type: VolatilityType,
        configuration: SabrSmileConfiguration,
        nodes: Vec<(Period, SabrNode<T>)>,
    ) -> Result<Self> {
        configuration.validate()?;
        if nodes.is_empty() {
            return Err(QSError::InvalidValueErr(format!(
                "SABR volatility surface for {market_index} requires at least one node"
            )));
        }
        let mut previous = 0.0;
        for (expiry, _) in &nodes {
            let years = expiry.period_in_year();
            if years <= previous {
                return Err(QSError::InvalidValueErr(format!(
                    "SABR surface expiries for {market_index} must be positive and increasing"
                )));
            }
            previous = years;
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
                "SABR surface for {} needs three labels per node",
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

    /// Returns the nodes as `(expiry, inputs)` pairs.
    #[must_use]
    pub fn nodes(&self) -> &[(Period, SabrNode<T>)] {
        &self.nodes
    }
}

impl<T: InnerScalar + BilinearValue> VolatilitySurface<T> for SabrVolatilitySurface<T> {
    fn volatility_from_period(&self, _expiry: Period, _key: f64) -> Result<T> {
        Err(QSError::InvalidValueErr(format!(
            "SABR volatility surface for {} evaluates strikes against a forward; query it with volatility_with_forward",
            self.market_index
        )))
    }

    fn volatility_with_forward_from_period(
        &self,
        expiry: Period,
        key: f64,
        forward: T,
    ) -> Result<T> {
        let time = expiry.period_in_year();
        let points: Vec<_> = self
            .nodes
            .iter()
            .map(|(node_expiry, node)| (node_expiry.period_in_year(), 0.0, *node))
            .collect();
        let node = SabrNode::interpolate(&points, time, 0.0, self.extrapolation_policy)
            .ok_or_else(|| {
                QSError::InterpolationErr(format!(
                    "Could not interpolate SABR parameters for expiry {expiry} on {}",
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
                "evaluating SABR volatility on {} at expiry {expiry} and strike {key}",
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

impl Pillars<Recorded> for SabrVolatilitySurface<Recorded> {
    fn pillars(&self) -> Option<Vec<(String, &Recorded)>> {
        self.labels.as_ref().map(|labels| {
            labels
                .iter()
                .cloned()
                .zip(self.nodes.iter().flat_map(|(_, node)| node.values()))
                .collect()
        })
    }

    fn pillar_labels(&self) -> Option<Vec<String>> {
        self.labels.clone()
    }

    fn register_pillars(&mut self) {
        for (_, node) in &mut self.nodes {
            for value in node.values_mut() {
                value.register_input();
            }
        }
    }
}

impl ADVolatilitySurfaceElement for SabrVolatilitySurface<Recorded> {
    fn clone_surface(&self) -> Result<SharedElement<dyn ADVolatilitySurfaceElement>> {
        let mut market = self.clone();
        for (_, node) in &mut market.nodes {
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
        ad::scalar::Scalar,
        indices::marketindex::MarketIndex,
        math::interpolation::extrapolation::ExtrapolationPolicy,
        time::{date::Date, enums::TimeUnit, period::Period},
        utils::errors::Result,
        volatility::{
            sabr::SabrShape, sabrnode::SabrNode, smilemodel::SabrSmileConfiguration,
            volatilityindexing::VolatilityType, volatilitysurface::VolatilitySurface,
        },
    };

    use super::SabrVolatilitySurface;

    fn surface() -> Result<SabrVolatilitySurface<f64>> {
        SabrVolatilitySurface::new(
            Date::new(2025, 1, 2),
            MarketIndex::SOFR,
            VolatilityType::Normal,
            SabrSmileConfiguration::new(0.0)?,
            vec![
                (
                    Period::new(1, TimeUnit::Years),
                    SabrNode::new(0.008, -0.2, 0.4),
                ),
                (
                    Period::new(3, TimeUnit::Years),
                    SabrNode::new(0.010, 0.0, 0.2),
                ),
            ],
        )
    }

    #[test]
    fn evaluates_interpolated_node_against_the_forward() -> Result<()> {
        let surface = surface()?;
        let expiry = Period::new(2, TimeUnit::Years);
        // Midway between nodes: ATM 0.009, ρ −0.1, ν 0.3.
        let shape = SabrShape::new(0.0, -0.1, 0.3)?;
        for (forward, strike) in [(0.03, 0.03), (0.03, 0.045), (-0.002, 0.004)] {
            let alpha = shape.alpha_from_atm(0.009, forward, 2.0, &VolatilityType::Normal)?;
            let expected = shape.with_alpha(alpha)?.implied_volatility(
                forward,
                strike,
                2.0,
                &VolatilityType::Normal,
            )?;
            let actual = surface.volatility_with_forward_from_period(expiry, strike, forward)?;
            assert!((actual - expected).abs() < 1e-15, "{actual} != {expected}");
        }
        assert!(surface.volatility_from_period(expiry, 0.03).is_err());
        Ok(())
    }

    #[test]
    fn applies_extrapolation_policy_to_expiries() -> Result<()> {
        let surface = surface()?;
        let beyond = Period::new(5, TimeUnit::Years);
        assert!(surface
            .volatility_with_forward_from_period(beyond, 0.03, 0.03)
            .is_err());
        let flat = surface.with_extrapolation_policy(ExtrapolationPolicy::Flat);
        let atm = flat.volatility_with_forward_from_period(beyond, 0.03, 0.03)?;
        assert!((atm.value() - 0.010).abs() < 1e-15);
        Ok(())
    }
}
