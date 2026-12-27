mod utils;

use std::{collections::HashMap, error::Error, path::Path, result::Result as StdResult};

use quantsupport::prelude::*;

use utils::{load_credit_curve_specs, load_curve_specs, load_quotes, load_vol_specs, read_json};

type ExampleResult<T> = StdResult<T, Box<dyn Error>>;

const CLP_PER_USD: f64 = 900.0;
const USD_NOTIONAL: f64 = 10_000_000.0;

fn market(data_dir: &Path) -> ExampleResult<PricingContext> {
    let quote_store = load_quotes(&data_dir.join("quotes.json"))?;
    let curve_specs = load_curve_specs(&data_dir.join("curve_specs.json"))?;
    let credit_curve_specs = load_credit_curve_specs(&data_dir.join("credit_curve_specs.json"))?;

    // Only bootstrap curves we need: SOFR, ICP, Collateral(CLP, USD) and the
    // TermSOFR3m funding-index curve, bootstrapped from a 3M deposit plus
    // OIS-vs-TermSOFR basis swaps.
    let curve_specs: Vec<_> = curve_specs
        .into_iter()
        .filter(|spec| *spec.market_index() != MarketIndex::ESTR)
        .collect();

    // Volatility inputs: a SOFR caplet surface and an ICP swaption cube. The
    // XVA engine calibrates its LGM sigma schedules against them.
    let (volatility_surfaces, volatility_cubes) =
        load_vol_specs(&data_dir.join("vol_specs.json"))?.into_configurations();

    // FXStore quotes one unit of the base currency (CLP) in USD.
    let mut fx_store = FXStore::new();
    fx_store.add_fx_rate(
        Currency::CLP,
        Currency::USD,
        Recorded::from(1.0 / CLP_PER_USD),
    );

    let mut context = PricingContext::new()
        .with_quote_store(quote_store)
        .with_fx_store(fx_store)
        .with_base_currency(Currency::USD)
        .with_base_index(MarketIndex::SOFR)
        .with_curve_configurations(curve_specs)
        .with_credit_curve_configurations(credit_curve_specs)
        .with_volatility_surface_configurations(volatility_surfaces)
        .with_volatility_cube_configurations(volatility_cubes);
    context.initialize()?;

    Ok(context)
}

fn interest_rate_swap(reference_date: Date) -> ExampleResult<Vec<ContingentClaim>> {
    let swap = MakeSwap::<f64>::default()
        .with_identifier("USD_IRS_5Y".to_string())
        .with_start_date(reference_date)
        .with_maturity_date(reference_date.advance(5, TimeUnit::Years)?)
        .with_fixed_rate(0.0378)
        .with_notional(USD_NOTIONAL)
        .with_rate_definition(RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Semiannual,
        ))
        .with_currency(Currency::USD)
        .with_market_index(MarketIndex::SOFR)
        .with_side(Side::LongReceive)
        .with_fixed_leg_frequency(Frequency::Quarterly)
        .with_floating_leg_frequency(Frequency::Semiannual)
        .build()?;
    let irs_trade = SwapTrade::new(swap, reference_date, USD_NOTIONAL, Side::LongReceive);
    Ok(irs_trade.into_contingent_claims()?)
}

fn cross_currency_swap(reference_date: Date) -> ExampleResult<Vec<ContingentClaim>> {
    // Receive USD SOFR and pay CLP ICP plus 20 bp on the equivalent CLP notional.
    let swap = MakeFloatFloatCrossCurrencySwap::<f64>::default()
        .with_identifier("CLPUSD_XCCY_5Y".to_string())
        .with_start_date(reference_date)
        .with_maturity_date(reference_date.advance(5, TimeUnit::Years)?)
        .with_domestic_notional(USD_NOTIONAL)
        .with_foreign_notional(USD_NOTIONAL * CLP_PER_USD)
        .with_domestic_spread(0.0)
        .with_foreign_spread(0.002)
        .with_domestic_currency(Currency::USD)
        .with_foreign_currency(Currency::CLP)
        .with_domestic_market_index(MarketIndex::SOFR)
        .with_foreign_market_index(MarketIndex::ICP)
        .with_side(Side::LongReceive)
        .with_domestic_leg_frequency(Frequency::Semiannual)
        .with_foreign_leg_frequency(Frequency::Semiannual)
        .build()?;

    Ok(swap.legs().into_contingent_claims("CLPUSD_XCCY_5Y")?)
}

