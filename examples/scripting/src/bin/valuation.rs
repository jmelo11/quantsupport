//! Price four scripted SOFR swap payments and report discount-factor risk.
use std::collections::BTreeMap;

use quantsupport::prelude::*;
use scripting_examples::{discount_curve, reference_date, scripted_swap_events};

struct SwapValuation {
    npv: f64,
    sensitivities: BTreeMap<String, f64>,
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
        scripted_swap_events()?,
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
    let result = scripted_valuation(&mut curve)?;
    println!("Receive-fixed SOFR swap NPV: USD {:.2}", result.npv);
    println!("Discount-factor sensitivities (USD per unit)");
    for (pillar, derivative) in result.sensitivities {
        println!("  {pillar:<12} {derivative:>16.4}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use scripting_examples::{
        pricing_context,
        test_support::{checked_difference, compare_sensitivities, native_swap},
    };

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

    #[test]
    fn zero_volatility_script_matches_swap_price_and_discount_factor_risk() -> Result<()> {
        let mut curve = discount_curve()?;
        let native = native_valuation(&curve)?;
        let scripted = scripted_valuation(&mut curve)?;
        checked_difference("Swap NPV (USD)", native.npv, scripted.npv, 1.0e-8)?;
        compare_sensitivities(&native.sensitivities, &scripted.sensitivities, 1.0e-6)
    }
}
