use quantsupport::prelude::*;

use crate::curves::CLP_PER_USD;
use crate::output::{extract_cashflows, CashflowEntry, ProductOutput, SensitivityEntry};

pub fn price_product<I, T>(
    label: &str,
    trade: &T,
    context: &PricingContext,
) -> Result<ProductOutput>
where
    I: Instrument,
    T: LegsProvider<Recorded> + Trade<I> + Send + Sync,
{
    let mut pricer = DiscountedCashflowPricer::<I, T>::new();
    pricer.set_discount_policy(Box::new(context.csa_policy()));
    let requests = [
        Request::Value,
        Request::Sensitivities,
        Request::Cashflows(true),
    ];
    let results = pricer.evaluate(trade, &requests, context)?;
    let npv = results
        .price()
        .ok_or_else(|| QSError::ValueNotSetErr("Swap NPV".into()))?;
    let risk = results
        .sensitivities()
        .ok_or_else(|| QSError::ValueNotSetErr("Swap sensitivities".into()))?;
    let table = results
        .cashflows()
        .ok_or_else(|| QSError::ValueNotSetErr("Swap cashflows".into()))?;
    let cashflows = extract_cashflows(trade.legs(), table, context)?;
    check_usd_npv(label, npv, &cashflows)?;

    let sensitivities = risk
        .instrument_keys()
        .iter()
        .zip(risk.exposure())
        .map(|(pillar, &exposure)| SensitivityEntry {
            pillar: pillar.clone(),
            exposure,
            dv01: rate_dv01(pillar, exposure),
        })
        .collect::<Vec<_>>();
    print_product_summary(label, npv, &sensitivities);
    Ok(ProductOutput {
        label: label.to_string(),
        npv,
        sensitivities,
        cashflows,
    })
}

/// Each payment is in its original currency. Reconcile to the reported USD value within one cent.
fn check_usd_npv(label: &str, npv: f64, cashflows: &[CashflowEntry]) -> Result<()> {
    let mut discounted_usd = 0.0;
    for payment in cashflows {
        let local_pv = payment.amount * payment.discount_factor;
        discounted_usd += match payment.currency.as_str() {
            "USD" => local_pv,
            "CLP" => local_pv / CLP_PER_USD,
            currency => {
                return Err(QSError::InvalidValueErr(format!(
                    "Missing USD conversion for {currency}"
                )))
            }
        };
    }
    let difference = (discounted_usd - npv).abs();
    if !difference.is_finite() || difference > 0.01 {
        return Err(QSError::InvalidValueErr(format!(
            "{label}: discounted payments {discounted_usd} USD differ from NPV {npv} USD"
        )));
    }
    Ok(())
}

/// Only decimal rates and spreads in this market admit a parallel +1 bp shock.
fn rate_dv01(pillar: &str, exposure: f64) -> Option<f64> {
    let quote_kind = pillar.split('_').next()?;
    match quote_kind {
        "FixedRateDeposit" | "OIS" | "BasisSwap" | "FixFloatCrossCurrencySwap" => {
            Some(exposure * 1e-4)
        }
        _ => None,
    }
}

fn print_product_summary(label: &str, npv: f64, sensitivities: &[SensitivityEntry]) {
    println!("\n{label}: NPV = {npv:.2} USD");
    println!(
        "  {:<52} {:>14} {:>16}",
        "Pillar", "dV/dq (USD)", "+1 bp P&L (USD)"
    );
    let mut total_dv01 = 0.0;
    for entry in sensitivities {
        let pnl = entry
            .dv01
            .map_or_else(|| "N/A".into(), |value| format!("{value:.2}"));
        println!(
            "  {:<52} {:>14.4} {:>16}",
            entry.pillar, entry.exposure, pnl
        );
        if let Some(value) = entry.dv01 {
            total_dv01 += value;
        }
    }
    println!("  Parallel +1 bp (rates and spreads): {total_dv01:.2} USD");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_decimal_rates_and_spreads_are_bumped_by_one_basis_point() {
        assert_eq!(rate_dv01("OIS_USD_SOFR_5Y", -20_000.0), Some(-2.0));
        assert_eq!(rate_dv01("USD/CLP", 20_000.0), None);
        assert_eq!(
            rate_dv01("FxForward_USDCLP_1Y_AnchorForwardPoints", 20_000.0),
            None
        );
    }
}
