//! Verify swap NPV and derivatives with respect to the SOFR discount factors.
use std::collections::BTreeMap;

use quantsupport::prelude::*;
use scripting_examples::{
    checked_difference, compare_sensitivities, discount_curve, native_swap, pricing_context,
    reference_date,
};

struct SwapValuation {
    npv: f64,
    sensitivities: BTreeMap<String, f64>,
}

fn native_valuation(curve: &DiscountTermStructure<Recorded>) -> Result<SwapValuation> {
    let native_trade: SwapTrade<Recorded> = native_swap()?.into();
    let native_results = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new()
        .evaluate(
            &native_trade,
            &[Request::Value, Request::Sensitivities],
            &pricing_context(curve),
        )?;
    let native_npv = native_results
        .price()
        .ok_or_else(|| QSError::ValueNotSetErr("native swap NPV".to_string()))?;
    let native_sensitivities = native_results
        .sensitivities()
        .ok_or_else(|| QSError::ValueNotSetErr("native swap sensitivities".to_string()))?;

    let labels = native_sensitivities.instrument_keys();
    let amounts = native_sensitivities.exposure();
    let sensitivities: BTreeMap<_, _> = labels
        .iter()
        .cloned()
        .zip(amounts.iter().copied())
        .collect();
    if labels.len() != amounts.len() || sensitivities.len() != labels.len() {
        return Err(QSError::InvalidValueErr(
            "Missing or duplicate native curve pillars".into(),
        ));
    }
    Ok(SwapValuation {
        npv: native_npv,
        sensitivities,
    })
}

/// At zero volatility a single path reproduces deterministic forward rates.
fn scripted_valuation(curve: &mut DiscountTermStructure<Recorded>) -> Result<SwapValuation> {
    let _scope = RecordingScope::new();
    Recording::start();
    curve.register_pillars();
    let rate_model = LgmRateModel::new(Recorded::scalar(0.03), Recorded::zero(), curve);
    let mut model = LgmMarketModel::new(
        Currency::USD,
        MarketIndex::SOFR,
        reference_date(),
        DayCounter::Actual360,
    )
    .with_n_paths(1)
    .with_seed(42);
    model.add_curve_model(MarketIndex::SOFR, rate_model);

    let script = ScriptEngine::new(
        scripting_examples::scripted_swap_events()?,
        reference_date(),
        Currency::USD,
        MarketIndex::SOFR,
    )?;
    let script_results = script.evaluate(&mut model, Some("swap"))?;
    let scripted_npv = *script_results
        .get("swap")
        .ok_or_else(|| QSError::ValueNotSetErr("scripted swap NPV".to_string()))?;
    let scripted_sensitivities: BTreeMap<String, f64> = curve
        .pillars()
        .ok_or_else(|| QSError::ValueNotSetErr("scripted curve pillars".to_string()))?
        .into_iter()
        .map(|(label, pillar)| {
            pillar
                .derivative()
                .map(|derivative| (label, derivative.value()))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    Recording::stop();
    Ok(SwapValuation {
        npv: scripted_npv,
        sensitivities: scripted_sensitivities,
    })
}

fn main() -> Result<()> {
    let mut curve = discount_curve()?;
    let native = native_valuation(&curve)?;
    let scripted = scripted_valuation(&mut curve)?;
    let difference = checked_difference("Swap NPV (USD)", native.npv, scripted.npv, 1.0e-8)?;
    println!("Native swap NPV (USD)   {:.8}", native.npv);
    println!("Scripted swap NPV (USD) {:.8}", scripted.npv);
    println!("Absolute difference     {difference:.3e}");
    println!("\nDiscount-factor sensitivities (USD per unit)");
    compare_sensitivities(&native.sensitivities, &scripted.sensitivities, 1.0e-6)
}
