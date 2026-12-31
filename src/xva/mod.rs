//! Exposure simulation and credit, debit, and funding adjustments.
//!
//! Compute exposure profiles and valuation adjustments over Monte Carlo scenarios in four steps.
//!
//! 1. **Decompose** each trade into a flat list of [`ContingentClaim`](claims::contingentclaim::ContingentClaim)s
//!    using [`IntoContingentClaims`](claims::makecontingentclaim::IntoContingentClaims) or
//!    [`MakeContingentClaim`](claims::makecontingentclaim::MakeContingentClaim).
//! 2. **Inspect** the claims with [`PreprocessorExecutor`](processors::preprocessorexecutor::PreprocessorExecutor) to
//!    collect simulation requests and assign flat-vector indices.
//! 3. **Generate** market scenarios via a [`MarketModel`](processors::marketmodel::MarketModel)
//!    implementation (e.g. LGM).
//! 4. **Evaluate** with [`ExposureEvaluator`](processors::exposureevaluator::ExposureEvaluator)
//!    for cubes, or [`evaluate_with_xva`](processors::exposureevaluator::evaluate_with_xva)
//!    for cubes, valuation adjustments and sensitivities.
//!
//! [`XVAEngine`](engine::xvaengine::XVAEngine) assembles the high-level LGM workflow and
//! calculates CVA and FVA per netting set. DVA is available through the
//! lower-level [`DVAFactory`](aggregation::credit::DVAFactory).
//!
//! Exposure profiles are pointwise path means. ENE is signed and nonpositive,
//! while CVA and DVA aggregators report loss/benefit magnitudes. FVA integrates
//! signed exposure. Returned NPV cubes precede variation margin, even when
//! adjustment calculations use collateralized exposures.

/// Computes credit, debit and funding adjustments from simulated exposures.
pub mod aggregation;
/// Decomposes trades into dated claims and evaluates their payoffs.
pub mod claims;
/// Configures and runs the XVA valuation and its market sensitivities.
pub mod engine;
/// Groups trades under collateral agreements and applies variation margin.
pub mod netting;
/// Preprocesses claims, simulates market observations and evaluates exposure paths.
pub mod processors;
