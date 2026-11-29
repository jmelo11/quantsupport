mod utils;

use std::{error::Error, path::PathBuf, result::Result as StdResult};

use quantsupport::prelude::{
    Compounding, CsaTerms, Currency, DayCounter, Evaluator, Frequency, FxStore, LegsProvider,
    MakeFloatFloatCrossCurrencySwap, MakeInstrument, MakeSwap, MarketIndex, NettingPortfolio,
    PricingContext, RateDefinition, Recorded, Request, Side, SwapTrade, TimeUnit, XvaEngineConfig,
    XvaPricer,
};

use utils::{load_credit_curve_specs, load_curve_specs, load_quotes, load_vol_specs};

/// Runs the CVA valuation example and displays adjustments, first risks and exposures.
fn main() -> StdResult<(), Box<dyn Error>> {
    // ── 1. Build PricingContext from market data ────────────────
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let data_dir = manifest_dir.join("data");

    let quote_store = load_quotes(&data_dir.join("quotes.json"))?;
    let ref_date = quote_store.reference_date();
    let curve_specs = load_curve_specs(&data_dir.join("curve_specs.json"))?;
    let credit_curve_specs = load_credit_curve_specs(&data_dir.join("credit_curve_specs.json"))?;

    // Only bootstrap curves we need: SOFR, ICP, Collateral(CLP, USD) and the
    // TermSOFR3m funding-index curve, bootstrapped from a 3M deposit plus
    // OIS-vs-TermSOFR basis swaps.
    let curve_specs: Vec<_> = curve_specs
        .into_iter()
        .filter(|s| *s.market_index() != MarketIndex::ESTR)
        .collect();

    // Volatility inputs: a SOFR caplet surface and an ICP swaption cube. The
    // XVA engine calibrates its LGM sigma schedules against them.
    let (volatility_surfaces, volatility_cubes) =
        load_vol_specs(&data_dir.join("vol_specs.json"))?.into_configurations();

    println!("Reference date: {ref_date}");

    // FX spot: 1 CLP = 1/900 USD  (i.e. 900 CLP per 1 USD)
    let mut fx_store = FxStore::new();
    fx_store.add_fx_rate(Currency::CLP, Currency::USD, Recorded::from(1.0 / 900.0));

    let mut ctx = PricingContext::new()
        .with_quote_store(quote_store)
        .with_fx_store(fx_store)
        .with_base_currency(Currency::USD)
        .with_base_index(MarketIndex::SOFR)
        .with_curve_configurations(curve_specs)
        .with_credit_curve_configurations(credit_curve_specs)
        .with_volatility_surface_configurations(volatility_surfaces)
        .with_volatility_cube_configurations(volatility_cubes);
    ctx.initialize()?;

    println!("Curves bootstrapped (SOFR, ICP, Collateral CLP/USD, TermSOFR3m funding).");
    println!("CORPORATE-A USD credit curve bootstrapped from 1Y, 3Y, 5Y and 10Y CDS quotes.");
    println!("Volatility surface (SOFR caplets) and cube (ICP swaptions) built.");

    // ── 2. Build trades ─────────────────────────────────────────
    let swap = MakeSwap::<f64>::default()
        .with_identifier("USD_IRS_5Y".to_string())
        .with_start_date(ref_date)
        .with_maturity_date(ref_date.advance(5, TimeUnit::Years)?)
        .with_fixed_rate(0.0378)
        .with_notional(10_000_000.0)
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
    let irs_trade = SwapTrade::new(swap, ref_date, 10_000_000.0, Side::LongReceive);
    // Cross-currency float/float swap: receive CLP/ICP, pay USD/SOFR
    let fx_clpusd = 900.0_f64; // 900 CLP per 1 USD
    let xccy = MakeFloatFloatCrossCurrencySwap::<f64>::default()
        .with_identifier("CLPUSD_XCCY_5Y".to_string())
        .with_start_date(ref_date)
        .with_maturity_date(ref_date.advance(5, TimeUnit::Years)?)
        .with_domestic_notional(10_000_000.0)
        .with_foreign_notional(10_000_000.0 * fx_clpusd)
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

    // ── 3. Configure & run XVA engine ───────────────────────────
    // The LGM models for SOFR and ICP are calibrated against the caplet
    // surface and swaption cube constructed in the pricing context. The
    // Collateral(CLP, USD) curve has no free parameters: it sets
    // `"driver": "ICP"`, so it is simulated with the ICP model's factor and
    // calibrated vols on top of its own FX-implied initial term structure
    // (deterministic cross-currency basis).
    let config: XvaEngineConfig =
        serde_json::from_reader(std::fs::File::open(data_dir.join("xva_config.json"))?)?;

    let mut evaluator = Evaluator::default();
    evaluator.register(XvaPricer::new(config));

    // Both trades share the same CSA → single netting set.
    // The client's CSA terms carry the collateral treatment and the
    // credit/funding parameters used for CVA/FVA. FVA spreads combine the
    // OIS-vs-TermSOFR basis implied by the bootstrapped funding curve
    // (`funding_index`) with the bank's own funding spread curve over
    // TermSOFR (`funding_spread_curve`).
    let csa: CsaTerms =
        serde_json::from_reader(std::fs::File::open(data_dir.join("csa_terms.json"))?)?;
    println!(
        "CSA: variation margin = {}, thresholds = {}/{}, MTA = {} {}.",
        csa.variation_margin,
        csa.counterparty_threshold,
        csa.own_threshold,
        csa.minimum_transfer_amount,
        csa.collateral_currency
    );
    let mut portfolio = NettingPortfolio::new("swaps");
    portfolio.add_netting_set("portfolio", csa)?;
    portfolio.add_trade("portfolio", "USD_IRS_5Y", &irs_trade)?;
    portfolio.add_trade("portfolio", "CLPUSD_XCCY_5Y", xccy.legs())?;
    let valuation =
        evaluator.evaluate(&portfolio, &[Request::XVA, Request::Sensitivities], &ctx)?;
    let result = valuation.exposure().ok_or("missing portfolio exposure")?;

    // ── 4. Display results ──────────────────────────────────────
    println!("\nXVA Values:");
    if let Some(ref xva_values) = result.xva_values {
        for v in xva_values {
            println!(
                "  {:<12} {:<6} = {:>12.2}",
                v.netting_set, v.measure, v.value
            );
        }
    }

    println!("\nCurve pillar sensitivities (dXVA/dquote):");
    let risk = valuation
        .sensitivities()
        .ok_or("missing XVA sensitivities")?;
    let entries = risk.instrument_keys().iter().zip(risk.exposure());
    let is_credit = |label: &str| label.contains(".CVA.") || label.contains(".FVA.");
    for (label, value) in entries.clone() {
        if !is_credit(label) && value.abs() > 1e-10 {
            println!("  {label:<30} = {value:>12.6}");
        }
    }

    println!("\nCredit & funding sensitivities:");
    for (label, value) in entries {
        if is_credit(label) {
            println!("  {label:<30} = {value:>12.6}");
        }
    }

    println!("\nRaw exposure profile (pre-margin, from cube):");
    for cube in &result.cubes {
        let epe = cube.epe();
        let ene = cube.ene();
        let ee = cube.ee();
        println!("  Trade: {}", cube.trade_id);
        println!("  {:<8} {:>14} {:>14} {:>14}", "Date", "EPE", "ENE", "EE");
        for (i, d) in cube.dates.iter().enumerate().take(12) {
            println!(
                "  {:<8} {:>14.2} {:>14.2} {:>14.2}",
                d, epe[i], ene[i], ee[i]
            );
        }
        if cube.dates.len() > 12 {
            println!("  ... ({} more dates)", cube.dates.len() - 12);
        }
    }

    Ok(())
}
