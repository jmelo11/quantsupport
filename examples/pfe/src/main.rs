//! Simulate monthly USD exposure for two swaps and a forward, plus an FX call payoff.
mod utils;
use quantsupport::prelude::*;
use std::{collections::HashMap, path::Path};
use utils::{load_fixings, market, read_json, LgmMarketConfig};

type ExampleResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const SWAP_ID: &str = "USD_IRS_5Y";
const FORWARD_ID: &str = "FX_FWD_EURUSD_1Y";
const CALL_ID: &str = "FX_OPT_EURUSD_1Y";
const CROSS_CURRENCY_ID: &str = "XCCY_USDEUR_3Y";
const USD_NOTIONAL: f64 = 10_000_000.0;
const EUR_SWAP_NOTIONAL: f64 = 9_200_000.0;
const EUR_FX_NOTIONAL: f64 = 5_000_000.0;
// The LGM model annualizes projected rates with its own day counter. Match
// it to the floating coupon accruals for both SOFR and €STR.
const MODEL_DAY_COUNTER: DayCounter = DayCounter::Actual360;

/// Receive fixed and pay SOFR. The swap started six months before valuation,
/// so past resets must use historical fixings.
fn seasoned_swap(reference_date: Date) -> ExampleResult<Vec<ContingentClaim>> {
    let start_date = reference_date.advance(-6, TimeUnit::Months)?;
    let swap = MakeSwap::<f64>::default()
        .with_identifier(SWAP_ID.to_string())
        .with_start_date(start_date)
        .with_maturity_date(start_date.advance(5, TimeUnit::Years)?)
        .with_fixed_rate(0.0378)
        .with_notional(USD_NOTIONAL)
        .with_rate_definition(RateDefinition::new(
            MODEL_DAY_COUNTER,
            Compounding::Simple,
            Frequency::Semiannual,
        ))
        .with_currency(Currency::USD)
        .with_market_index(MarketIndex::SOFR)
        .with_floating_day_counter(MODEL_DAY_COUNTER)
        .with_side(Side::LongReceive)
        .with_fixed_leg_frequency(Frequency::Quarterly)
        .with_floating_leg_frequency(Frequency::Semiannual)
        .build()?;
    let swap_trade = SwapTrade::new(swap, start_date, USD_NOTIONAL, Side::LongReceive);

    Ok(swap_trade.into_contingent_claims()?)
}

/// Buy EUR 5 million for USD at 1.10 USD per EUR.
fn fx_forward(reference_date: Date) -> ExampleResult<Vec<ContingentClaim>> {
    let forward = MakeFxForward::default()
        .with_identifier(FORWARD_ID.to_string())
        .with_delivery_date(reference_date.advance(1, TimeUnit::Years)?)
        .with_forward_price(1.10)
        .with_base_currency(Currency::EUR)
        .with_quote_currency(Currency::USD)
        .as_deliverable()
        .build()?;
    let forward_trade =
        FxForwardTrade::new(forward, reference_date, EUR_FX_NOTIONAL, Side::LongReceive);

    Ok(forward_trade.into_contingent_claims()?)
}

/// Long EUR call with a strike of 1.12 USD per EUR.
fn fx_call(reference_date: Date) -> ExampleResult<Vec<ContingentClaim>> {
    let fx_pair = FxPair::new(Currency::EUR, Currency::USD)?;
    let option = MakeFxEuropeanOption::default()
        .with_identifier(CALL_ID.to_string())
        .with_expiry_date(reference_date.advance(1, TimeUnit::Years)?)
        .with_strike(1.12)
        .with_option_type(EuroOptionType::Call)
        .with_base_currency(Currency::EUR)
        .with_quote_currency(Currency::USD)
        .with_pair(fx_pair)
        .build()?;
    let option_trade =
        FxEuropeanOptionTrade::new(option, reference_date, EUR_FX_NOTIONAL, Side::LongReceive);
    Ok(option_trade.into_contingent_claims()?)
}