fn portfolio(data_dir: &Path, reference_date: Date) -> ExampleResult<HashMap<String, NettingSet>> {
    // Both trades share one CSA and the same funding spread overlay.
    let mut claims = interest_rate_swap(reference_date)?;
    claims.extend(cross_currency_swap(reference_date)?);
    let csa: CSATerms = read_json(&data_dir.join("csa_terms.json"))?;
    println!(
        "CSA: variation margin = {}, thresholds = {}/{}, MTA = {} {}.",
        csa.variation_margin(),
        csa.counterparty_threshold(),
        csa.own_threshold(),
        csa.minimum_transfer_amount(),
        csa.collateral_currency()
    );
    Ok(HashMap::from([(
        "portfolio".to_string(),
        NettingSet::with_csa_terms(claims, csa),
    )]))
}

fn simulation_config(data_dir: &Path) -> ExampleResult<XVAEngineConfig> {
    // The collateral curve uses ICP's factor with its own FX-implied term structure.
    Ok(read_json(&data_dir.join("xva_config.json"))?)
}

// Diagnostic controls for the Windows smoke test. Default runs retain the
// checked-in monthly grid and Rayon's standard worker placement.
fn run_config(data_dir: &Path) -> ExampleResult<XVAEngineConfig> {
    let mut config = simulation_config(data_dir)?;
    if let Some(grid) = std::env::var_os("QS_CVA_GRID") {
        config = config.with_frequency(grid.to_str().ok_or("invalid grid name")?.parse()?);
    }
    if std::env::var("QS_CVA_MAIN_THREAD").as_deref() == Ok("1") {
        rayon::ThreadPoolBuilder::new()
            .use_current_thread()
            .build_global()?;
    }
    Ok(config)
}

fn main() -> ExampleResult<()> {
    let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
    let config = run_config(&data_dir)?;
    let context = market(&data_dir)?;
    let reference_date = context.quote_store().reference_date();
    println!("Reference date: {reference_date}");
    let mut netting_sets = portfolio(&data_dir, reference_date)?;
    let mut engine = XVAEngine::new(&context, config)?;
    let (result, cs01) = engine.run_with_cs01(&mut netting_sets)?;

    print_adjustments(&result);
    print_sensitivities(&result, &cs01);
    print_profiles(result.cubes());
    Ok(())
}

fn print_adjustments(result: &ExposureResult) {
    println!("\nValuation adjustments (USD):");
    if let Some(xva_values) = result.xva_values() {
        for adjustment in xva_values {
            println!(
                "  {:<12} {:<6} = {:>12.2}",
                adjustment.netting_set(),
                adjustment.measure(),
                adjustment.value()
            );
        }
    }
}

fn print_sensitivities(result: &ExposureResult, cs01: &[CDSSpreadSensitivity]) {
    println!("\nModel input sensitivities (USD per unit):");
    if let Some(sensitivities) = result.sensitivities() {
        let mut sorted: Vec<_> = sensitivities.iter().collect();
        sorted.sort_by(|left, right| left.0.cmp(&right.0));
        let is_credit_or_funding = |label: &str| label.contains(".CVA.") || label.contains(".FVA.");
        for (label, value) in &sorted {
            if !is_credit_or_funding(label) && value.abs() > 1e-10 {
                println!("  {label:<30} = {value:>12.6}");
            }
        }

        println!("\nCredit and funding inputs (USD per unit, fixed system discounts):");
        for (label, value) in &sorted {
            if is_credit_or_funding(label) {
                println!("  {label:<30} = {value:>12.6}");
            }
        }
    }

    println!("\nCVA sensitivity to CDS par spreads (fixed exposure, discounts and recovery):");
    for row in cs01 {
        println!(
            "  {} {} = {:.6} {}/bp",
            row.netting_set(),
            row.quote(),
            row.amount_per_bp(),
            row.currency()
        );
    }
}

