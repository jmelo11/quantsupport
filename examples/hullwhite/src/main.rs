//! Calibrate a one-factor Hull–White model to SOFR caplets and plot short-rate paths.

mod utils;

use std::path::Path;

use quantsupport::prelude::*;

type ExampleResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExampleResult<()> {
    let study = run_study()?;
    let quality = study
        .simulation
        .calibration_quality()
        .ok_or("Missing calibration report")?;
    println!(
        "SOFR on {} | {:?} | mean reversion {:.2} per year",
        study.curve.reference_date(),
        study.curve.day_counter(),
        study.mean_reversion
    );
    print_caplets(quality);

    // Each path contains one short rate for every observation date.
    let paths = study.simulation.simulation().borrow();
    let times = study.observation_times(paths.dates());
    println!(
        "\n{} paths, {} observations per path",
        paths.path().len(),
        times.len()
    );
    let initial_rate = study.curve.instantaneous_forward_from_time(0.0)?;
    utils::plot_simulations(&times, paths.path(), initial_rate)?;
    utils::plot_calibration(quality, &study.curve)?;
    println!("Saved hw_simulations.png and hw_calibration.png");
    Ok(())
}

struct Study {
    curve: DiscountTermStructure<f64>,
    simulation: MonteCarloSimulationElement,
    mean_reversion: f64,
}

impl Study {
    fn observation_times(&self, dates: &[Date]) -> Vec<f64> {
        let reference = self.curve.reference_date();
        let day_counter = self.curve.day_counter();
        dates
            .iter()
            .map(|&date| day_counter.year_fraction(reference, date))
            .collect()
    }
}

fn run_study() -> ExampleResult<Study> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
    let records: QuoteStoreRecords = utils::read_json(&directory.join("quotes.json"))?;
    let quotes = QuoteStore::try_from(records)?;
    let market = utils::build_market(&directory, &quotes)?;
    let config: SimulationConfiguration = utils::read_json(&directory.join("simulation.json"))?;
    let ModelConfiguration::HullWhite {
        alpha,
        parameter_source: ParameterSource::Calibrated(_),
    } = config.model()
    else {
        return Err("Select a calibrated Hull-White model in simulation.json".into());
    };
    let mean_reversion = *alpha;
    let curve = market
        .discount_curve(&MarketIndex::SOFR)
        .ok_or("Missing SOFR curve")?
        .to_f64_term_structure(config.day_counter())?;
    // The builder calibrates once. Use that same fit for the report and the paths.
    let simulation = SimulationBuilder::new(vec![config])
        .build(&market, &quotes, &FixingStore::default(), Level::Mid)?
        .remove(&MarketIndex::SOFR)
        .ok_or("Missing SOFR simulation")?;
    Ok(Study {
        curve,
        simulation,
        mean_reversion,
    })
}