/// Receive fixed USD coupons and pay floating EUR coupons indexed to €STR.
fn cross_currency_swap(reference_date: Date) -> ExampleResult<Vec<ContingentClaim>> {
    let swap = MakeFixFloatCrossCurrencySwap::<f64>::default()
        .with_identifier(CROSS_CURRENCY_ID.to_string())
        .with_start_date(reference_date)
        .with_maturity_date(reference_date.advance(3, TimeUnit::Years)?)
        .with_domestic_notional(USD_NOTIONAL)
        .with_foreign_notional(EUR_SWAP_NOTIONAL)
        .with_fixed_rate(0.038)
        .with_rate_definition(RateDefinition::new(
            MODEL_DAY_COUNTER,
            Compounding::Simple,
            Frequency::Semiannual,
        ))
        .with_domestic_currency(Currency::USD)
        .with_foreign_currency(Currency::EUR)
        .with_floating_index(MarketIndex::ESTR)
        .with_floating_day_counter(MODEL_DAY_COUNTER)
        .with_side(Side::LongReceive)
        .with_domestic_leg_frequency(Frequency::Semiannual)
        .with_foreign_leg_frequency(Frequency::Quarterly)
        .build()?;
    let swap_trade = FixFloatCrossCurrencySwapTrade::new(
        swap,
        reference_date,
        USD_NOTIONAL,
        EUR_SWAP_NOTIONAL,
        Side::LongReceive,
    );

    Ok(swap_trade.into_contingent_claims()?)
}

fn portfolio(reference_date: Date) -> ExampleResult<HashMap<String, NettingSet>> {
    let trades = [
        (SWAP_ID, seasoned_swap(reference_date)?),
        (FORWARD_ID, fx_forward(reference_date)?),
        (CALL_ID, fx_call(reference_date)?),
        (CROSS_CURRENCY_ID, cross_currency_swap(reference_date)?),
    ];
    let mut netting_sets = HashMap::new();
    for (identifier, claims) in trades {
        let policy = SingleCurveCSADiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
        netting_sets.insert(
            identifier.to_owned(),
            NettingSet::new(claims, Box::new(policy)),
        );
    }
    Ok(netting_sets)
}

fn discount_curve(
    store: &ConstructedElementStore,
    index: MarketIndex,
) -> Result<DiscountTermStructure<f64>> {
    store
        .discount_curve(&index)
        .ok_or_else(|| QSError::NotFoundErr(format!("{index} discount curve")))?
        .to_f64_term_structure(MODEL_DAY_COUNTER)
}

// The FX component borrows the rate models. The curve registry owns separate
// models with the same parameters so we can reuse the calibrated schedule.
fn curve_model<'a>(
    configuration: &ModelConfiguration,
    rates: &LgmRateModel<'_, f64>,
    curve: &'a DiscountTermStructure<f64>,
) -> Result<LgmRateModel<'a, f64>> {
    let ModelConfiguration::Lgm { lambda, .. } = configuration else {
        return Err(QSError::InvalidValueErr(
            "Expected LGM rate parameters".into(),
        ));
    };
    LgmRateModel::new_piecewise(*lambda, rates.sigma_schedule().to_vec(), curve)
}

