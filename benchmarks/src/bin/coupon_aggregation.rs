//! Measures portfolio compression and undiscounted interest across Euribor fixings.
//!
//! Run `cargo run --release -p benchmarks --bin coupon_aggregation -- 11 5 target/coupons.json`.
//! Each compression starts from the original unfixed contracts.

use std::{env::args, error::Error, fs, hint::black_box, time::Instant};

use quantsupport::prelude::*;
use serde_json::json;

/// Annual decimal fixings below, at, between and above the strikes.
const FIXINGS: [f64; 11] = [
    -0.01, 0.0, 0.004, 0.009, 0.02, 0.03, 0.031, 0.036, 0.045, 0.048, 0.06,
];

/// A receiving leg of three-month Euribor coupons with contractual floors and caps.
struct Collars(Leg<f64>);

impl LegsProvider<f64> for Collars {
    fn legs(&self) -> &[Leg<f64>] {
        std::slice::from_ref(&self.0)
    }
}

/// Ten floors and ten caps, each pair held at 100 different euro notionals.
fn collar_portfolio() -> Result<Portfolio<f64>> {
    let start = Date::new(2027, 1, 12);
    let end = Date::new(2027, 4, 12);
    let reset = Date::new(2027, 1, 8);
    let mut flows = Vec::with_capacity(10_000);
    for thousands in 100..200 {
        let notional = f64::from(thousands) * 1_000.0;
        for strikes in 0..100 {
            let floor = f64::from(strikes % 10) / 1_000.0;
            let cap = f64::from(30 + 2 * (strikes / 10)) / 1_000.0;
            let template =
                CashflowType::floating(MarketIndex::EURIBOR3m, 0.0, Some(floor), Some(cap))?;
            let mut flow = template.for_period(notional, start, end, end, None)?;
            let CashflowType::OptionEmbeddedCoupon(coupon) = &mut flow else {
                return Err(QSError::InvalidValueErr("Expected a bounded coupon".into()));
            };
            coupon.set_fixing_date(reset);
            flows.push(flow);
        }
    }
    let leg = Leg::new(
        0,
        flows,
        Currency::EUR,
        Some(MarketIndex::ESTR),
        Some(MarketIndex::EURIBOR3m),
        None,
        None,
        Side::LongReceive,
        false,
        AssetClass::InterestRate,
        end,
        end,
    );
    let mut portfolio = Portfolio::new("EURIBOR COLLARS".into(), reset)?;
    portfolio.add(Collars(leg))?;
    Ok(portfolio)
}

/// Copy the coupons outside the timed runs so fixing changes stay local to the benchmark.
fn coupons(portfolio: &Portfolio<f64>, expected: usize) -> Result<Vec<CashflowType<f64>>> {
    let [leg] = portfolio.legs() else {
        return Err(QSError::InvalidValueErr("Expected one collar leg".into()));
    };
    let flows = leg.cashflows();
    if flows.len() != expected {
        return Err(QSError::InvalidValueErr(format!(
            "Expected {expected} collars, received {}",
            flows.len()
        )));
    }
    Ok(flows.to_vec())
}

/// Reuses each contractual coupon and replaces only the observed index rate.
fn interest(flows: &mut [CashflowType<f64>]) -> Result<[f64; FIXINGS.len()]> {
    let mut totals = [0.0; FIXINGS.len()];
    for (total, fixing) in totals.iter_mut().zip(FIXINGS) {
        for flow in flows.iter_mut() {
            let CashflowType::OptionEmbeddedCoupon(coupon) = flow else {
                return Err(QSError::InvalidValueErr("Expected a bounded coupon".into()));
            };
            coupon.set_fixing(fixing);
            *total += coupon.amount()?;
        }
    }
    Ok(totals)
}

/// Median milliseconds per call, excluding fixture construction and result checks.
fn median_ms<T>(samples: usize, repeats: u32, mut run: impl FnMut() -> Result<T>) -> Result<f64> {
    let mut times = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        for _ in 0..repeats {
            black_box(run()?);
        }
        times.push(start.elapsed().as_secs_f64() * 1e3 / f64::from(repeats));
    }
    times.sort_by(f64::total_cmp);
    Ok(times[samples / 2])
}

fn main() -> std::result::Result<(), Box<dyn Error>> {
    let arguments: Vec<_> = args().skip(1).collect();
    if arguments.len() != 3 {
        return Err("usage: coupon_aggregation samples repeats result.json".into());
    }
    let samples: usize = arguments[0].parse()?;
    let repeats: u32 = arguments[1].parse()?;
    if samples == 0 || repeats == 0 {
        return Err("sample and repeat counts must be positive".into());
    }
    let mut portfolio = collar_portfolio()?;
    let mut original = coupons(&portfolio, 10_000)?;
    portfolio.compress()?;
    let grouping_ms = median_ms(samples, repeats, || portfolio.compress())?;
    let mut grouped = coupons(&portfolio, 100)?;
    let individual = interest(&mut original)?;
    let combined = interest(&mut grouped)?;
    // The 90/360 accrual, euro notionals in thousands and strike grid give
    // quarter-euro increments here, so compare totals before any rounding.
    for ((fixing, before), after) in FIXINGS.into_iter().zip(individual).zip(combined) {
        if !before.is_finite() || before != after {
            return Err(
                format!("Interest at fixing {fixing} differs: {before} vs {after} EUR").into(),
            );
        }
    }
    let original_ms = median_ms(samples, repeats, || interest(&mut original))?;
    let grouped_ms = median_ms(samples, repeats, || interest(&mut grouped))?;
    let report = json!({
        "case": "coupon_aggregation", "samples": samples, "repeats": repeats,
        "original_coupons": original.len(), "grouped_coupons": grouped.len(),
        "median_grouping_ms": grouping_ms,
        "median_original_ms_per_fixing": original_ms / FIXINGS.len() as f64,
        "median_grouped_ms_per_fixing": grouped_ms / FIXINGS.len() as f64,
        "snapshot": {"fixings": FIXINGS, "interest_eur": individual},
    });
    fs::write(&arguments[2], serde_json::to_vec(&report)?)?;
    println!("{report}");
    Ok(())
}
