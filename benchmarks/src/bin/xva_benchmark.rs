//! Calibrated XVA timings and numerical comparisons for a USD and CLP portfolio.

#[cfg(not(test))]
use std::{env::args, fs, time::Instant};
use std::{error::Error, hint::black_box, time::Duration};

use benchmarks::xvapricing::XVAPricingFixture;
#[cfg(test)]
use criterion::{BenchmarkId, Criterion, SamplingMode, Throughput};
#[cfg(not(test))]
use serde_json::json;

/// Writes the complete valuation, labelled risks and separate setup and execution timings.
#[cfg(not(test))]
fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = args().skip(1).collect();
    let mode = args
        .first()
        .map(String::as_str)
        .ok_or("missing benchmark mode")?;
    if !matches!(
        mode,
        "--benchmark" | "--benchmark-prepared" | "--benchmark-refresh"
    ) {
        return Err("expected --benchmark, --benchmark-prepared or --benchmark-refresh".into());
    }
    let refresh = mode == "--benchmark-refresh";
    let benchmark_paths: usize = args.get(1).ok_or("missing path count")?.parse()?;
    let benchmark_samples: usize = args.get(2).ok_or("missing sample count")?.parse()?;
    if benchmark_paths == 0 || benchmark_samples == 0 || !(4..=6).contains(&args.len()) {
        return Err("usage: <mode> <positive paths> <positive samples> <result.json> [margin] [FX multiplier]".into());
    }
    let margin_override = args.get(4).map(|value| value.parse::<bool>()).transpose()?;
    let fx_multiplier = args.get(5).map_or(Ok(1.0), |value| value.parse::<f64>())?;

    let setup_start = Instant::now();
    let mut fixture = XVAPricingFixture::new(
        benchmark_paths,
        margin_override,
        if refresh { 1.0 } else { fx_multiplier },
    )?;
    let setup_ms = setup_start.elapsed().as_secs_f64() * 1e3;
    let mut preparation = Duration::ZERO;
    let mut initial_preparation = Duration::ZERO;
    let mut context_update = Duration::ZERO;
    let mut engine_update = Duration::ZERO;
    let mut reused_code = false;

    // BEGIN CANDIDATE PREPARATION
    if mode != "--benchmark" {
        let start = Instant::now();
        fixture.prepare()?;
        preparation = start.elapsed();
    }
    if refresh {
        initial_preparation = preparation;
        black_box(fixture.run()?);
        (context_update, engine_update, preparation) = fixture.prepare_fx(fx_multiplier)?;
        reused_code = fixture.preparation_reused_code();
        if !reused_code {
            return Err("market refresh unexpectedly recompiled the path program".into());
        }
    }
    // END CANDIDATE PREPARATION

    let start = Instant::now();
    let result = fixture.run()?;
    let first_run_ms = start.elapsed().as_secs_f64() * 1e3;
    let mut times = Vec::with_capacity(benchmark_samples);
    for _ in 0..benchmark_samples {
        let start = Instant::now();
        black_box(fixture.run()?);
        times.push(start.elapsed().as_secs_f64() * 1e3);
    }
    times.sort_by(f64::total_cmp);
    let median_run_ms = times[times.len() / 2];
    let values = result.xva_values().map(|values| {
        values
            .iter()
            .map(|value| {
                json!({
                    "netting_set": value.netting_set(),
                    "measure": value.measure(),
                    "value": value.value(),
                })
            })
            .collect::<Vec<_>>()
    });
    let cubes = result
        .cubes()
        .iter()
        .map(|cube| {
            json!({
                "trade_id": cube.trade_id(),
                "dates": cube.dates().iter().map(ToString::to_string).collect::<Vec<_>>(),
                "npvs": cube.npvs(),
            })
        })
        .collect::<Vec<_>>();
    let output = json!({
        "paths": benchmark_paths, "samples": benchmark_samples, "setup_ms": setup_ms,
        "margin": fixture.variation_margin(), "fx_multiplier": fx_multiplier,
        "preparation_ms": preparation.as_secs_f64() * 1e3,
        "initial_preparation_ms": initial_preparation.as_secs_f64() * 1e3,
        "market_context_update_ms": context_update.as_secs_f64() * 1e3,
        "engine_market_update_ms": engine_update.as_secs_f64() * 1e3,
        "reused_code": reused_code, "first_run_ms": first_run_ms, "median_run_ms": median_run_ms,
        "sensitivities": result.sensitivities(), "values": values, "cubes": cubes,
    });
    fs::write(&args[3], serde_json::to_vec(&output)?)?;
    println!(
        "Setup {setup_ms:.3} ms, first run {first_run_ms:.3} ms, median run {median_run_ms:.3} ms"
    );
    Ok(())
}

/// Samples prepared valuations and complete repricings with alternating CLP/USD spots.
#[cfg(test)]
fn main() -> Result<(), Box<dyn Error>> {
    let mut criterion = Criterion::default().configure_from_args();
    for (name, refresh) in [("xva_pricing", false), ("xva_market_refresh", true)] {
        let mut group = criterion.benchmark_group(name);
        group
            .sample_size(10)
            .sampling_mode(SamplingMode::Flat)
            .warm_up_time(Duration::from_secs(1))
            .measurement_time(Duration::from_secs(3));
        for paths in [16, 1_000, 10_000] {
            group.throughput(Throughput::Elements(paths as u64));
            for (mode, margin) in [("margined", true), ("unmargined", false)] {
                if refresh && (!margin || paths == 16) {
                    continue;
                }
                let mut fixture = XVAPricingFixture::new(paths, Some(margin), 1.0)?;
                fixture.prepare()?;
                if refresh {
                    fixture.prepare_fx(1.01)?;
                    if !fixture.preparation_reused_code() {
                        return Err("FX refresh must retain native code".into());
                    }
                }
                black_box(fixture.run()?);
                let mut up = false;
                let mut outcome = Ok(());
                group.bench_function(BenchmarkId::new(mode, paths), |bencher| {
                    bencher.iter(|| {
                        let valuation = if refresh {
                            let multiplier = if up { 1.01 } else { 0.99 };
                            up = !up;
                            fixture.prepare_fx(multiplier).and_then(|_| fixture.run())
                        } else {
                            fixture.run()
                        };
                        if let Err(error) = black_box(valuation) {
                            outcome = Err(error);
                        }
                    });
                });
                outcome?;
            }
        }
        group.finish();
    }
    criterion.final_summary();
    Ok(())
}