fn simulate(
    quotes: &QuoteStore,
    store: &ConstructedElementStore,
    config: &LgmMarketConfig,
    fixings: FixingStore,
) -> ExampleResult<ExposureResult> {
    let reference_date = quotes.reference_date();
    let usd_curve = discount_curve(store, MarketIndex::SOFR)?;
    let eur_curve = discount_curve(store, MarketIndex::ESTR)?;
    let usd_config = config.rate_model(&MarketIndex::SOFR)?;
    let eur_config = config.rate_model(&MarketIndex::ESTR)?;
    let usd_rates =
        LgmRateModel::from_configuration(usd_config, &usd_curve, store, quotes, Level::Mid)?;
    let eur_rates =
        LgmRateModel::from_configuration(eur_config, &eur_curve, store, quotes, Level::Mid)?;
    let (fx_volatility, spot, correlation) = config.fx_params(Currency::EUR)?;
    let eur_usd = LgmFxModel::new(&usd_rates, &eur_rates, fx_volatility, spot, correlation);

    let mut model = LgmMarketModel::new(
        Currency::USD,
        MarketIndex::SOFR,
        reference_date,
        MODEL_DAY_COUNTER,
    )
    .with_n_paths(config.n_paths)
    .with_seed(config.seed);
    model.add_curve_model(
        MarketIndex::SOFR,
        curve_model(usd_config, &usd_rates, &usd_curve)?,
    );
    model.add_curve_model(
        MarketIndex::ESTR,
        curve_model(eur_config, &eur_rates, &eur_curve)?,
    );
    // Assume zero cross-currency basis. The collateral curve shares both
    // the initial €STR curve and its stochastic rate factor.
    let collateral = MarketIndex::Collateral(Currency::EUR, Currency::USD);
    model.add_curve_model(
        collateral.clone(),
        curve_model(eur_config, &eur_rates, &eur_curve)?,
    );
    model.set_curve_driver(collateral, MarketIndex::ESTR);
    model.add_fx_model(Currency::EUR, eur_usd);
    model.register_fx_spot_index(
        MarketIndex::FxPair(FxPair::new(Currency::EUR, Currency::USD)?),
        Currency::EUR,
    );

    evaluate(reference_date, &mut model, fixings)
}

fn evaluate(
    reference_date: Date,
    model: &mut LgmMarketModel<'_, f64>,
    fixings: FixingStore,
) -> ExampleResult<ExposureResult> {
    let mut netting_sets = portfolio(reference_date)?;
    let fixing_preprocessor = FixingPreprocessor::new(reference_date, MODEL_DAY_COUNTER, fixings);
    let mut inspector =
        PreprocessorExecutor::new().with_preprocessor(Box::new(fixing_preprocessor));
    inspector.visit(netting_sets.values_mut())?;

    let horizon = reference_date.advance(5, TimeUnit::Years)?;
    let schedule = MakeSchedule::new(reference_date, horizon)
        .with_frequency(Frequency::Monthly)
        .build()?;
    model.set_evaluation_dates(schedule.dates().clone());
    model.set_requests(inspector.requests().to_vec());
    let evaluator = ExposureEvaluator::<f64>::new(schedule.dates().clone(), model);
    let claims = netting_sets
        .iter()
        .map(|(id, set)| (id.clone(), set.claims()))
        .collect();
    Ok(evaluator.evaluate(&claims)?)
}

/// Empirical 95th percentile of positive exposure at each date. Include
/// zero exposure for every path with negative NPV in the rank calculation.
fn pfe_95(cube: &NpvCube) -> ExampleResult<Vec<f64>> {
    let path_count = cube.npvs.len();
    if path_count == 0 || cube.dates.is_empty() {
        return Err("PFE requires at least one path and one date".into());
    }
    for path in &cube.npvs {
        if path.len() != cube.dates.len() || !path.iter().all(|value| value.is_finite()) {
            return Err(format!("Invalid NPV path for {}", cube.trade_id).into());
        }
    }

    // Zero-based index of the nearest rank, ceil(0.95 * path_count).
    let rank = path_count - path_count / 20 - 1;
    let mut exposures = Vec::with_capacity(path_count);
    let mut profile = Vec::with_capacity(cube.dates.len());
    for date_index in 0..cube.dates.len() {
        exposures.clear();
        exposures.extend(cube.npvs.iter().map(|path| path[date_index].max(0.0)));
        let (_, quantile, _) = exposures.select_nth_unstable_by(rank, f64::total_cmp);
        profile.push(*quantile);
    }
    Ok(profile)
}

/// The call claim reads the expiry spot on each simulated path. A positive
/// discounted payoff identifies an exercise path. Earlier exposure would
/// require a conditional option value at each observation date.
fn exercised_calls(cube: &NpvCube) -> ExampleResult<usize> {
    let reference_date = cube.dates.first().ok_or("Missing call valuation date")?;
    let expiry = reference_date.advance(1, TimeUnit::Years)?;
    if !cube.dates.contains(&expiry) || cube.npvs.is_empty() {
        return Err("The call requires simulated paths through its expiry".into());
    }
    let mut exercised = 0;
    for path in &cube.npvs {
        let payoff = *path.first().ok_or("Missing call payoff")?;
        if !payoff.is_finite() || payoff < 0.0 {
            return Err("Invalid discounted long call payoff".into());
        }
        exercised += usize::from(payoff > 0.0);
    }
    Ok(exercised)
}

