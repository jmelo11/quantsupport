//! Market and portfolio fixtures shared by the Criterion and JSON benchmark runs.

/// Swap portfolio, simulation and full exposure-cube benchmark workload.
pub mod pfe_fixture;

/// Calibrated market and configuration loading for the XVA benchmark fixture.
pub mod xva_fixture;

/// Calibrated portfolio pricing with prepared execution and current-market refreshes.
pub mod xvapricing;