fn print_profiles(cubes: &[NPVCube]) {
    println!("\nRaw exposure profile (USD, before variation margin):");
    for cube in cubes {
        let (epe, ene, mean_npv) = cube.exposure_profiles();
        println!("  Netting set: {}", cube.trade_id());
        println!(
            "  {:<8} {:>14} {:>14} {:>14}",
            "Date", "EPE", "ENE", "Mean NPV"
        );
        for (index, date) in cube.dates().iter().enumerate().take(12) {
            println!(
                "  {:<8} {:>14.2} {:>14.2} {:>14.2}",
                date, epe[index], ene[index], mean_npv[index]
            );
        }
        if cube.dates().len() > 12 {
            println!("  ... ({} more dates)", cube.dates().len() - 12);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cds_cs01_matches_rebootstrapped_cva_on_common_paths() -> ExampleResult<()> {
        const QUOTE: &str = "Cds_CORPORATE-A_USD_3Y";
        const BUMP_BP: f64 = 0.1;
        let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let context = market(&data_dir)?;
        let reference_date = context.quote_store().reference_date();
        let mut config = simulation_config(&data_dir)?;
        config = config.with_frequency(Frequency::Semiannual);
        let mut engine = XVAEngine::new(&context, config.clone())?;
        let (result, cs01) = engine.run_with_cs01(&mut portfolio(&data_dir, reference_date)?)?;
        let inputs = result.sensitivities().ok_or("missing input risks")?;
        assert!(inputs
            .iter()
            .any(|(label, _)| label.starts_with("portfolio.CVA.survival_per_unit.")));
        assert!(inputs
            .iter()
            .any(|(label, _)| label.starts_with("portfolio.FVA.derived_forward_spread_per_unit.")));
        assert!(inputs.iter().all(|(label, _)| !label.contains(QUOTE)));
        let projected = cs01
            .iter()
            .find(|row| row.quote() == QUOTE)
            .ok_or("missing 3Y CS01")?;
        assert_eq!(projected.currency(), Currency::USD);
        assert_eq!(projected.netting_set(), "portfolio");

        let bumped_cva = |shift_bp: f64| -> ExampleResult<f64> {
            let mut quotes = context.quote_store().clone();
            let quote = quotes.quote(QUOTE).ok_or("missing CDS quote")?;
            let spread = quote.levels().value(Level::Mid)?;
            quotes.add_quote(Quote::new(
                quote.details().clone(),
                QuoteLevels::with_mid(spread + shift_bp * 1e-4),
            ));
            let mut bumped = context.clone().with_quote_store(quotes);
            bumped.initialize()?;
            let mut engine = XVAEngine::new(&bumped, config.clone())?;
            let result = engine.run(&mut portfolio(&data_dir, reference_date)?)?;
            let cva = result
                .xva_values()
                .unwrap_or_default()
                .iter()
                .find(|row| row.measure() == "CVA" && row.netting_set() == "portfolio")
                .ok_or("missing CVA")?;
            Ok(cva.value())
        };
        let central = (bumped_cva(BUMP_BP)? - bumped_cva(-BUMP_BP)?) / (2.0 * BUMP_BP);
        assert!(central.abs() > 1e-3);
        assert!(
            (central - projected.amount_per_bp()).abs() < 1e-4,
            "central = {central}, projected = {} USD/bp",
            projected.amount_per_bp()
        );
        Ok(())
    }
}
