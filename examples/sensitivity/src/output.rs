//! USD swap values, signed cashflows and changes in value for a one-basis-point rate move.

use std::{error::Error, fs::File, io::Write, path::Path};

use quantsupport::prelude::*;
use serde::Serialize;

#[derive(Serialize)]
struct OutputResults {
    reference_date: String,
    curves: Vec<CurveOutput>,
    products: Vec<ProductOutput>,
}

#[derive(Serialize)]
struct CurveOutput {
    name: String,
    nodes: Vec<CurveNode>,
}

#[derive(Serialize)]
struct CurveNode {
    date: String,
    year_fraction: f64,
    discount_factor: f64,
}

/// USD present value, quote sensitivities and contractual payments of one swap.
/// Each payment retains its own currency and the sign of its cashflow.
#[derive(Serialize)]
pub struct ProductOutput {
    label: String,
    npv: f64,
    sensitivities: Vec<SensitivityEntry>,
    cashflows: Vec<CashflowEntry>,
}

/// Raw USD derivative per unit of quote and the signed change for a one-basis-point rise.
#[derive(Serialize)]
struct SensitivityEntry {
    pillar: String,
    exposure: f64,
    dv01: Option<f64>,
}

#[derive(Serialize)]
struct CashflowEntry {
    payment_date: String,
    accrual_start: String,
    accrual_end: String,
    cashflow_type: String,
    notional: f64,
    rate: Option<f64>,
    spread: Option<f64>,
    year_fraction: f64,
    amount: f64,
    currency: String,
    side: String,
    discount_factor: f64,
}

impl ProductOutput {
    /// Pairs the resolved payments with their discount factors and reports sensitivity
    /// to a one-basis-point increase for quotes expressed as decimal rates or spreads.
    ///
    /// # Errors
    /// Returns an error when the valuation omits a requested measure, a leg cannot
    /// be identified or the discount curve cannot supply a payment-date factor.
    pub fn from_valuation(
        label: &str,
        legs: &[Leg<Recorded>],
        results: &EvaluationResults,
        context: &PricingContext,
    ) -> Result<Self> {
        let npv = results
            .price()
            .ok_or_else(|| QSError::ValueNotSetErr("Swap NPV".into()))?;
        let risk = results
            .sensitivities()
            .ok_or_else(|| QSError::ValueNotSetErr("Swap sensitivities".into()))?;
        let table = results
            .cashflows()
            .ok_or_else(|| QSError::ValueNotSetErr("Swap cashflows".into()))?;
        let cashflows = extract_cashflows(legs, table, context)?;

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
        Ok(Self {
            label: label.to_string(),
            npv,
            sensitivities,
            cashflows,
        })
    }

