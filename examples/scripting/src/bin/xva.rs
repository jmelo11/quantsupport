//! Compares the credit valuation adjustment (CVA) and funding valuation adjustment
//! (FVA) for native and scripted versions of a swap. It then reverses one position
//! and places both under one agreement to check that their exposures offset.

use std::collections::BTreeMap;

use quantsupport::{
    core::evaluator::Evaluator,
    prelude::{
        CsaTerms, Currency, EvaluationResults, ExposureResult, Frequency, IntoContingentClaims,
        MarketIndex, NettingPortfolio, NpvCube, PricingContext, QSError, Request, Result, Side,
        XvaEngineConfig, XvaPricer,
    },
};
use scripting_examples::{discount_curve, native_swap, pricing_context, scripted_swap, simulation};

/// Uses USD discounting on SOFR and disables variation margin. The flat credit
/// and funding spreads and the recovery rate apply to the agreement's net exposure.
fn csa_terms() -> CsaTerms {
    CsaTerms {
        collateral_index: MarketIndex::SOFR,
        collateral_currency: Currency::USD,
        variation_margin: false,
        counterparty_threshold: 0.0,
        own_threshold: 0.0,
        minimum_transfer_amount: 0.0,
        credit_spread: 0.01,
        recovery: 0.4,
        funding_spread: 0.005,
        funding_spread_curve: None,
        funding_index: None,
        credit_index: None,
    }
}

fn run_xva(
    context: &PricingContext,
    evaluator: &Evaluator,
    trade: &impl IntoContingentClaims,
) -> Result<EvaluationResults> {
    let mut portfolio = NettingPortfolio::new("swap valuation");
    portfolio.add_netting_set("client", csa_terms())?;
    portfolio.add_trade("client", "swap", trade)?;
    // XVA returns the trade's exposure cube and the agreement's CVA and FVA.
    // Sensitivities returns the raw derivatives of CVA + FVA for this portfolio.
    evaluator.evaluate(&portfolio, &[Request::XVA, Request::Sensitivities], context)
}

/// Expected positive exposure at each date is the path average of max(trade NPV, 0).
fn epe(result: &ExposureResult) -> Result<Vec<f64>> {
    result
        .cubes
        .iter()
        .find(|cube| cube.trade_id == "swap")
        .map(NpvCube::epe)
        .ok_or_else(|| QSError::NotFoundErr("swap exposure cube".to_string()))
}

