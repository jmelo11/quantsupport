//! SABR inputs at one node of a volatility market and their interpolation.
//!
//! A node stores the quoted ATM volatility, `ρ` and `ν`. Evaluating a strike
//! implies `α` from the ATM volatility at the caller's forward, so the node
//! reproduces its ATM quote for every forward.

use crate::{
    ad::scalar::InnerScalar,
    math::interpolation::{
        bilinear::{BilinearInterpolator, BilinearPoint, BilinearValue},
        extrapolation::ExtrapolationPolicy,
    },
    utils::errors::Result,
    volatility::{
        sabr::SabrShape, smilemodel::SabrSmileConfiguration, volatilityindexing::VolatilityType,
    },
};

/// Quoted SABR inputs at one expiry (surface) or expiry-tenor pair (cube).
#[derive(Clone, Copy, Debug)]
pub struct SabrNode<T: InnerScalar> {
    atm_volatility: T,
    rho: T,
    nu: T,
}

impl<T: InnerScalar> SabrNode<T> {
    /// Creates a node from its ATM volatility, `ρ` and `ν`.
    ///
    /// The ATM volatility uses the market's volatility type. Values are
    /// validated when the node is evaluated.
    #[must_use]
    pub const fn new(atm_volatility: T, rho: T, nu: T) -> Self {
        Self {
            atm_volatility,
            rho,
            nu,
        }
    }

    /// Returns the quoted ATM volatility.
    #[must_use]
    pub const fn atm_volatility(&self) -> T {
        self.atm_volatility
    }

    /// Returns the forward-volatility correlation `ρ`.
    #[must_use]
    pub const fn rho(&self) -> T {
        self.rho
    }

    /// Returns the volatility of volatility `ν`.
    #[must_use]
    pub const fn nu(&self) -> T {
        self.nu
    }

    /// Returns the node inputs in pillar order: ATM volatility, `ρ`, `ν`.
    #[must_use]
    pub const fn values(&self) -> [&T; 3] {
        [&self.atm_volatility, &self.rho, &self.nu]
    }

    /// Returns mutable node inputs in pillar order: ATM volatility, `ρ`, `ν`.
    pub const fn values_mut(&mut self) -> [&mut T; 3] {
        [&mut self.atm_volatility, &mut self.rho, &mut self.nu]
    }

    /// Returns the SABR implied volatility at `strike` for `expiry` years.
    ///
    /// # Errors
    /// Returns an error for invalid parameters, an ATM volatility that no
    /// positive `α` reproduces, or inputs outside the SABR domain.
    pub fn volatility(
        &self,
        configuration: &SabrSmileConfiguration,
        forward: T,
        strike: f64,
        expiry: f64,
        volatility_type: &VolatilityType,
    ) -> Result<T> {
        let shape = SabrShape::new(configuration.beta(), self.rho, self.nu)?
            .with_shift(configuration.shift())?;
        let alpha = shape.alpha_from_atm(self.atm_volatility, forward, expiry, volatility_type)?;
        shape
            .with_alpha(alpha)?
            .implied_volatility(forward, strike, expiry, volatility_type)
    }
}

impl<T: InnerScalar + BilinearValue> SabrNode<T> {
    /// Interpolates each input linearly across nodes placed at `(x, y)`.
    ///
    /// Surfaces place their nodes at `(expiry, 0)`; cubes at `(expiry, tenor)`.
    /// Returns `None` for an empty or invalid grid, or for a query outside
    /// the grid under [`ExtrapolationPolicy::Reject`].
    #[must_use]
    pub fn interpolate(
        nodes: &[(f64, f64, Self)],
        x: f64,
        y: f64,
        policy: ExtrapolationPolicy,
    ) -> Option<Self> {
        let component = |select: fn(&Self) -> T| {
            let points = nodes
                .iter()
                .map(|(x, y, node)| BilinearPoint {
                    x: *x,
                    y: *y,
                    value: select(node),
                })
                .collect();
            BilinearInterpolator::interpolate_with_extrapolation(x, y, points, policy)
        };
        Some(Self::new(
            component(Self::atm_volatility)?,
            component(Self::rho)?,
            component(Self::nu)?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        math::interpolation::extrapolation::ExtrapolationPolicy,
        utils::errors::{QSError, Result},
        volatility::{smilemodel::SabrSmileConfiguration, volatilityindexing::VolatilityType},
    };

    use super::SabrNode;

    #[test]
    fn node_reproduces_its_atm_quote_for_any_forward() -> Result<()> {
        let node = SabrNode::new(0.0085, -0.2, 0.4);
        let configuration = SabrSmileConfiguration::new(0.0)?;
        for forward in [-0.005, 0.01, 0.04] {
            let atm = node.volatility(
                &configuration,
                forward,
                forward,
                2.0,
                &VolatilityType::Normal,
            )?;
            assert!((atm - 0.0085).abs() < 1e-15);
        }
        Ok(())
    }

    #[test]
    fn interpolation_is_linear_per_input_and_respects_policy() -> Result<()> {
        let nodes = [
            (1.0, 0.0, SabrNode::new(0.01, -0.2, 0.4)),
            (2.0, 0.0, SabrNode::new(0.02, 0.2, 0.6)),
        ];
        let middle = SabrNode::interpolate(&nodes, 1.25, 0.0, ExtrapolationPolicy::Reject)
            .ok_or_else(|| QSError::InterpolationErr("interior query".into()))?;
        assert!((middle.atm_volatility() - 0.0125).abs() < 1e-15);
        assert!((middle.rho() + 0.1).abs() < 1e-15);
        assert!((middle.nu() - 0.45).abs() < 1e-15);
        assert!(SabrNode::interpolate(&nodes, 3.0, 0.0, ExtrapolationPolicy::Reject).is_none());
        let flat = SabrNode::interpolate(&nodes, 3.0, 0.0, ExtrapolationPolicy::Flat)
            .ok_or_else(|| QSError::InterpolationErr("flat extrapolation".into()))?;
        assert!((flat.rho() - 0.2).abs() < 1e-15);
        Ok(())
    }
}
