//! Market inputs and plots for the Hull–White calibration example.

use std::{fs::File, io::BufReader, path::Path};

use plotters::{coord::Shift, prelude::*};
use quantsupport::prelude::*;
use serde::{Deserialize, de::DeserializeOwned};

use super::ExampleResult;

#[derive(Deserialize)]
struct JSONCurveSpecs {
    curve_specs: Vec<CurveConfiguration>,
}

#[derive(Deserialize)]
struct VolSpecs {
    volatility_surfaces: Vec<VolatilitySurfaceConfiguration>,
}

/// Reads an example input and identifies the file in any error.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> ExampleResult<T> {
    let file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(serde_json::from_reader(BufReader::new(file))
        .map_err(|error| format!("{}: {error}", path.display()))?)
}

/// Calibrates the discount curves and builds the SOFR volatility surface.
pub fn build_market(
    directory: &Path,
    quotes: &QuoteStore,
) -> ExampleResult<ConstructedElementStore> {
    let specs: JSONCurveSpecs = read_json(&directory.join("curve_specs.json"))?;
    let vols: VolSpecs = read_json(&directory.join("vol_specs.json"))?;
    let sofr_surface = vols
        .volatility_surfaces
        .iter()
        .find(|surface| surface.market_index() == &MarketIndex::SOFR)
        .ok_or("Missing SOFR caplet surface")?;
    if sofr_surface.volatility_type() != &VolatilityType::Black {
        return Err("The calibration report requires Black volatilities for SOFR caplets".into());
    }
    let policy = BootstrapDiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
    let curves =
        MultiCurveBootstrapper::new(specs.curve_specs, policy).bootstrap(quotes, Level::Mid)?;
    let surfaces =
        VolatilitySurfaceBuilder::new(vols.volatility_surfaces).build(quotes, Level::Mid)?;
    let mut market = ConstructedElementStore::default();
    market.discount_curves_mut().extend(curves);
    market.volatility_surfaces_mut().extend(surfaces);
    Ok(market)
}

fn padded_range(values: impl Iterator<Item = f64>) -> std::ops::Range<f64> {
    let (low, high) = values.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
        (low.min(value), high.max(value))
    });
    let padding = (0.1 * (high - low)).max(0.01);
    low - padding..high + padding
}

/// Plots the simulated short rates and their sample mean in percent.
pub fn plot_simulations(
    times: &[f64],
    paths: &[Vec<Recorded>],
    initial_rate: f64,
) -> ExampleResult<()> {
    let horizon = *times.last().ok_or("Empty date grid")?;
    let range = padded_range(
        paths
            .iter()
            .flatten()
            .map(|rate| 100.0 * rate.value())
            .chain(std::iter::once(100.0 * initial_rate)),
    );
    let root = BitMapBackend::new("hw_simulations.png", (1150, 600)).into_drawing_area();
    root.fill(&WHITE)?;
    let mut chart = ChartBuilder::on(&root)
        .caption(
            format!("Hull-White short rate | {} paths", paths.len()),
            ("sans-serif", 24),
        )
        .margin(20)
        .x_label_area_size(48)
        .y_label_area_size(72)
        .build_cartesian_2d(0.0..horizon, range)?;
    chart
        .configure_mesh()
        .light_line_style(TRANSPARENT)
        .bold_line_style(BLACK.mix(0.13))
        .label_style(("sans-serif", 15))
        .axis_desc_style(("sans-serif", 16))
        .x_desc("Time (years)")
        .y_desc("Short rate (%)")
        .draw()?;
    let path_count = f64::from(u32::try_from(paths.len())?);
    let mut means = vec![0.0; times.len()];
    for path in paths {
        let rates = path.iter().enumerate().map(|(index, rate)| {
            let percent = 100.0 * rate.value();
            means[index] += percent / path_count;
            (times[index], percent)
        });
        chart.draw_series(LineSeries::new(
            std::iter::once((0.0, 100.0 * initial_rate)).chain(rates),
            BLUE.mix(0.13),
        ))?;
    }
    let mean_path =
        std::iter::once((0.0, 100.0 * initial_rate)).chain(times.iter().copied().zip(means));
    chart
        .draw_series(LineSeries::new(mean_path, BLACK.stroke_width(2)))?
        .label("Sample mean")
        .legend(|(x, y)| PathElement::new([(x, y), (x + 18, y)], BLACK.stroke_width(2)));
    chart
        .configure_series_labels()
        .label_font(("sans-serif", 15))
        .background_style(WHITE)
        .draw()?;
    root.present()?;
    Ok(())
}

type Point = (f64, f64);

fn plot_series(
    area: &DrawingArea<BitMapBackend<'_>, Shift>,
    title: &str,
    axis: &str,
    line: &[Point],
    markers: &[Point],
) -> ExampleResult<()> {
    let horizon = line.last().ok_or("No observations to plot")?.0;
    let range = padded_range(line.iter().chain(markers).map(|point| point.1));
    let mut chart = ChartBuilder::on(area)
        .caption(title, ("sans-serif", 20))
        .margin(18)
        .x_label_area_size(48)
        .y_label_area_size(70)
        .build_cartesian_2d(0.0..horizon * 1.04, range)?;
    chart
        .configure_mesh()
        .light_line_style(TRANSPARENT)
        .bold_line_style(BLACK.mix(0.13))
        .label_style(("sans-serif", 15))
        .axis_desc_style(("sans-serif", 16))
        .x_desc("Time (years)")
        .y_desc(axis)
        .draw()?;
    chart.draw_series(LineSeries::new(line.iter().copied(), BLUE.stroke_width(2)))?;
    chart.draw_series(
        markers
            .iter()
            .map(|&point| Circle::new(point, 4, RED.filled())),
    )?;
    Ok(())
}

/// Plots the caplet volatilities and the calibrated SOFR zero curve.
pub fn plot_calibration(
    quality: &HullWhiteCalibrationQuality,
    curve: &DiscountTermStructure<f64>,
) -> ExampleResult<()> {
    let root = BitMapBackend::new("hw_calibration.png", (1250, 520)).into_drawing_area();
    root.fill(&WHITE)?;
    let (left, right) = root.split_horizontally(625);
    let market: Vec<_> = quality
        .records()
        .iter()
        .map(|record| (record.t(), 100.0 * record.market_vol()))
        .collect();
    plot_series(
        &left,
        "ATM caplets at calibration expiries",
        "Black volatility (%)",
        &market,
        &market,
    )?;

    let pillars: Vec<_> = curve
        .dates()
        .iter()
        .zip(curve.discount_factors())
        .filter_map(|(&date, discount)| {
            let time = curve
                .day_counter()
                .year_fraction(curve.reference_date(), date);
            (time > 0.0).then(|| (time, -100.0 * discount.ln() / time))
        })
        .collect();
    let horizon = pillars.last().ok_or("Missing curve pillars")?.0;
    // Include the overnight deposit and each change of interpolation interval.
    let mut zeros = pillars.clone();
    for index in 1..=240 {
        let time = horizon * (f64::from(index) / 240.0);
        let discount = curve.discount_factor_from_time(time)?;
        zeros.push((time, -100.0 * discount.ln() / time));
    }
    zeros.sort_by(|first, second| first.0.total_cmp(&second.0));
    plot_series(
        &right,
        "SOFR discount curve",
        "Continuous zero rate (%)",
        &zeros,
        &pillars,
    )?;
    root.present()?;
    Ok(())
}
