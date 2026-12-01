//! Simulates four USD and EUR positions and reports a separate exposure profile
//! for each. On every monthly date the remaining payments are valued in USD along
//! each market path. The resulting trade values are used for the tables and plots.

mod utils;
use quantsupport::prelude::*;
use std::collections::HashMap;
use utils::{
    bootstrap_curves, extract_f64_curve, load_curve_specs, load_fixings, load_model_config,
    load_quotes, load_vol_specs,
};

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let dc = DayCounter::Actual365;

    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let data_dir = manifest_dir.join("data");

    let quote_store = load_quotes(&data_dir.join("quotes.json"))?;
    let ref_date = quote_store.reference_date();
    let curve_specs = load_curve_specs(&data_dir.join("curve_specs.json"))?;

    println!("Reference date : {ref_date}");

    // SOFR and ESTR quotes determine today's USD and EUR discount curves.
    // The simulation starts from those curves on the quotes' reference date.
    let curves = bootstrap_curves(&quote_store, curve_specs)?;

    let sofr_elem = curves
        .get(&MarketIndex::SOFR)
        .expect("SOFR curve not found");
    let estr_elem = curves
        .get(&MarketIndex::ESTR)
        .expect("ESTR curve not found");

    let usd_curve = extract_f64_curve(sofr_elem, ref_date, 35)?;
    let eur_curve = extract_f64_curve(estr_elem, ref_date, 35)?;
    println!("SOFR and ESTR curves bootstrapped.");

    let fixing_store = load_fixings(&data_dir.join("fixings.json"))?;
    println!("Loaded SOFR fixings for fixing resolution.");

    let model_config = load_model_config(&data_dir.join("models.json"))?;
    println!("Loaded LGM model configuration from models.json.");

    // SOFR caplet quotes determine the USD rate volatility used on future paths.
    let vol_specs = load_vol_specs(&data_dir.join("vol_specs.json"))?;
    let surfaces = VolatilitySurfaceBuilder::new(vol_specs.volatility_surfaces)
        .build(&quote_store, Level::Mid)?;

    let mut store = ConstructedElementStore::default();
    for (index, element) in &curves {
        store
            .discount_curves_mut()
            .insert(index.clone(), element.clone());
    }
    for (index, element) in surfaces {
        store.volatility_surfaces_mut().insert(index, element);
    }
    println!("Built SOFR caplet vol surface for LGM calibration.");

    // The five-year USD swap receives 3.78% fixed and pays SOFR. It started
    // six months ago, so some SOFR observations are known at the valuation date.
    let irs_start = ref_date.advance(-6, TimeUnit::Months)?;
    let swap = MakeSwap::<f64>::default()
        .with_identifier("USD_IRS_5Y".to_string())
        .with_start_date(irs_start)
        .with_maturity_date(irs_start.advance(5, TimeUnit::Years)?)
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
        .build()
        .expect("Failed to build swap");
    let irs_trade = SwapTrade::new(swap, irs_start, 10_000_000.0, Side::LongReceive);

    // The forward commits the holder to buy EUR 5 million at USD 1.10 per euro.
    let fx_fwd = MakeFxForward::default()
        .with_identifier("FX_FWD_EURUSD_1Y".to_string())
        .with_delivery_date(ref_date.advance(1, TimeUnit::Years)?)
        .with_forward_price(1.10)
        .with_base_currency(Currency::EUR)
        .with_quote_currency(Currency::USD)
        .as_deliverable()
        .build()
        .expect("Failed to build FX forward");
    let fxfwd_trade = FxForwardTrade::new(fx_fwd, ref_date, 5_000_000.0, Side::LongReceive);

    // The call gives the holder the right to buy EUR 5 million at USD 1.12 per euro.
    let fx_pair = FxPair::new(Currency::EUR, Currency::USD)?;
    let fx_spot_index: MarketIndex = MarketIndex::FxPair(fx_pair);
    let fx_opt = MakeFxEuropeanOption::default()
        .with_identifier("FX_OPT_EURUSD_1Y".to_string())
        .with_expiry_date(ref_date.advance(1, TimeUnit::Years)?)
        .with_strike(1.12)
        .with_option_type(EuroOptionType::Call)
        .with_base_currency(Currency::EUR)
        .with_quote_currency(Currency::USD)
        .with_pair(fx_pair)
        .build()
        .expect("Failed to build FX option");
    let fxopt_trade = FxEuropeanOptionTrade::new(fx_opt, ref_date, 5_000_000.0, Side::LongReceive);

    // The cross-currency swap receives USD fixed and pays EUR floating at ESTR.
    let xccy = MakeFixFloatCrossCurrencySwap::<f64>::default()
        .with_identifier("XCCY_USDEUR_3Y".to_string())
        .with_start_date(ref_date)
        .with_maturity_date(ref_date.advance(3, TimeUnit::Years)?)
        .with_domestic_notional(10_000_000.0)
        .with_foreign_notional(9_200_000.0)
        .with_fixed_rate(0.038)
        .with_rate_definition(RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Semiannual,
        ))
        .with_domestic_currency(Currency::USD)
        .with_foreign_currency(Currency::EUR)
        .with_floating_index(MarketIndex::ESTR)
        .with_side(Side::LongReceive)
        .with_domestic_leg_frequency(Frequency::Semiannual)
        .with_foreign_leg_frequency(Frequency::Quarterly)
        .build()
        .expect("Failed to build cross-currency swap");
    let xccy_trade = FixFloatCrossCurrencySwapTrade::new(
        xccy,
        ref_date,
        10_000_000.0,
        9_200_000.0,
        Side::LongReceive,
    );

    // Each claim describes one payment and how to value it on a path. The trade
    // ID keeps coupons, redemptions and FX payments together in the output.
    let irs_claims = irs_trade.into_contingent_claims(&irs_trade.instrument().identifier())?;
    let fxfwd_claims =
        fxfwd_trade.into_contingent_claims(&fxfwd_trade.instrument().identifier())?;
    let fxopt_claims =
        fxopt_trade.into_contingent_claims(&fxopt_trade.instrument().identifier())?;
    let xccy_claims = xccy_trade.into_contingent_claims(&xccy_trade.instrument().identifier())?;

    let irs_n = irs_claims.len();
    let fxfwd_n = fxfwd_claims.len();
    let fxopt_n = fxopt_claims.len();
    let xccy_n = xccy_claims.len();

    println!("Claims: IRS={irs_n}, FxFwd={fxfwd_n}, FxOpt={fxopt_n}, Xccy={xccy_n}",);

    // Give each trade its own netting set so its exposure can be read separately.
    // All four use the same USD collateral discounting convention.
    let make_policy = || {
        Box::new(SingleCurveCSADiscountPolicy::new(
            MarketIndex::SOFR,
            Currency::USD,
        ))
    };

    let mut netting_sets: HashMap<String, NettingSet> = HashMap::new();
    netting_sets.insert(
        "USD_IRS_5Y".to_string(),
        NettingSet::new(irs_claims, make_policy()),
    );
    netting_sets.insert(
        "FX_FWD_EURUSD_1Y".to_string(),
        NettingSet::new(fxfwd_claims, make_policy()),
    );
    netting_sets.insert(
        "FX_OPT_EURUSD_1Y".to_string(),
        NettingSet::new(fxopt_claims, make_policy()),
    );
    netting_sets.insert(
        "XCCY_USDEUR_3Y".to_string(),
        NettingSet::new(xccy_claims, make_policy()),
    );

    // The running swap has past SOFR observations. Resolve available fixings
    // before collecting the discount, rate and FX observations needed on each path.
    let fixing_pp = FixingPreprocessor::new(ref_date, DayCounter::Actual360, fixing_store);
    let mut inspector = PreprocessorExecutor::new().with_preprocessor(Box::new(fixing_pp));
    inspector.visit(netting_sets.values_mut());

    let requests: Vec<_> = inspector.requests().to_vec();

    // Calibrate SOFR rate volatility to the caplet surface. ESTR uses fixed
    // model parameters. EUR/USD converts euro cashflows into the reporting currency.
    let n_paths: usize = model_config.n_paths;
    let sofr_model = model_config.rate_model(&MarketIndex::SOFR)?;
    let estr_model = model_config.rate_model(&MarketIndex::ESTR)?;
    let (eur_fx_vol, eur_fx_spot, eur_fx_rho) = model_config.fx_params(Currency::EUR)?;

    let build_usd_rate = || {
        LgmRateModel::from_configuration(sofr_model, &usd_curve, &store, &quote_store, Level::Mid)
    };
    let build_eur_rate = || {
        LgmRateModel::from_configuration(estr_model, &eur_curve, &store, &quote_store, Level::Mid)
    };

    // Rate model instances for FX model references (kept alive in scope)
    let usd_rate_fx = build_usd_rate()?;
    let eur_rate_fx = build_eur_rate()?;
    let eur_fx = LgmFxModel::new(
        &usd_rate_fx,
        &eur_rate_fx,
        eur_fx_vol,
        eur_fx_spot,
        eur_fx_rho,
    );

    // Separate instances for the curve models (moved into the market model)
    let usd_rate = build_usd_rate()?;
    let eur_rate = build_eur_rate()?;
    let eur_rate_coll = build_eur_rate()?;
    println!(
        "SOFR LGM sigma schedule ({} calibrated pillars): {:?}",
        usd_rate.sigma_schedule().len(),
        usd_rate
            .sigma_schedule()
            .iter()
            .map(|(t, s)| (format!("{t:.2}y"), format!("{:.4}", s)))
            .collect::<Vec<_>>()
    );

    let mut model = LgmMarketModel::new(Currency::USD, MarketIndex::SOFR, ref_date, dc)
        .with_n_paths(n_paths)
        .with_seed(model_config.seed);

    model.add_curve_model(MarketIndex::SOFR, usd_rate);
    model.add_curve_model(MarketIndex::ESTR, eur_rate);
    model.add_curve_model(
        MarketIndex::Collateral(Currency::EUR, Currency::USD),
        eur_rate_coll,
    );
    model.add_fx_model(Currency::EUR, eur_fx);
    // Register EUR/USD FX spot index for the FX option
    model.register_fx_spot_index(fx_spot_index, Currency::EUR);

    // A common monthly grid covers all four maturities. Settled trades have
    // zero remaining value on later dates.
    let max_maturity = ref_date.advance(5, TimeUnit::Years)?;
    let schedule = MakeSchedule::new(ref_date, max_maturity)
        .with_frequency(Frequency::Monthly)
        .build()
        .expect("Failed to build evaluation schedule");
    let dates = schedule.dates().clone();

    model.set_evaluation_dates(dates.clone());
    model.set_requests(requests);

    println!(
        "Running ExposureEvaluator with {n_paths} paths over {} monthly dates...",
        dates.len()
    );

    let evaluator = ExposureEvaluator::<f64>::new(dates.clone(), &model);

    // Value each trade's remaining claims on the same simulated market paths.
    // Each output cube holds USD values for one trade by date and path.
    let trades_map: HashMap<String, &[_]> = netting_sets
        .iter()
        .map(|(id, ns)| (id.clone(), ns.claims()))
        .collect();

    let result = evaluator.evaluate(&trades_map)?;
    println!("Evaluation complete.");

    // At each date, EPE averages max(value, 0) across all paths and ENE averages
    // min(value, 0). ENE retains its negative sign, so EPE + ENE gives mean value (EE).
    let times: Vec<f64> = dates
        .iter()
        .map(|d| dc.year_fraction(ref_date, *d))
        .collect();

    for cube in &result.cubes {
        let epe = cube.epe();
        let ene = cube.ene();
        let ee = cube.ee();
        println!("\nTrade: {}", cube.trade_id);
        println!("{:<8} {:>14} {:>14} {:>14}", "Time", "EPE", "ENE", "EE");
        for (i, t) in times.iter().enumerate() {
            println!(
                "{:<8.2} {:>14.2} {:>14.2} {:>14.2}",
                t, epe[i], ene[i], ee[i]
            );
        }
    }

    // Each chart shows the three exposure averages through the trade's expiry.
    let example_dir = &manifest_dir;
    for cube in &result.cubes {
        let filename = format!("exposure_{}.png", cube.trade_id.to_lowercase());
        let plot_path = example_dir.join(&filename);
        cube.plot(plot_path.to_str().unwrap())?;
        println!("Plot saved: {}", plot_path.display());
    }

    Ok(())
}
