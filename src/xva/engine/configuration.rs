//! Interest-rate and FX model inputs, path sampling and exposure dates for XVA.

use serde::{Deserialize, Serialize};

use crate::{
    currencies::currency::Currency, indices::marketindex::MarketIndex,
    models::modelconfiguration::GaussianRateParameterSource, time::enums::Frequency,
};

/// LGM parameters for one rate curve in the XVA simulation.
///
/// `lambda` is measured in inverse years and controls the decay of
/// long-maturity factor loadings. `sigma` is an annualized absolute rate
/// volatility. A value of `0.01` means 100 bp per square-root year.
///
/// Parameters are either `Fixed { sigma }` or `Calibrated` against a
/// volatility surface (caplets) or cube (swaptions) constructed in the
/// pricing context. Calibrated XVA requires a grid with labelled, differentiable
/// quotes and support for an independent copy. The standard builders provide both.
/// A strike between nodes distributes risk according to interpolation weights.
/// The derivative holds curves and the calibration strike rule fixed.
///
/// FX-implied collateral curves such as `Collateral(CLP, USD)` set
/// [`Self::driver`] to reuse another curve's stochastic factor.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LGMModelConfig {
    market_index: MarketIndex,
    #[serde(default)]
    lambda: Option<f64>,
    #[serde(default)]
    parameter_source: Option<GaussianRateParameterSource>,
    #[serde(default)]
    driver: Option<MarketIndex>,
}

impl LGMModelConfig {
    /// Specifies a rate curve with its own mean reversion and volatility.
    #[must_use]
    pub const fn new(
        market_index: MarketIndex,
        lambda: f64,
        parameter_source: GaussianRateParameterSource,
    ) -> Self {
        Self {
            market_index,
            lambda: Some(lambda),
            parameter_source: Some(parameter_source),
            driver: None,
        }
    }

    /// Preserves the initial basis to a driver curve while sharing its stochastic factor.
    #[must_use]
    pub const fn driven_by(market_index: MarketIndex, driver: MarketIndex) -> Self {
        Self {
            market_index,
            lambda: None,
            parameter_source: None,
            driver: Some(driver),
        }
    }

    /// Curve or rate index represented by this model configuration.
    #[must_use]
    pub const fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }

    /// Mean-reversion speed in inverse years. Larger positive values reduce
    /// distant-maturity exposure to the current factor. Zero selects the
    /// continuous non-mean-reverting limit. Required unless [`Self::driver`]
    /// is set.
    #[must_use]
    pub const fn lambda(&self) -> Option<f64> {
        self.lambda
    }

    /// Source of the Gaussian parameters. Required unless [`Self::driver`] is
    /// set.
    #[must_use]
    pub const fn parameter_source(&self) -> Option<&GaussianRateParameterSource> {
        self.parameter_source.as_ref()
    }

    /// Rate model that drives this curve's dynamics.
    ///
    /// An FX-implied collateral curve can reuse a risk-free curve's Gaussian
    /// factor. For example, `Collateral(CLP, USD)` can use `ICP` as its driver.
    /// The driver supplies `lambda`, sigma, and the simulated state.
    ///
    /// The derived curve supplies its own initial term structure. Its discount
    /// factors combine that term structure with the driver's state, preserving
    /// the time-zero cross-currency basis. A driver configuration leaves
    /// `lambda` and `parameter_source` empty.
    ///
    /// ```json
    /// { "market_index": { "Collateral": ["CLP", "USD"] }, "driver": "ICP" }
    /// ```
    #[must_use]
    pub const fn driver(&self) -> Option<&MarketIndex> {
        self.driver.as_ref()
    }
}

/// FX model parameters for a foreign currency against the engine base currency.
///
/// The simulated spot is quoted as base-currency units per one unit of
/// `foreign_currency` and follows a flat-volatility lognormal process coupled
/// to the domestic and foreign LGM rate factors.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FXModelConfig {
    foreign_currency: Currency,
    fx_vol: f64,
    #[serde(default)]
    rho: f64,
}

impl FXModelConfig {
    /// Specifies the foreign currency, annual spot volatility and domestic rate correlation.
    #[must_use]
    pub const fn new(foreign_currency: Currency, fx_vol: f64, rho: f64) -> Self {
        Self {
            foreign_currency,
            fx_vol,
            rho,
        }
    }

    /// Foreign currency (domestic is always the engine's base currency).
    #[must_use]
    pub const fn foreign_currency(&self) -> Currency {
        self.foreign_currency
    }

    /// Annualized lognormal FX volatility as a decimal. A value of `0.12`
    /// means 12% per square-root year.
    #[must_use]
    pub const fn fx_vol(&self) -> f64 {
        self.fx_vol
    }

    /// Correlation between domestic-rate and FX-spot Brownian shocks, in
    /// `[-1, 1]`. This is used both to correlate path shocks and in the
    /// domestic-measure quanto drift.
    #[must_use]
    pub const fn rho(&self) -> f64 {
        self.rho
    }
}

/// Configuration for the XVA engine.
///
/// Contains only the simulation/model setup. Credit, funding and
/// collateral (CSA) parameters are per client and belong to each
/// [`NettingSet`](crate::xva::netting::nettingset::NettingSet) through its
/// [`CSATerms`](crate::xva::netting::csa::CSATerms).
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XVAEngineConfig {
    model_configs: Vec<LGMModelConfig>,
    #[serde(default)]
    fx_configs: Vec<FXModelConfig>,
    n_paths: usize,
    seed: u64,
    frequency: Frequency,
}

impl XVAEngineConfig {
    /// Changes the number of paths used to estimate exposures and valuation adjustments.
    #[must_use]
    pub const fn with_n_paths(mut self, n_paths: usize) -> Self {
        self.n_paths = n_paths;
        self
    }

    /// Changes the interval between consecutive exposure dates.
    #[must_use]
    pub const fn with_frequency(mut self, frequency: Frequency) -> Self {
        self.frequency = frequency;
        self
    }

    /// Selects the rate and FX models, path count, Sobol seed and exposure grid frequency.
    #[must_use]
    pub const fn new(
        model_configs: Vec<LGMModelConfig>,
        fx_configs: Vec<FXModelConfig>,
        n_paths: usize,
        seed: u64,
        frequency: Frequency,
    ) -> Self {
        Self {
            model_configs,
            fx_configs,
            n_paths,
            seed,
            frequency,
        }
    }

    /// LGM model parameters, one per rate curve.
    #[must_use]
    pub fn model_configs(&self) -> &[LGMModelConfig] {
        &self.model_configs
    }

    /// FX model parameters, one per foreign currency.
    #[must_use]
    pub fn fx_configs(&self) -> &[FXModelConfig] {
        &self.fx_configs
    }

    /// Number of Monte Carlo paths. Use an even value so every Sobol point has
    /// an antithetic partner. At least 2,048 paths are recommended for
    /// optional exposure profiles.
    #[must_use]
    pub const fn n_paths(&self) -> usize {
        self.n_paths
    }

    /// Deterministic Owen-scrambling seed for the Sobol sequence.
    #[must_use]
    pub const fn seed(&self) -> u64 {
        self.seed
    }

    /// Simulation-grid frequency (for example monthly or quarterly). Finer
    /// grids reduce time-discretization error at increased runtime and memory.
    #[must_use]
    pub const fn frequency(&self) -> Frequency {
        self.frequency
    }
}
