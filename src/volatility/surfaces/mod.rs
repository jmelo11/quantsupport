//! Volatility surfaces indexed by option expiry and smile coordinate.

/// Interpolates quoted volatilities across expiries and smile coordinates.
pub mod interpolatedvolatilitysurface;
/// Queries a stored FX surface in either currency-pair direction.
pub mod orientedfxvolsurface;
/// Defines how to query a volatility surface and its market conventions.
pub mod volatilitysurface;
/// Builds volatility surfaces from market quotes.
pub mod volatilitysurfacebuilder;
/// Specifies the quote identifiers and conventions for a surface.
pub mod volatilitysurfaceconfiguration;
