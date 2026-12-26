use super::ExampleResult;
use plotters::coord::Shift;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use plotters::prelude::*;
use quantsupport::models::utils::black_call;
use quantsupport::prelude::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct JsonCurveSpecs {
    curve_specs: Vec<CurveConfiguration>,
}

#[derive(Deserialize)]
struct VolSpecs {
    volatility_surfaces: Vec<VolatilitySurfaceConfiguration>,
}

pub(super) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> ExampleResult<T> {
    let file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(serde_json::from_reader(BufReader::new(file))
        .map_err(|error| format!("{}: {error}", path.display()))?)
}

pub(super) fn load_quotes(path: &Path) -> ExampleResult<QuoteStore> {
    let records: QuoteStoreRecords = read_json(path)?;
    Ok(records.try_into()?)
}

pub(super) fn build_market(
    directory: &Path,
    quotes: &QuoteStore,
) -> ExampleResult<ConstructedElementStore> {
    let specs: JsonCurveSpecs = read_json(&directory.join("curve_specs.json"))?;
    let vols: VolSpecs = read_json(&directory.join("vol_specs.json"))?;
    if vols.volatility_surfaces.is_empty()
        || vols
            .volatility_surfaces
            .iter()
            .any(|surface| surface.volatility_type() != &VolatilityType::Black)
    {
        return Err("The implied volatility check requires Black caplet quotes".into());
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

/// Invert the caplet premium from the final volatility schedule. Strip the
/// accrual fraction and the payment discount factor before using Black's formula.
pub(super) fn implied_black_vol(
    record: &HullWhiteCalibrationRecord,
    curve: &DiscountTermStructure<f64>,
) -> ExampleResult<f64> {
    let accrual = record.big_t - record.t;
    let discount = curve.discount_factor_from_time(record.big_t)?;
    let target = record.schedule_price / (discount * accrual);
    let price = |volatility| {
        black_call(
            record.forward_rate,
            record.effective_strike,
            volatility,
            record.t,
        )
    };
    let (mut lower, mut upper) = (1e-7, 5.0);
    if !(price(lower)? <= target && target <= price(upper)?) {
        return Err(format!("Black volatility out of range at {}", record.expiry).into());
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

fn padded_range(values: impl Iterator<Item = f64>) -> std::ops::Range<f64> {
    let (low, high) = values.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
        (low.min(value), high.max(value))
    });
    let padding = (0.1 * (high - low)).max(0.01);
    low - padding..high + padding
}

pub(super) fn plot_simulations(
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
    let mut means = vec![0.0; times.len()];
    for path in paths {
        let rates = path.iter().enumerate().map(|(index, rate)| {
            let percent = 100.0 * rate.value();
            means[index] += percent / paths.len() as f64;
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
    (line_label, line): (&str, &[Point]),
    (marker_label, markers): (&str, &[Point]),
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
    chart
        .draw_series(LineSeries::new(line.iter().copied(), BLUE.stroke_width(2)))?
        .label(line_label)
        .legend(|(x, y)| PathElement::new([(x, y), (x + 18, y)], BLUE.stroke_width(2)));
    chart
        .draw_series(
            markers
                .iter()
                .map(|&point| Circle::new(point, 4, RED.filled())),
        )?
        .label(marker_label)
        .legend(|(x, y)| Circle::new((x + 9, y), 4, RED.filled()));
    chart
        .configure_series_labels()
        .label_font(("sans-serif", 15))
        .background_style(WHITE.mix(0.9))
        .draw()?;
    Ok(())
}

pub(super) fn plot_calibration_quality(
    quality: &HullWhiteCalibrationQuality,
    implied_vols: &[f64],
    curve: &DiscountTermStructure<f64>,
) -> ExampleResult<()> {
    let root = BitMapBackend::new("hw_calibration.png", (1250, 520)).into_drawing_area();
    root.fill(&WHITE)?;
    let (left, right) = root.split_horizontally(625);
    let market: Vec<_> = quality
        .records
        .iter()
        .map(|record| (record.t, 100.0 * record.market_vol))
        .collect();
    let fitted: Vec<_> = quality
        .records
        .iter()
        .zip(implied_vols)
        .map(|(record, vol)| (record.t, 100.0 * vol))
        .collect();
    plot_series(
        &left,
        "ATM caplets",
        "Black volatility (%)",
        ("Schedule implied", &fitted),
        ("Market", &market),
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
        let time = horizon * (index as f64 / 240.0);
        let discount = curve.discount_factor_from_time(time)?;
        zeros.push((time, -100.0 * discount.ln() / time));
    }
    zeros.sort_by(|first, second| first.0.total_cmp(&second.0));
    plot_series(
        &right,
        "SOFR discount curve",
        "Continuous zero rate (%)",
        ("Interpolated", &zeros),
        ("Pillars", &pillars),
    )?;
    root.present()?;
    Ok(())
}
