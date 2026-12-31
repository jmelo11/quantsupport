//! Volatility cubes indexed by option expiry, underlying tenor and smile coordinate.

/// Interpolates quoted volatilities across smiles, tenors and expiries.
pub mod interpolatedvolatilitycube;
/// Defines how to query a volatility cube and identify its calibration instruments.
pub mod volatilitycube;
/// Builds volatility cubes from market quotes.
pub mod volatilitycubebuilder;
/// Selects cube quotes and their volatility, smile and extrapolation conventions.
pub mod volatilitycubeconfiguration;
