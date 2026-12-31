//! Pathwise valuation adjustments and their sensitivity inputs.
//!
//! Each [estimator](crate::xva::aggregation::aggregator::XVAAggregator) divides the
//! contribution of one path by the total path count.
//! Sum these contributions across paths to obtain the adjustment.

use super::aggregationplan::AggregationPlan;
use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    time::date::Date,
    utils::errors::Result,
};

/// Aggregates dated NPVs from one path into one normalized adjustment contribution.
///
/// Construct the aggregator before `Recording::checkpoint` so its credit
/// and funding inputs remain available to every path.
pub trait XVAAggregator<T: Scalar>: Send + Sync {
    /// Prepares bucket coefficients for native aggregation, when supported.
    /// The default keeps custom aggregators explicitly unsupported by compiled execution.
    fn compiled_plan(&self, _dates: &[Date]) -> Option<AggregationPlan<T>> {
        None
    }

    /// Human-readable name for this measure (e.g. `"CVA"`, `"DVA"`).
    fn name(&self) -> &'static str;

    /// Combines dated NPVs into one contribution for the implementing measure.
    ///
    /// `npvs[d]` is the portfolio NPV at `dates[d]`.
    /// The returned `T` is the root for `differentiate_accumulating()`.
    fn aggregate_path(&self, npvs: &[T], dates: &[Date]) -> T;
}

/// A path aggregator and the inputs used to report its sensitivities.
pub struct AggregatorBundle {
    /// Evaluates each path using the same model inputs.
    aggregator: Box<dyn XVAAggregator<Recorded>>,
    /// Labelled inputs whose derivatives accumulate across the worker's paths.
    leaves: Vec<(String, Recorded)>,
}

impl AggregatorBundle {
    /// Associates the path estimator with the labelled inputs on its recording.
    #[must_use]
    pub const fn new(
        aggregator: Box<dyn XVAAggregator<Recorded>>,
        leaves: Vec<(String, Recorded)>,
    ) -> Self {
        Self { aggregator, leaves }
    }

    /// Returns the estimator shared by all paths on this recording.
    #[must_use]
    pub fn aggregator(&self) -> &dyn XVAAggregator<Recorded> {
        &*self.aggregator
    }

    /// Returns each input label and its recorded value for sensitivity reporting.
    #[must_use]
    pub fn leaves(&self) -> &[(String, Recorded)] {
        &self.leaves
    }
}

/// Builds a separate [`XVAAggregator`] for each worker's recording.
pub trait XVAAggregatorFactory: Send + Sync {
    /// Human-readable name for the XVA measure (e.g. `"CVA"`).
    fn name(&self) -> &'static str;

    /// Records the inputs and bucket weights before the first path.
    ///
    /// # Errors
    /// Returns an error if a required curve cannot supply a finite spread on the grid.
    fn create_aggregator(&self, ref_date: Date, dates: &[Date]) -> Result<AggregatorBundle>;
}

#[cfg(test)]
mod tests {
    use super::XVAAggregatorFactory;
    use crate::{
        ad::{
            recorded::Recorded,
            recording::{Recording, RecordingScope},
            scalar::Scalar,
        },
        time::{date::Date, daycounter::DayCounter},
        utils::errors::Result,
        xva::aggregation::{
            credit::{CVAFactory, DVAFactory},
            funding::FVAFactory,
        },
    };

    #[test]
    fn flat_credit_and_funding_spreads_use_the_supplied_basis() -> Result<()> {
        let reference = Date::new(2025, 1, 2);
        let dates = [reference, reference + 90];
        let _scope = RecordingScope::new();
        Recording::start();
        for (day_counter, years) in [
            (DayCounter::Actual360, 90.0_f64 / 360.0),
            (DayCounter::Actual365, 90.0_f64 / 365.0),
        ] {
            let cva = CVAFactory::new(0.012, 0.4, 1, day_counter, None)
                .create_aggregator(reference, &dates)?;
            let dva =
                DVAFactory::new(0.012, 0.4, 1, day_counter).create_aggregator(reference, &dates)?;
            let fva = FVAFactory::new(0.005, 1, day_counter, None)
                .create_aggregator(reference, &dates)?;
            let positive = [Recorded::scalar(1_000.0); 2];
            let negative = [Recorded::scalar(-1_000.0); 2];
            // A 120 bp spread and 40% recovery imply a 2% annual hazard rate.
            let loss = 600.0 * (1.0 - (-0.02 * years).exp());
            let funding = 5.0 * years;
            assert!(
                (cva.aggregator().aggregate_path(&positive, &dates).value() - loss).abs() < 1e-12
            );
            assert!(
                (dva.aggregator().aggregate_path(&negative, &dates).value() - loss).abs() < 1e-12
            );
            assert!(
                (fva.aggregator().aggregate_path(&positive, &dates).value() - funding).abs()
                    < 1e-12
            );
        }
        Ok(())
    }
}
