//! Calibrate a one-factor short-rate model to SOFR caplets and check its paths.

mod utils;

use quantsupport::prelude::*;
use std::path::Path;

type ExampleResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExampleResult<()> {
    let study = run_study()?;
    let quality = study
        .simulation
        .calibration_quality()
        .ok_or("Missing calibration report")?;
    let implied_vols = check_calibration(quality, &study.curve)?;
    let paths = study.simulation.simulation().borrow();
    let times = study.observation_times(paths.dates());
    check_terminal_rates(&study, quality, &times, paths.path())?;

    let initial_rate = initial_forward(&study.curve, 0.0)?;
    utils::plot_simulations(&times, paths.path(), initial_rate)?;
    utils::plot_calibration_quality(quality, &implied_vols, &study.curve)?;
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
    let quotes = utils::load_quotes(&directory.join("quotes.json"))?;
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
    if config.market_index() != &MarketIndex::SOFR || mean_reversion <= 0.0 || config.n_paths() < 2
    {
        return Err("Use SOFR, positive mean reversion and at least two paths".into());
    }
    let curve = market
        .discount_curve(&MarketIndex::SOFR)
        .ok_or("Missing SOFR curve")?
        .to_f64_term_structure(config.day_counter())?;
    println!(
        "SOFR on {} | mean reversion {mean_reversion} per year | {:?} | seed {}",
        quotes.reference_date(),
        config.day_counter(),
        config.seed()
    );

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

/// Each calibration instrument has its own ATM strike. These are individual
/// three-month caplets, with gaps between expiries and no common cap strike.
fn check_calibration(
    quality: &HullWhiteCalibrationQuality,
    curve: &DiscountTermStructure<f64>,
) -> ExampleResult<Vec<f64>> {
    if quality.records.is_empty() {
        return Err("The calibration basket contains no caplets".into());
    }
    println!("\nATM caplets | rates and volatilities in decimals | premiums in USD per million");
    println!(
        "Expiry   Strike  Black quote  Implied Black  Flat sigma     Target   Schedule    Fit error    Schedule error"
    );
    quality
        .records
        .iter()
        .map(|record| {
            let implied = utils::implied_black_vol(record, curve)?;
            let fit_error = record.model_price - record.market_price;
            let schedule_error = record.schedule_price - record.market_price;
            const NOTIONAL: f64 = 1_000_000.0;
            println!(
                "{:>6} {:>8.5} {:>12.6} {:>14.6} {:>11.7} {:>10.4} {:>10.4} {:>12.2e} {:>17.2e}",
                record.expiry.to_string(),
                record.effective_strike,
                record.market_vol,
                implied,
                record.calibrated_sigma,
                NOTIONAL * record.market_price,
                NOTIONAL * record.schedule_price,
                NOTIONAL * fit_error,
                NOTIONAL * schedule_error
            );
            // Both fits must recover the market price to one cent per million.
            if !(fit_error.abs() <= 1e-8
                && schedule_error.abs() <= 1e-8
                && (implied - record.market_vol).abs() <= 1e-7)
            {
                return Err(format!("Caplet repricing failed at {}", record.expiry).into());
            }
            Ok(implied)
        })
        .collect()
}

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
    for (index, record) in quality.records.iter().enumerate() {
        let duration = record.t - start;
        let target = record.calibrated_sigma.powi(2) * weight(record.t);
        let carried = previous_variance * (-2.0 * alpha * duration).exp();
        let sigma_squared = (target - carried) / weight(duration);
        if duration <= 0.0 || !sigma_squared.is_finite() || sigma_squared < 0.0 {
            return Err(format!("Invalid incremental variance at {}", record.expiry).into());
        }
        // Extrapolate the last interval's volatility beyond the final expiry.
        let end = if index + 1 == quality.records.len() {
            horizon
        } else {
            horizon.min(record.t)
        };
        let remaining = horizon - end;
        variance += sigma_squared * (weight(horizon - start) - weight(remaining));
        shift +=
            0.5 * sigma_squared * (loading(horizon - start).powi(2) - loading(remaining).powi(2));
        if end >= horizon {
            break;
        }
        start = record.t;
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
    let count = paths.len() as f64;
    let mean = terminal_rates.clone().sum::<f64>() / count;
    let sample_variance = terminal_rates
        .map(|rate| (rate - mean).powi(2))
        .sum::<f64>()
        / (count - 1.0);
    println!(
        "\n{} paths, {} observations per path, {horizon:.4} years",
        paths.len(),
        times.len()
    );
    println!("Terminal mean     sample {mean:.8}   analytical {expected:.8}");
    println!("Terminal variance sample {sample_variance:.8}   analytical {variance:.8}");
    // Gaussian standard errors provide a sampling check for the supplied seed.
    let mean_error = (variance / count).sqrt();
    let variance_error = variance * (2.0 / (count - 1.0)).sqrt();
    if !((mean - expected).abs() <= 5.0 * mean_error
        && (sample_variance - variance).abs() <= 5.0 * variance_error)
    {
        return Err("Terminal moments differ by more than five standard errors".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplied_caplets_reprice_and_paths_recover_the_terminal_moments() -> ExampleResult<()> {
        let study = run_study()?;
        let quality = study
            .simulation
            .calibration_quality()
            .ok_or("Missing fit")?;
        assert_eq!(check_calibration(quality, &study.curve)?.len(), 9);
        let paths = study.simulation.simulation().borrow();
        let times = study.observation_times(paths.dates());
        check_terminal_rates(&study, quality, &times, paths.path())
    }
}