fn sensitivities(result: &EvaluationResults) -> Result<BTreeMap<String, f64>> {
    let risk = result
        .sensitivities()
        .ok_or_else(|| QSError::ValueNotSetErr("XVA sensitivities".into()))?;
    Ok(risk
        .instrument_keys()
        .iter()
        .cloned()
        .zip(risk.exposure().iter().copied())
        .collect())
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let curve = discount_curve()?;
    let context = pricing_context(&curve);

    let mut evaluator = Evaluator::default();
    // Nonzero rate volatility makes future swap values vary across paths. Reusing
    // the model's seed and quarterly grid gives both trades the same rate scenarios.
    let model = simulation(0.01, 64);
    let config = XvaEngineConfig::new(model, Frequency::Quarterly);
    evaluator.register(XvaPricer::new(config));
    let native = native_swap()?;
    let scripted = scripted_swap(Side::LongReceive)?;
    let native_result = run_xva(&context, &evaluator, &native)?;
    let scripted_result = run_xva(&context, &evaluator, &scripted)?;
    let native_exposure = native_result.exposure().ok_or("missing native XVA")?;
    let scripted_exposure = scripted_result.exposure().ok_or("missing scripted XVA")?;

    // The short script pays exactly what the native swap receives. Each trade
    // still has a nonzero raw cube. Under one agreement their values must sum to
    // zero at every date on every path, before CVA and FVA are calculated.
    let mut hedged = NettingPortfolio::new("offsetting swaps");
    hedged.add_netting_set("client", csa_terms())?;
    hedged.add_trade("client", "native", &native)?;
    hedged.add_trade("client", "short script", &scripted_swap(Side::PayShort)?)?;
    let result = evaluator.evaluate(&hedged, &[Request::XVA, Request::Sensitivities], &context)?;
    let exposure = result.exposure().ok_or("missing hedged exposure")?;
    if exposure.cubes.len() != 2
        || exposure
            .cubes
            .iter()
            .any(|cube| cube.npvs.iter().flatten().all(|value| value.abs() <= 1e-8))
    {
        return Err("expected two nonzero trade exposure cubes".into());
    }
    for (left, right) in exposure.cubes[0]
        .npvs
        .iter()
        .flatten()
        .zip(exposure.cubes[1].npvs.iter().flatten())
    {
        if (left + right).abs() > 1e-8 {
            return Err("offsetting trades must net on every path and date".into());
        }
    }
    if exposure
        .xva_values
        .as_ref()
        .ok_or("missing hedged XVA")?
        .iter()
        .any(|measure| measure.value.abs() > 1e-8)
    {
        return Err("offsetting swaps must have zero net valuation adjustments".into());
    }

    let hedged_risk = result
        .sensitivities()
        .ok_or("missing hedged sensitivities")?;
    if hedged_risk
        .exposure()
        .iter()
        .any(|derivative| derivative.abs() > 1e-8)
    {
        return Err("offsetting swaps must have zero net adjustment sensitivities".into());
    }

    // Return to the standalone positions to compare the holder's expected
    // positive exposure and adjustment sensitivities for each trade.
    let native_epe = epe(native_exposure)?;
    let scripted_epe = epe(scripted_exposure)?;
    let maximum_epe_difference = native_epe
        .iter()
        .zip(&scripted_epe)
        .map(|(native, scripted)| (native - scripted).abs())
        .fold(0.0_f64, f64::max);

    println!("Native swap EPE:     {native_epe:?}");
    println!("Scripted swap EPE:   {scripted_epe:?}");
    println!("Maximum difference:  {maximum_epe_difference:.3e}");

    const EPE_TOLERANCE: f64 = 1.0e-8;
    if maximum_epe_difference > EPE_TOLERANCE {
        return Err(format!(
            "native and scripted swap EPE differ by {maximum_epe_difference}, tolerance is {EPE_TOLERANCE}"
        )
        .into());
    }

    let native_sensitivities = sensitivities(&native_result)?;
    let scripted_sensitivities = sensitivities(&scripted_result)?;
    if native_sensitivities
        .keys()
        .ne(scripted_sensitivities.keys())
    {
        return Err("native and scripted XVA sensitivity sets differ".into());
    }

    println!("\nCombined CVA/FVA sensitivities:");
    println!(
        "  {:<24} {:>18} {:>18} {:>12}",
        "Risk factor", "Native", "Scripted", "Difference"
    );
    let mut maximum_sensitivity_difference = 0.0_f64;
    for (label, native) in &native_sensitivities {
        let scripted = scripted_sensitivities
            .get(label)
            .ok_or_else(|| QSError::NotFoundErr(format!("scripted XVA sensitivity for {label}")))?;
        let difference = (native - scripted).abs();
        maximum_sensitivity_difference = maximum_sensitivity_difference.max(difference);
        println!("  {label:<24} {native:>18.8} {scripted:>18.8} {difference:>12.3e}");
    }

    const SENSITIVITY_TOLERANCE: f64 = 1.0e-8;
    if maximum_sensitivity_difference > SENSITIVITY_TOLERANCE {
        return Err(format!(
            "native and scripted XVA sensitivities differ by {maximum_sensitivity_difference}, tolerance is {SENSITIVITY_TOLERANCE}"
        )
        .into());
    }
    println!(
        "\nEPE aligned within {EPE_TOLERANCE:.0e}; maximum sensitivity difference: {maximum_sensitivity_difference:.3e} (aligned within {SENSITIVITY_TOLERANCE:.0e})"
    );

    Ok(())
}