    /// Prints the USD present value and the contribution from each quote to the rate shock.
    pub fn print_summary(&self) {
        println!("\n{}: NPV = {:.2} USD", self.label, self.npv);
        println!(
            "  {:<52} {:>14} {:>16}",
            "Pillar", "dV/dq (USD)", "+1 bp P&L (USD)"
        );
        let mut total_dv01 = 0.0;
        for entry in &self.sensitivities {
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

/// Use the pricer's resolved fixings and signed payments, including principal exchanges.
fn extract_cashflows(
    legs: &[Leg<Recorded>],
    table: &CashflowsTable,
    context: &PricingContext,
) -> Result<Vec<CashflowEntry>> {
    let policy = context.csa_policy();
    let curves = context.constructed_elements().discount_curves();
    let mut entries = Vec::new();
    for row in table.rows() {
        let leg = legs
            .get(row.leg_index())
            .ok_or_else(|| QSError::InvalidValueErr("Unknown cashflow leg".into()))?;
        let index = policy.accept(leg)?;
        let element = curves
            .get(&index)
            .ok_or_else(|| QSError::NotFoundErr(format!("Discount curve for {index}")))?;
        let discount_factor = element.curve().discount_factor(row.payment_date())?.value();
        let coupon = row.coupon_details();
        entries.push(CashflowEntry {
            payment_date: row.payment_date().to_string(),
            accrual_start: coupon
                .map_or_else(String::new, |terms| terms.accrual_start().to_string()),
            accrual_end: coupon.map_or_else(String::new, |terms| terms.accrual_end().to_string()),
            cashflow_type: row.kind().to_string(),
            notional: coupon.map_or(row.amount().abs(), |terms| terms.notional().abs()),
            rate: row
                .fixing()
                .or_else(|| coupon.and_then(CouponDetails::rate)),
            spread: coupon.and_then(CouponDetails::spread),
            year_fraction: row.accrual_period(),
            amount: row.amount(),
            currency: row.currency().to_string(),
            side: match leg.side() {
                Side::LongReceive => "Receive",
                Side::PayShort => "Pay",
            }
            .into(),
            discount_factor,
        });
    }
    Ok(entries)
}

fn extract_curve_nodes(name: &str, element: &DiscountCurveElement) -> Result<CurveOutput> {
    let curve = element.curve();
    let day_counter = curve
        .day_counter()
        .ok_or_else(|| QSError::ValueNotSetErr(format!("Day counter for {name}")))?;
    let nodes = curve
        .nodes()
        .ok_or_else(|| QSError::ValueNotSetErr(format!("Nodes for {name}")))?;
    let nodes = nodes
        .into_iter()
        .map(|(date, discount_factor)| CurveNode {
            date: date.to_string(),
            year_fraction: day_counter.year_fraction(curve.reference_date(), date),
            discount_factor: discount_factor.value(),
        })
        .collect();
    Ok(CurveOutput {
        name: name.to_string(),
        nodes,
    })
}

/// Writes the swap results and the market's discount curves to JSON in curve-name order.
///
/// # Errors
/// Returns an error if a curve omits its nodes or day counter, or if the
/// report cannot be serialized or written.
pub fn write_results(
    context: &PricingContext,
    products: Vec<ProductOutput>,
    path: &Path,
) -> std::result::Result<(), Box<dyn Error>> {
    let mut curves = Vec::new();
    for (index, element) in context.constructed_elements().discount_curves() {
        curves.push(extract_curve_nodes(&index.to_string(), element)?);
    }
    curves.sort_by(|left, right| left.name.cmp(&right.name));
    let output = OutputResults {
        reference_date: context.evaluation_date().to_string(),
        curves,
        products,
    };
    let json = serde_json::to_string_pretty(&output)?;
    let mut file = File::create(path)?;
    file.write_all(json.as_bytes())?;
    println!("\n✓ Results written to {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{error::Error, path::Path};

    use super::{rate_dv01, ProductOutput};
    use crate::{
        curves::{load_market, CLP_PER_USD},
        price_swaps,
    };

    type TestResult = std::result::Result<(), Box<dyn Error>>;

    #[test]
    fn only_decimal_rates_and_spreads_are_bumped_by_one_basis_point() {
        assert_eq!(rate_dv01("OIS_USD_SOFR_5Y", -20_000.0), Some(-2.0));
        assert_eq!(rate_dv01("USD/CLP", 20_000.0), None);
        assert_eq!(
            rate_dv01("FxForward_USDCLP_1Y_AnchorForwardPoints", 20_000.0),
            None
        );
    }

    fn check_discounted_payments(product: &ProductOutput) -> TestResult {
        let mut discounted_usd = 0.0;
        for payment in &product.cashflows {
            let local_pv = payment.amount * payment.discount_factor;
            discounted_usd += match payment.currency.as_str() {
                "USD" => local_pv,
                "CLP" => local_pv / CLP_PER_USD,
                currency => return Err(format!("Missing USD conversion for {currency}").into()),
            };
        }
        assert!(
            (discounted_usd - product.npv).abs() <= 0.01,
            "{}: discounted payments {discounted_usd} USD differ from NPV {} USD",
            product.label,
            product.npv
        );

        Ok(())
    }

    fn check_cross_currency_coupons(swap: &ProductOutput) -> TestResult {
        for (currency, direction, spread) in [("CLP", 1.0, 0.005), ("USD", -1.0, 0.0)] {
            let coupons = swap.cashflows.iter().filter(|row| {
                row.currency == currency && row.cashflow_type == "FloatingRateCoupon"
            });
            let mut count = 0;
            for coupon in coupons {
                let fixing = coupon.rate.ok_or("Missing floating rate")?;
                assert_eq!(coupon.spread, Some(spread));
                let expected =
                    direction * coupon.notional * (fixing + spread) * coupon.year_fraction;
                assert!(
                    (coupon.amount - expected).abs() < 0.01,
                    "{currency} coupon on {}",
                    coupon.payment_date
                );
                count += 1;
            }
            assert_eq!(count, 20, "{currency} quarterly payments");
        }
        Ok(())
    }

    #[test]
    fn swap_values_match_discounted_payments_and_signed_cross_currency_coupons() -> TestResult {
        let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let context = load_market(&data_dir)?;
        let products = price_swaps(&context)?;
        for product in &products {
            check_discounted_payments(product)?;
        }
        let swap = products
            .iter()
            .find(|product| {
                ["CLP", "USD"].iter().all(|currency| {
                    product
                        .cashflows
                        .iter()
                        .any(|payment| payment.currency == *currency)
                })
            })
            .ok_or("missing USD/CLP swap")?;
        check_cross_currency_coupons(swap)
    }
}