fn report(cube: &NpvCube, output_dir: &Path) -> ExampleResult<()> {
    if cube.trade_id == CALL_ID {
        println!("\n{CALL_ID} expired in the money on {} of {} simulated paths. Pre-expiry exposure requires conditional repricing.",
            exercised_calls(cube)?, cube.npvs.len());
        return Ok(());
    }

    let pfe = pfe_95(cube)?;
    let (epe, ene, mean_npv) = cube.exposure_profiles();
    println!("\nNetting set {} (USD)", cube.trade_id);
    println!(
        "{:<10} {:>14} {:>14} {:>14} {:>14}",
        "Date", "EPE", "ENE", "Mean NPV", "PFE 95%"
    );
    for (index, date) in cube.dates.iter().enumerate() {
        println!(
            "{date} {:>14.2} {:>14.2} {:>14.2} {:>14.2}",
            epe[index], ene[index], mean_npv[index], pfe[index]
        );
    }
    let plot_path = output_dir.join(format!("exposure_{}.png", cube.trade_id.to_lowercase()));
    cube.plot(plot_path.to_str().ok_or("Invalid UTF-8 plot path")?)?;
    println!("Mean exposure profiles saved to {}", plot_path.display());
    Ok(())
}

fn main() -> ExampleResult<()> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let data_dir = manifest.join("data");
    let (quotes, store) = market(&data_dir)?;
    let fixings = load_fixings(&data_dir.join("fixings.json"))?;
    let config: LgmMarketConfig = read_json(&data_dir.join("models.json"))?;
    println!(
        "Reference date {} | {} paths | seed {}",
        quotes.reference_date(),
        config.n_paths,
        config.seed
    );
    let mut result = simulate(&quotes, &store, &config, fixings)?;
    let output_dir = manifest.join("../../target/pfe");
    std::fs::create_dir_all(&output_dir)?;
    result
        .cubes
        .sort_by(|left, right| left.trade_id.cmp(&right.trade_id));
    for cube in &result.cubes {
        report(cube, &output_dir)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pfe_uses_the_nearest_rank_including_zero_exposures() -> ExampleResult<()> {
        let mut cube = NpvCube {
            trade_id: "swap".into(),
            dates: vec![Date::new(2025, 1, 1), Date::new(2025, 2, 1)],
            npvs: (0..20)
                .map(|path| {
                    vec![
                        f64::from(path) - 10.0,
                        if path == 19 { 100.0 } else { -1.0 },
                    ]
                })
                .collect(),
        };
        // Rank 19 of 20 excludes the largest observation at each date.
        assert_eq!(pfe_95(&cube)?, vec![8.0, 0.0]);
        cube.npvs.push(vec![30.0, 20.0]);
        // Rank 20 of 21 now includes the lower of the two positive February values.
        assert_eq!(pfe_95(&cube)?, vec![9.0, 20.0]);
        Ok(())
    }

    #[test]
    fn call_exercise_uses_discounted_payoff_before_settlement() -> ExampleResult<()> {
        let cube = NpvCube {
            trade_id: CALL_ID.into(),
            dates: vec![Date::new(2025, 1, 1), Date::new(2026, 1, 1)],
            npvs: vec![vec![100.0, 0.0], vec![0.0, 0.0]],
        };
        assert_eq!(exercised_calls(&cube)?, 1);
        Ok(())
    }

    #[test]
    fn pfe_rejects_empty_incomplete_and_nonfinite_paths() {
        let mut cube = NpvCube {
            trade_id: "swap".into(),
            dates: vec![Date::new(2025, 1, 1)],
            npvs: vec![],
        };
        assert!(pfe_95(&cube).is_err());
        cube.npvs.push(vec![]);
        assert!(pfe_95(&cube).is_err());
        cube.npvs[0].push(f64::NAN);
        assert!(pfe_95(&cube).is_err());
    }
}
