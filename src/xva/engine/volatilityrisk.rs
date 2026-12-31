//! First-order response of the calibrated rate model to the original volatility quotes.

use crate::{
    ad::{
        recorded::Recorded,
        recording::{Recording, RecordingScope},
    },
    core::{
        marketdatahandling::constructedelementstore::ConstructedElementStore, pillars::Pillars,
    },
    models::hullwhite::hullwhitecalibration::HullWhiteCalibrationRecord,
    quotes::quote::QuoteDetails,
    utils::errors::{QSError, Result},
    volatility::calibration::modelcalibration::CalibrationSource,
};

/// One row per volatility interval, one column per labelled surface or cube node.
#[derive(Clone)]
pub(super) struct VolatilityRisk {
    quotes: Vec<(String, f64)>,
    jacobian: Vec<Vec<f64>>,
}

impl VolatilityRisk {
    /// Each calibration instrument samples the smile at its effective strike.
    /// Its identifier selects the contract, while the grid labels identify risk.
    ///
    /// # Errors
    /// Returns an error for inconsistent calibration dimensions, missing quotes
    /// or interpolation sensitivities, or non-finite interval sensitivities.
    pub fn from_calibration(
        store: &ConstructedElementStore,
        source: &CalibrationSource,
        records: &[HullWhiteCalibrationRecord],
        intervals: usize,
        calibration: &[Vec<f64>],
    ) -> Result<Self> {
        if calibration.len() != intervals
            || calibration.iter().any(|row| row.len() != records.len())
        {
            return Err(QSError::InvalidValueErr(
                "XVA needs one sensitivity row per interval and one column per calibration instrument".into(),
            ));
        }
        // Work on a private copy. Registering new inputs on the caller's grid
        // would invalidate another valuation's recording.
        let _scope = RecordingScope::new();
        Recording::start();
        match source {
            CalibrationSource::Surface { market_index } => {
                let surface = store
                    .volatility_surface(market_index)
                    .ok_or_else(|| {
                        QSError::NotFoundErr(format!("Calibration surface for {market_index}"))
                    })?
                    .surface()
                    .clone_surface()?;
                let mut grid = surface.borrow_mut();
                Self::project(&mut *grid, records, calibration, |grid, record| {
                    grid.volatility_from_period(record.expiry(), record.effective_strike())
                })
            }
            CalibrationSource::Cube { market_index } => {
                let cube = store
                    .volatility_cube(market_index)
                    .ok_or_else(|| {
                        QSError::NotFoundErr(format!("Calibration cube for {market_index}"))
                    })?
                    .cube()
                    .clone_cube()?;
                let mut grid = cube.borrow_mut();
                Self::project(&mut *grid, records, calibration, |grid, record| {
                    let tenor = record
                        .identifier()
                        .parse::<QuoteDetails>()?
                        .tenor()
                        .ok_or_else(|| {
                            QSError::NotFoundErr(format!("Swap tenor for {}", record.identifier()))
                        })?;
                    grid.volatility_from_period(record.expiry(), tenor, record.effective_strike())
                })
            }
        }
    }

    /// Differentiate the actual interpolation and compose it with the calibration
    /// once per market snapshot. Only numbers and labels are shared with workers.
    fn project<Grid: Pillars<Recorded> + ?Sized>(
        grid: &mut Grid,
        records: &[HullWhiteCalibrationRecord],
        calibration: &[Vec<f64>],
        sample: impl Fn(&Grid, &HullWhiteCalibrationRecord) -> Result<Recorded>,
    ) -> Result<Self> {
        grid.register_pillars();
        let pillars = grid
            .pillars()
            .filter(|nodes| !nodes.is_empty())
            .ok_or_else(|| {
                QSError::ValueNotSetErr("XVA requires labelled volatility quotes".into())
            })?;
        let inputs: Vec<_> = pillars.iter().map(|(_, node)| **node).collect();
        let sampled = records
            .iter()
            .map(|record| sample(grid, record))
            .collect::<Result<Vec<_>>>()?;
        let weights = Recorded::jacobian(&inputs, &sampled)?;
        if weights
            .iter()
            .any(|row| row.iter().all(|weight| *weight == 0.0))
        {
            return Err(QSError::InvalidValueErr(
                "A calibration volatility has no sensitivity to any labelled quote".into(),
            ));
        }
        let jacobian = Self::interval_derivatives(calibration, &weights, inputs.len())?;
        let quotes = pillars
            .into_iter()
            .map(|(label, node)| (label, node.value()))
            .collect();
        Ok(Self { quotes, jacobian })
    }

    /// Chain rule: d(sigma)/d(quote) = d(sigma)/d(sample) × d(sample)/d(quote).
    fn interval_derivatives(
        calibration: &[Vec<f64>],
        weights: &[Vec<f64>],
        quote_count: usize,
    ) -> Result<Vec<Vec<f64>>> {
        let mut jacobian = Vec::with_capacity(calibration.len());
        for interval in calibration {
            let mut response = vec![0.0; quote_count];
            for (&slope, interpolation) in interval.iter().zip(weights) {
                if slope != 0.0 {
                    for (derivative, &weight) in response.iter_mut().zip(interpolation) {
                        *derivative = slope.mul_add(weight, *derivative);
                    }
                }
            }
            if response.iter().any(|value| !value.is_finite()) {
                return Err(QSError::InvalidValueErr(
                    "Non-finite XVA volatility sensitivity".into(),
                ));
            }
            jacobian.push(response);
        }
        Ok(jacobian)
    }

    /// Quote changes vanish at the calibration point. The fitted levels are
    /// preserved and every interval uses the same input for a given quote.
    pub fn record(&self, schedule: &mut [(f64, Recorded)], leaves: &mut Vec<(String, Recorded)>) {
        let changes: Vec<_> = self
            .quotes
            .iter()
            .map(|(label, value)| {
                let quote = Recorded::new(*value);
                leaves.push((label.clone(), quote));
                quote - Recorded::constant(*value)
            })
            .collect();

        for ((_, sigma), row) in schedule.iter_mut().zip(&self.jacobian) {
            for (&change, &slope) in changes.iter().zip(row) {
                if slope != 0.0 {
                    *sigma += change * slope;
                }
            }
        }
    }
}
