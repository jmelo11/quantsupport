use crate::{ad::scalar::Scalar, indices::marketindex::MarketIndex, time::date::Date};

type Matrix<T> = Vec<Vec<T>>;

/// Simulated values for a market index on a common date grid.
pub trait MonteCarloSimulation<T>
where
    T: Scalar,
{
    /// Returns simulated values indexed by path and date.
    fn path(&self) -> &Matrix<T>;
    /// Returns the number of paths.
    fn n_paths(&self) -> i64;
    /// Returns the simulation dates.
    fn dates(&self) -> &[Date];
    /// Returns the step length in years. `SimulationBuilder` reports the
    /// average step when calendar intervals differ.
    fn dt(&self) -> f64;
    /// Identifies the simulated asset or rate.
    fn market_index(&self) -> MarketIndex;
}
