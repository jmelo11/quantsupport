//! Claim preprocessing, market simulation and exposure evaluation for XVA.
//!
//! * [`PreprocessorExecutor`](crate::xva::processors::preprocessorexecutor::PreprocessorExecutor) -- collects market-data requests from claims.
//! * [`MarketModel`](crate::xva::processors::marketmodel::MarketModel) -- trait for Monte Carlo path generation.
//! * [`ExposureEvaluator`](crate::xva::processors::exposureevaluator::ExposureEvaluator) -- computes NPV cubes,
//!   exposure profiles (EPE/ENE/EE), and optionally XVA values with sensitivities.

/// Combines compatible deterministic claims when their original trade attribution is not needed.
pub mod claimcompressionpreprocessor;
/// Defines how to prepare an individual claim before collecting simulation requests.
pub mod claimpreprocessor;
/// Evaluates claims over simulated paths and constructs exposure cubes and adjustment sensitivities.
pub mod exposureevaluator;
/// Resolves historical fixings needed by contingent claims.
pub mod fixingpreprocessor;
/// Defines the model interface and response layout consumed by exposure calculations.
pub mod marketmodel;
/// Resolves claim conventions, shares identical request blocks and assigns their response indices.
pub mod preprocessorexecutor;
