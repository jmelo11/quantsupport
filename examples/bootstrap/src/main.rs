//! Bootstrap USD and CLP curves under USD collateral and inspect the calibrated nodes.
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use quantsupport::prelude::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct JSONCurveSpecs {
    curve_specs: Vec<CurveConfiguration>,
}

/// Quote tenors can differ from adjusted payment dates. Read dates directly from the curve.
fn print_curve(index: &MarketIndex, element: &DiscountCurveElement) -> Result<()> {
    let curve = element.curve();
    let reference_date = curve.reference_date();
    let day_counter = curve
        .day_counter()
        .ok_or_else(|| QSError::ValueNotSetErr(format!("Day counter for {index}")))?;
    let nodes = curve
        .nodes()
        .ok_or_else(|| QSError::ValueNotSetErr(format!("Nodes for {index}")))?;
    println!("\n{index} calibration inputs (original quote units)");
    if let Some(pillars) = curve.pillars() {
        for (label, quote) in pillars {
            println!("{label:<68} {:>12.6}", quote.value());
        }
    }

    println!("\nNode date     Discount factor   Continuous zero rate ({day_counter:?})");
    for (date, discount) in nodes {
        let factor = discount.value();
        // A continuous zero rate is the forward rate starting on the reference date.
        let zero = if date > reference_date {
            let rate = curve.forward_rate(
                reference_date,
                date,
                Compounding::Continuous,
                Frequency::NoFrequency,
            )?;
            format!("{:.5}%", rate.value() * 100.0)
        } else {
            "N/A".into()
        };
        println!("{date} {factor:>18.8} {zero:>16}");
    }
    println!("\nDiscount factors by tenor from {reference_date}");
    for tenor in ["6M", "4Y", "15Y", "20Y"] {
        let date = reference_date + tenor.parse::<Period>()?;
        let factor = curve.discount_factor(date)?.value();
        println!("  {tenor:>3}  {date}  {factor:.8}");
    }
    Ok(())
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
    let records: QuoteStoreRecords =
        serde_json::from_reader(BufReader::new(File::open(data_dir.join("quotes.json"))?))?;
    let quotes: QuoteStore = records.try_into()?;
    let specs: JSONCurveSpecs = serde_json::from_reader(BufReader::new(File::open(
        data_dir.join("curve_specs.json"),
    )?))?;

    // USD collateral implies SOFR discounting for USD and a cross-currency curve for CLP.
    let policy = BootstrapDiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
    let mut fx_store = FXStore::new();
    fx_store.add_fx_rate(Currency::USD, Currency::CLP, Recorded::new(935.0));
    let bootstrapper =
        MultiCurveBootstrapper::new(specs.curve_specs, policy).with_fx_store(fx_store);
    let curves = bootstrapper.bootstrap(&quotes, Level::Mid)?;
    let mut curves: Vec<_> = curves.iter().collect();
    curves.sort_by_key(|(index, _)| index.to_string());
    for (index, element) in curves {
        print_curve(index, element)?;
    }
    Ok(())
}
