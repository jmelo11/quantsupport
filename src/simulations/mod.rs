//! Monte Carlo paths and market observations for valuation, exposure and balance sheet projection.
//!
//! A [`MarketModel`] supplies simulated observations. It owns the choice
//! of factors, probability measure and random draws. Consumers specify the
//! observations through [`SimulationRequest`] and receive [`SimulationResponse`]
//! values for each applicable date on a [`PathScenario`].
//!
//! # From a future transaction to a price
//!
//! 1. A [`MarketRequirements`] collects potential quote dates, maturities,
//!    and rate fixings. Many products can share a request.
//! 2. [`MarketRequirements::prepare`] resolves known fixings and deterministic
//!    curves using the opening market. The model receives the other dated
//!    discount requests, independently of future transaction sizes.
//! 3. [`PreparedScenarios`] exposes conditional discounts and visible fixings.
//!    On 1 June a desk may use the price *on 1 June* of a euro payable in
//!    December. It cannot observe the December fixing until publication.
//!
//! The scenario measure matters. A pricing-measure distribution of interest
//! income describes the model under that measure. For a planning forecast
//! choose dynamics and scenario weights consistent with the economic view
//! being tested. The schedule itself performs no change of measure.

/// Stores materialized simulation paths and their market conventions.
pub mod generatedsimulation;
pub mod marketmodel;
pub mod marketpathplan;
/// Provides the common Monte Carlo simulation interface.
pub mod simulation;
/// Builds materialized paths from a simulation configuration and market inputs.
pub mod simulationbuilder;
mod simulationrequest;

pub use marketmodel::{MarketModel, PathScenario, SimulationResponse};
pub use marketpathplan::{MarketPathPlan, PathResponseLayout};
pub use simulationrequest::SimulationRequest;

mod marketrequirements;

pub use marketrequirements::{MarketRequirements, PreparedScenarios};
