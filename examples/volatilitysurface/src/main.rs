mod utils;

use quantsupport::prelude::*;
use std::path::PathBuf;

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("data/quotes.json");
    let quote_store = utils::load_quotes(&path)?;

    let quote_ids: Vec<String> = quote_store.quotes().keys().cloned().collect();

    println!("Loaded {} caplet vol quotes", quote_ids.len());

    let config = VolatilitySurfaceConfiguration::new(
        MarketIndex::SOFR,
        VolatilityType::Black,
        SmileType::Strike,
        quote_ids,
    );

    let builder = VolatilitySurfaceBuilder::new(vec![config]);
    let surfaces = builder.build(&quote_store, Level::Mid)?;
    let element = surfaces
        .get(&MarketIndex::SOFR)
        .ok_or_else(|| QSError::NotFoundErr("SOFR Black caplet surface".into()))?;

    let surface = element.surface();

    verify_quotes(&*surface, &quote_store)?;
    println!("Reproduced all mid-market Black volatilities within 1e-12.");

    println!("\n{:<12} {:>8} {:>12}", "Expiry", "Strike", "Black Vol");
    println!("{:-<12} {:->8} {:->12}", "", "", "");

    let queries = [
        (Period::new(6, TimeUnit::Months), 0.030),
        (Period::new(1, TimeUnit::Years), 0.035),
        (Period::new(2, TimeUnit::Years), 0.040),
        (Period::new(3, TimeUnit::Years), 0.035),
        (Period::new(5, TimeUnit::Years), 0.030),
        (Period::new(7, TimeUnit::Years), 0.050),
        // interpolated mid-points
        (Period::new(9, TimeUnit::Months), 0.0325),
        (Period::new(4, TimeUnit::Years), 0.045),
    ];

    for (expiry, strike) in &queries {
        let volatility = surface.volatility_from_period(*expiry, *strike)?.value();
        println!(
            "{:<12} {:>7.2}% {:>11.4}%",
            expiry,
            strike * 100.0,
            volatility * 100.0
        );
    }

    println!("\nVolatility type: {:?}", surface.volatility_type());
    println!("Smile type:      {:?}", surface.smile_type());

    Ok(())
}

/// Each input identifies an option expiry and absolute strike for the same 3M tenor.
fn verify_quotes(surface: &dyn VolatilitySurface<Recorded>, store: &QuoteStore) -> Result<()> {
    for (identifier, quote) in store.quotes() {
        let expiry = quote
            .details()
            .option_expiry()
            .ok_or_else(|| QSError::ValueNotSetErr(format!("Expiry for {identifier}")))?;
        let Some(Strike::Absolute(strike)) = quote.details().strike() else {
            return Err(QSError::InvalidValueErr(format!(
                "Expected absolute strike for {identifier}"
            )));
        };
        let expected = quote.levels().value(Level::Mid)?;
        let actual = surface.volatility_from_period(expiry, strike)?.value();
        if !actual.is_finite() || (actual - expected).abs() > 1e-12 {
            return Err(QSError::InvalidValueErr(format!(
                "Black volatility at {expiry}, strike {strike}: {actual}, expected {expected}"
            )));
        }
    }
    Ok(())
}
