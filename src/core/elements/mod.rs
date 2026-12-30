//! Shared market objects and the order in which their pillars enter a recording.

/// Provides the curve elements stored in a pricing context.
pub mod curveelement;
/// Provides the Monte Carlo simulation elements stored in a pricing context.
pub mod montecarlosimulationelement;
/// Provides the volatility-cube elements stored in a pricing context.
pub mod volatilitycubelement;
/// Provides the volatility-surface elements stored in a pricing context.
pub mod volatilitysurfaceelement;

mod pillars;
use pillars::PillarSource;
