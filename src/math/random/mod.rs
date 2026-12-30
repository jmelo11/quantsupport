//! Random sampling utilities for Monte Carlo simulation.

mod brownianbridge;
mod sobol;
pub use brownianbridge::brownian_bridge;
pub use sobol::sobol_path_normal;

mod normal;
pub use normal::{fill_std_normal, std_normal};