/// Each ATM caplet has its own forward strike and three-month accrual period.
/// The report gives prices per unit of notional and rates in decimal units.
fn print_caplets(quality: &HullWhiteCalibrationQuality) {
    const NOTIONAL: f64 = 1_000_000.0;
    println!("\nATM caplets | premium in USD per million");
    println!("Expiry   Strike   Black vol   Equivalent sigma     Premium");
    for record in quality.records() {
        println!(
            "{:>6} {:>7.3}% {:>10.3}% {:>17.6} {:>12.2}",
            record.expiry().to_string(),
            100.0 * record.effective_strike(),
            100.0 * record.market_vol(),
            record.calibrated_sigma(),
            NOTIONAL * record.schedule_price()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantsupport::models::utils::black_call;

    /// Invert the caplet premium from the final volatility schedule. Strip the
    /// accrual fraction and the payment discount factor before using Black's formula.
    fn implied_black_vol(
        record: &HullWhiteCalibrationRecord,
        curve: &DiscountTermStructure<f64>,
    ) -> ExampleResult<f64> {
        let accrual = record.big_t() - record.t();
        let discount = curve.discount_factor_from_time(record.big_t())?;
        let target = record.schedule_price() / (discount * accrual);
        let price = |volatility| {
            black_call(
                record.forward_rate(),
                record.effective_strike(),
                volatility,
                record.t(),
            )
        };
        let (mut lower, mut upper) = (1e-7, 5.0);
        if !(price(lower)? <= target && target <= price(upper)?) {
            return Err(format!("Black volatility out of range at {}", record.expiry()).into());
        }
        for _ in 0..60 {
            let midpoint = 0.5 * (lower + upper);
            if price(midpoint)? < target {
                lower = midpoint;
            } else {
                upper = midpoint;
            }
        }
        Ok(0.5 * (lower + upper))
    }

    // Estimate the right derivative of log discount over one Actual/365 day.
    fn initial_forward(curve: &DiscountTermStructure<f64>, time: f64) -> Result<f64> {
        let discount = curve.discount_factor_from_time(time)?;
        let next = curve.discount_factor_from_time(time + 1.0 / 365.0)?;
        Ok(-365.0 * (next / discount).ln())
    }

    /// Recover each interval's variance from successive constant-volatility fits.
    /// A segment [start, end] contributes sigma² times the integral of each
    /// Gaussian kernel up to the observation date, capped at the horizon.
    fn terminal_moments(
        quality: &HullWhiteCalibrationQuality,
        alpha: f64,
        horizon: f64,
    ) -> ExampleResult<(f64, f64)> {
        let loading = |years: f64| -(-alpha * years).exp_m1() / alpha;
        let weight = |years: f64| -(-2.0 * alpha * years).exp_m1() / (2.0 * alpha);
        let mut previous_variance = 0.0;
        let mut start = 0.0;
        let mut shift = 0.0;
        let mut variance = 0.0;
        for (index, record) in quality.records().iter().enumerate() {
            let duration = record.t() - start;
            let target = record.calibrated_sigma().powi(2) * weight(record.t());
            let carried = previous_variance * (-2.0 * alpha * duration).exp();
            let sigma_squared = (target - carried) / weight(duration);
            if duration <= 0.0 || !sigma_squared.is_finite() || sigma_squared < 0.0 {
                return Err(format!("Invalid incremental variance at {}", record.expiry()).into());
            }
            // Extrapolate the last interval's volatility beyond the final expiry.
            let end = if index + 1 == quality.records().len() {
                horizon
            } else {
                horizon.min(record.t())
            };
            let remaining = horizon - end;
            variance += sigma_squared * (weight(horizon - start) - weight(remaining));
            shift += 0.5
                * sigma_squared
                * (loading(horizon - start).powi(2) - loading(remaining).powi(2));
            if end >= horizon {
                break;
            }
            start = record.t();
            previous_variance = target;
        }
        Ok((shift, variance))
    }

    fn check_terminal_rates(
        study: &Study,
        quality: &HullWhiteCalibrationQuality,
        times: &[f64],
        paths: &[Vec<Recorded>],
    ) -> ExampleResult<()> {
        let &horizon = times.last().ok_or("Empty date grid")?;
        if paths.len() < 2 || paths.iter().any(|path| path.len() != times.len()) {
            return Err("The path matrix does not match the date grid".into());
        }
        let (shift, variance) = terminal_moments(quality, study.mean_reversion, horizon)?;
        let expected = initial_forward(&study.curve, horizon)? + shift;
        let terminal_rates = paths.iter().map(|path| path[times.len() - 1].value());
        let count = f64::from(u32::try_from(paths.len())?);
        let mean = terminal_rates.clone().sum::<f64>() / count;
        let sample_variance = terminal_rates
            .map(|rate| (rate - mean).powi(2))
            .sum::<f64>()
            / (count - 1.0);
        // Gaussian standard errors provide a sampling check for the supplied seed.
        let mean_error = (variance / count).sqrt();
        let variance_error = variance * (2.0 / (count - 1.0)).sqrt();
        assert!(
            (mean - expected).abs() <= 5.0 * mean_error,
            "Terminal mean {mean} vs analytical {expected}"
        );
        assert!(
            (sample_variance - variance).abs() <= 5.0 * variance_error,
            "Terminal variance {sample_variance} vs analytical {variance}"
        );
        Ok(())
    }

    #[test]
    fn supplied_caplets_reprice_and_paths_recover_the_terminal_moments() -> ExampleResult<()> {
        let study = run_study()?;
        let quality = study
            .simulation
            .calibration_quality()
            .ok_or("Missing fit")?;
        assert_eq!(quality.records().len(), 9);
        for record in quality.records() {
            // One cent per million of notional for each caplet under both fits.
            assert!(
                (record.model_price() - record.market_price()).abs() <= 1e-8,
                "Constant volatility price at {}",
                record.expiry()
            );
            assert!(
                (record.schedule_price() - record.market_price()).abs() <= 1e-8,
                "Volatility schedule price at {}",
                record.expiry()
            );
            let implied = implied_black_vol(record, &study.curve)?;
            assert!(
                (implied - record.market_vol()).abs() <= 1e-7,
                "Implied Black volatility at {}",
                record.expiry()
            );
        }
        let paths = study.simulation.simulation().borrow();
        let times = study.observation_times(paths.dates());
        check_terminal_rates(&study, quality, &times, paths.path())
    }
}
