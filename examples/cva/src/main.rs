//! Computes the credit valuation adjustment (CVA) and funding valuation adjustment
//! (FVA) for two swaps with one counterparty. Both adjustments use USD exposure
//! after netting and variation margin. The report also shows each trade's exposure.

mod utils;

use std::{error::Error, path::PathBuf, result::Result as StdResult};

use quantsupport::prelude::{
    Compounding, CsaTerms, Currency, DayCounter, Evaluator, Frequency, FxStore, LegsProvider,
    MakeFloatFloatCrossCurrencySwap, MakeInstrument, MakeSwap, MarketIndex, NettingPortfolio,
    PricingContext, RateDefinition, Recorded, Request, Side, SwapTrade, TimeUnit, XvaEngineConfig,
    XvaPricer,
};

use utils::{load_credit_curve_specs, load_curve_specs, load_quotes, load_vol_specs};

fn main() -> StdResult<(), Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let data_dir = manifest_dir.join("data");

    let quote_store = load_quotes(&data_dir.join("quotes.json"))?;
    let ref_date = quote_store.reference_date();
    let curve_specs = load_curve_specs(&data_dir.join("curve_specs.json"))?;
    let credit_curve_specs = load_credit_curve_specs(&data_dir.join("credit_curve_specs.json"))?;

    // The swaps use SOFR, ICP and the curve for USD-collateralized CLP cashflows.
    // FVA also needs the Term SOFR funding curve. ESTR is unused.
    let curve_specs: Vec<_> = curve_specs
        .into_iter()
        .filter(|s| *s.market_index() != MarketIndex::ESTR)
        .collect();

    // SOFR caplet and ICP swaption volatilities determine how much the two
    // interest rates vary across simulated paths.
    let (volatility_surfaces, volatility_cubes) =
        load_vol_specs(&data_dir.join("vol_specs.json"))?.into_configurations();

    println!("Reference date: {ref_date}");

    // The FX store takes USD per CLP. The market quote is 900 CLP per USD.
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

    // The first swap receives 3.78% fixed quarterly and pays SOFR semiannually
    // on USD 10 million. Both legs mature in five years.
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

    // The second swap receives USD SOFR and pays CLP ICP plus 20 basis points.
    // Multiplying the USD notional by 900 gives an equal initial notional in CLP.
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

    // The configuration sets the rate and FX dynamics and the monthly exposure
    // dates. The curve for USD-collateralized CLP payments starts from its own
    // FX-implied discount factors and moves with the calibrated ICP factor.
    let config: XvaEngineConfig =
        serde_json::from_reader(std::fs::File::open(data_dir.join("xva_config.json"))?)?;

    let mut evaluator = Evaluator::default();
    evaluator.register(XvaPricer::new(config));

    // The credit support annex (CSA) sets the margin thresholds and minimum
    // transfer amount. It also selects the counterparty's credit curve for CVA
    // and the funding curve and spread over Term SOFR for FVA.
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
    // XVA returns the raw trade cubes and both adjustments for the agreement.
    // Sensitivities asks how their sum changes with each market or agreement input.
    let valuation =
        evaluator.evaluate(&portfolio, &[Request::XVA, Request::Sensitivities], &ctx)?;
    let result = valuation.exposure().ok_or("missing portfolio exposure")?;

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
    // Pair each derivative with its input label. For a spread quoted as a decimal,
    // multiplying its derivative by 0.0001 estimates the USD effect of one basis point.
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
    // These profiles show each swap before collateral. Positive and negative
    // exposures are averaged separately across paths, so summing the two trades'
    // positive profiles would miss the offsets used in the agreement's CVA.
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
