//! Black cap and caplet valuation. Run: cargo run -p valuation-caps

use quantsupport::prelude::*;

type ExampleResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(serde::Deserialize)]
struct CurveFile {
    curve_specs: Vec<CurveConfiguration>,
}

#[derive(serde::Deserialize)]
struct VolatilityFile {
    volatility_surfaces: Vec<VolatilitySurfaceConfiguration>,
}

const NOTIONAL: f64 = 1_000_000.0;
const STRIKE: f64 = 0.045;

fn load_market() -> ExampleResult<PricingContext> {
    // These illustrative inputs are also used by the Python caps walkthrough.
    let records: QuoteStoreRecords =
        serde_json::from_str(include_str!("../../../hullwhite/data/quotes.json"))?;
    let curves: CurveFile =
        serde_json::from_str(include_str!("../../../hullwhite/data/curve_specs.json"))?;
    let volatilities: VolatilityFile =
        serde_json::from_str(include_str!("../../../hullwhite/data/vol_specs.json"))?;
    let mut context = PricingContext::new()
        .with_quote_store(records.try_into()?)
        .with_curve_configurations(curves.curve_specs)
        .with_volatility_surface_configurations(volatilities.volatility_surfaces)
        .with_base_currency(Currency::USD)
        .with_base_index(MarketIndex::SOFR);
    context.initialize()?;

    Ok(context)
}

/// The two-year strip starts one year after the market date.
fn quarterly_cap(reference: Date) -> Result<CapFloor> {
    let fixing = reference.advance(1, TimeUnit::Years)?;
    MakeCapFloor::default()
        .with_identifier("USD-CAP-1Y-3Y".into())
        .with_start_date(fixing)
        .with_maturity_date(reference.advance(3, TimeUnit::Years)?)
        .with_strike(STRIKE)
        .with_notional(NOTIONAL)
        .with_currency(Currency::USD)
        .with_market_index(MarketIndex::SOFR)
        .with_cap_floor_type(CapFloorType::Cap)
        .with_frequency(Frequency::Quarterly)
        .build()
}

/// Use the first contract in the strip to preserve its fixing, accrual and payment dates.
fn evaluate_caplet_and_cap() -> ExampleResult<(EvaluationResults, EvaluationResults)> {
    let context = load_market()?;
    let reference = context.evaluation_date();
    let cap = quarterly_cap(reference)?;
    let caplet = cap
        .caplet_floorlets()
        .first()
        .ok_or_else(|| QSError::ValueNotSetErr("First caplet".into()))?
        .clone();
    let caplet_trade = CapletFloorletTrade::new(caplet, reference, NOTIONAL, Side::LongReceive);
    let cap_trade = CapFloorTrade::new(cap, reference, NOTIONAL, Side::LongReceive);
    let requests = [Request::Value, Request::Sensitivities];
    let caplet_result =
        ClosedFormBlackCapletPricer::new().evaluate(&caplet_trade, &requests, &context)?;
    let cap_result = ClosedFormBlackCapPricer::new().evaluate(&cap_trade, &requests, &context)?;
    Ok((caplet_result, cap_result))
}

/// Displays prices and quote sensitivities for a SOFR caplet and cap.
///
/// # Errors
/// Propagates market construction and pricing errors, or a missing price result.
fn main() -> ExampleResult<()> {
    let (caplet_result, cap_result) = evaluate_caplet_and_cap()?;
    let caplet_pv = caplet_result
        .price()
        .ok_or_else(|| QSError::ValueNotSetErr("Caplet value".into()))?;
    let cap_pv = cap_result
        .price()
        .ok_or_else(|| QSError::ValueNotSetErr("Cap value".into()))?;
    println!(
        "Illustrative SOFR market as of {}",
        caplet_result.evaluation_date()
    );
    println!("Single caplet PV: USD {caplet_pv:.4}");
    println!("Quarterly cap PV: USD {cap_pv:.4}");
    for (name, result) in [("Caplet", caplet_result), ("Cap", cap_result)] {
        let risk = result
            .sensitivities()
            .ok_or_else(|| QSError::ValueNotSetErr(format!("{name} sensitivities")))?;
        println!("\n{name} quote risk (derivative per unit quote):");
        for (pillar, derivative) in risk.instrument_keys().iter().zip(risk.exposure()) {
            println!("  {pillar:<70} {derivative:>12.4}");
        }
    }
    println!("\nScale rate derivatives by 1e-4 for +1bp P&L; Black volatility derivatives by 0.01 for +1 vol point.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eight separately valued caplets must reproduce the premium of the complete strip.
    #[test]
    fn quarterly_cap_equals_sum_of_component_premiums() -> ExampleResult<()> {
        let context = load_market()?;
        let reference = context.evaluation_date();
        let cap = quarterly_cap(reference)?;
        assert_eq!(cap.caplet_floorlets().len(), 8);
        let mut sum = 0.0;
        for caplet in cap.caplet_floorlets() {
            let trade =
                CapletFloorletTrade::new(caplet.clone(), reference, NOTIONAL, Side::LongReceive);
            let result =
                ClosedFormBlackCapletPricer::new().evaluate(&trade, &[Request::Value], &context)?;
            sum += result
                .price()
                .ok_or_else(|| QSError::ValueNotSetErr("Caplet price".into()))?;
        }
        let trade = CapFloorTrade::new(cap, reference, NOTIONAL, Side::LongReceive);
        let result =
            ClosedFormBlackCapPricer::new().evaluate(&trade, &[Request::Value], &context)?;
        let premium = result
            .price()
            .ok_or_else(|| QSError::ValueNotSetErr("Cap premium".into()))?;
        assert!(
            (premium - sum).abs() < 1e-6,
            "cap {premium} USD, strip {sum} USD"
        );
        Ok(())
    }

    /// Checks that the example's multi-period cap is worth more than its first caplet.
    #[test]
    fn cap_value_exceeds_its_positive_first_caplet() -> ExampleResult<()> {
        let (caplet, cap) = evaluate_caplet_and_cap()?;
        let caplet_pv = caplet
            .price()
            .ok_or_else(|| QSError::ValueNotSetErr("Caplet value".into()))?;
        let cap_pv = cap
            .price()
            .ok_or_else(|| QSError::ValueNotSetErr("Cap value".into()))?;
        assert!(caplet_pv > 0.0);
        assert!(cap_pv > caplet_pv);
        Ok(())
    }
}
