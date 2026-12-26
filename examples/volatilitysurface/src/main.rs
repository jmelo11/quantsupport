//! Build a SOFR caplet surface and query Black volatility by expiry and strike.

mod utils;

use quantsupport::prelude::*;

type ExampleResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// All input quotes refer to three-month caplets. Only expiry and strike vary.
fn build_surface(quotes: &QuoteStore) -> Result<VolatilitySurfaceElement> {
    let config = VolatilitySurfaceConfiguration::new(
        MarketIndex::SOFR,
        VolatilityType::Black,
        SmileType::Strike,
        quotes.quotes().keys().cloned().collect(),
    );
    VolatilitySurfaceBuilder::new(vec![config])
        .build(quotes, Level::Mid)?
        .remove(&MarketIndex::SOFR)
        .ok_or_else(|| QSError::NotFoundErr("SOFR Black caplet surface".into()))
}

fn main() -> ExampleResult<()> {
    let quotes = utils::load_quotes()?;
    let element = build_surface(&quotes)?;
    let surface = element.surface();
    println!(
        "{} SOFR caplet quotes on {}",
        quotes.quotes().len(),
        quotes.reference_date()
    );

    // The API takes decimal strikes and returns decimal annualized volatilities.
    println!("\n{:<12} {:>8} {:>12}", "Expiry", "Strike", "Black Vol");
    println!("{:-<12} {:->8} {:->12}", "", "", "");

    let queries = [
        (Period::new(6, TimeUnit::Months), 0.030),
        (Period::new(1, TimeUnit::Years), 0.035),
        (Period::new(2, TimeUnit::Years), 0.040),
        (Period::new(3, TimeUnit::Years), 0.035),
        (Period::new(5, TimeUnit::Years), 0.030),
        (Period::new(7, TimeUnit::Years), 0.050),
        // The last two queries interpolate between quoted expiries.
        (Period::new(9, TimeUnit::Months), 0.0325),
        (Period::new(4, TimeUnit::Years), 0.045),
    ];

    for (expiry, strike) in queries {
        let volatility = surface.volatility_from_period(expiry, strike)?.value();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplied_surface_recovers_every_mid_quote() -> ExampleResult<()> {
        let quotes = utils::load_quotes()?;
        let element = build_surface(&quotes)?;
        let surface = element.surface();
        for (identifier, quote) in quotes.quotes() {
            let expiry = quote
                .details()
                .option_expiry()
                .ok_or_else(|| format!("Missing expiry for {identifier}"))?;
            let Some(Strike::Absolute(strike)) = quote.details().strike() else {
                return Err(format!("Expected absolute strike for {identifier}").into());
            };
            let expected = quote.levels().value(Level::Mid)?;
            let actual = surface.volatility_from_period(expiry, strike)?.value();
            assert!(
                (actual - expected).abs() <= 1e-12,
                "{identifier}: {actual} vs {expected}"
            );
        }
        Ok(())
    }
}
