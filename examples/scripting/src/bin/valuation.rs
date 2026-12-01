//! Prices a USD 10 million receive-fixed, pay-SOFR swap in two forms. The native
//! swap has two legs. The script emits their net coupon each quarter. Both use
//! the same market so their payments, present values and curve sensitivities can be compared.

use std::collections::BTreeMap;

use quantsupport::{
    core::evaluator::Evaluator,
    prelude::{
        Date, DiscountedCashflowPricer, EvaluationResults, QSError, Recorded, Request, Result,
        ScriptedProductPricer, Side, Swap, SwapTrade,
    },
};
use scripting_examples::{discount_curve, native_swap, pricing_context, scripted_swap, simulation};

/// Sums signed, undiscounted USD cashflows by payment date so both trade formats
/// can be compared coupon by coupon.
fn net_payments(result: &EvaluationResults) -> Result<BTreeMap<Date, f64>> {
    let mut amounts = BTreeMap::new();
    for row in result
        .cashflows()
        .ok_or_else(|| QSError::ValueNotSetErr("cashflow report".into()))?
        .rows()
    {
        *amounts.entry(row.payment_date).or_insert(0.0) += row.amount;
    }
    Ok(amounts)
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let context = pricing_context(&discount_curve()?);
    let mut evaluator = Evaluator::default();
    // The evaluator selects the pricer by trade type. Zero rate volatility makes
    // the scripted coupons deterministic, so one path suffices for this comparison.
    evaluator.register(DiscountedCashflowPricer::<
        Swap<Recorded>,
        SwapTrade<Recorded>,
    >::new());
    evaluator.register(ScriptedProductPricer::new(simulation(0.0, 1)));
    let native_trade: SwapTrade<Recorded> = native_swap()?.into();
    // Value discounts the outstanding coupons to today. Cashflows(true) reports
    // their signed future amounts in USD. Sensitivities differentiates the PV.
    let requests = [
        Request::Value,
        Request::Sensitivities,
        Request::Cashflows(true),
    ];
    let native_results = evaluator.evaluate(&native_trade, &requests, &context)?;
    let scripted_results =
        evaluator.evaluate(&scripted_swap(Side::LongReceive)?, &requests, &context)?;
    let native_npv = native_results.price().ok_or("missing native swap value")?;
    let scripted_npv = scripted_results
        .price()
        .ok_or("missing scripted swap value")?;
    let native_sensitivities = native_results
        .sensitivities()
        .ok_or("missing native swap risk")?;
    let script_risk = scripted_results
        .sensitivities()
        .ok_or("missing scripted swap risk")?;
    // Each label identifies one SOFR discount factor. Match by label so both
    // sides of a comparison always refer to the same curve input.
    let scripted_sensitivities: BTreeMap<_, _> = script_risk
        .instrument_keys()
        .iter()
        .cloned()
        .zip(script_risk.exposure().iter().copied())
        .collect();
    let native_payments = net_payments(&native_results)?;
    let scripted_payments = net_payments(&scripted_results)?;
    if native_payments.keys().ne(scripted_payments.keys())
        || native_payments
            .iter()
            .any(|(date, amount)| (amount - scripted_payments[date]).abs() > 1e-8)
    {
        return Err("dated swap payments differ".into());
    }
    let difference = (native_npv - scripted_npv).abs();
    println!("Native swap NPV:     {native_npv:.8}");
    println!("Scripted swap NPV:   {scripted_npv:.8}");
    println!("Absolute difference: {difference:.3e}");

    const TOLERANCE: f64 = 1.0e-8;
    if difference > TOLERANCE {
        return Err(format!(
            "native and scripted swap NPVs differ by {difference}, tolerance is {TOLERANCE}"
        )
        .into());
    }
    println!("Aligned within {TOLERANCE:.0e}: yes");

    if native_sensitivities.instrument_keys().len() != scripted_sensitivities.len() {
        return Err("native and scripted sensitivity sets have different sizes".into());
    }

    println!("\nDiscount-factor sensitivities:");
    println!(
        "  {:<12} {:>18} {:>18} {:>12}",
        "Pillar", "Native", "Scripted", "Difference"
    );
    let mut maximum_sensitivity_difference = 0.0_f64;
    for (label, native) in native_sensitivities
        .instrument_keys()
        .iter()
        .zip(native_sensitivities.exposure())
    {
        let scripted = scripted_sensitivities.get(label).ok_or_else(|| {
            QSError::NotFoundErr(format!("scripted sensitivity for pillar {label}"))
        })?;
        let sensitivity_difference = (native - scripted).abs();
        maximum_sensitivity_difference = maximum_sensitivity_difference.max(sensitivity_difference);
        println!("  {label:<12} {native:>18.8} {scripted:>18.8} {sensitivity_difference:>12.3e}");
    }

    const SENSITIVITY_TOLERANCE: f64 = 1.0e-6;
    if maximum_sensitivity_difference > SENSITIVITY_TOLERANCE {
        return Err(format!(
            "native and scripted sensitivities differ by {maximum_sensitivity_difference}, tolerance is {SENSITIVITY_TOLERANCE}"
        )
        .into());
    }
    println!(
        "Maximum sensitivity difference: {maximum_sensitivity_difference:.3e} (aligned within {SENSITIVITY_TOLERANCE:.0e})"
    );

    Ok(())
}
