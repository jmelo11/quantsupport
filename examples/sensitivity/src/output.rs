use std::fs::File;
use std::io::Write;
use std::path::Path;

use quantsupport::prelude::*;
use serde::Serialize;

// ---------------------------------------------------------------------------
// Output data structures (serialised to JSON)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct OutputResults {
    pub reference_date: String,
    pub curves: Vec<CurveOutput>,
    pub products: Vec<ProductOutput>,
}

#[derive(Serialize)]
pub struct CurveOutput {
    pub name: String,
    pub nodes: Vec<CurveNode>,
}

#[derive(Serialize)]
pub struct CurveNode {
    pub date: String,
    pub year_fraction: f64,
    pub discount_factor: f64,
}

#[derive(Serialize)]
pub struct ProductOutput {
    pub label: String,
    pub npv: f64,
    pub sensitivities: Vec<SensitivityEntry>,
    pub cashflows: Vec<CashflowEntry>,
}

#[derive(Serialize)]
pub struct SensitivityEntry {
    pub pillar: String,
    pub exposure: f64,
    pub dv01: Option<f64>,
}

#[derive(Serialize)]
pub struct CashflowEntry {
    pub payment_date: String,
    pub accrual_start: String,
    pub accrual_end: String,
    pub cashflow_type: String,
    pub notional: f64,
    pub rate: Option<f64>,
    pub spread: Option<f64>,
    pub year_fraction: f64,
    pub amount: f64,
    pub currency: String,
    pub side: String,
    pub discount_factor: f64,
}

/// Use the pricer's resolved fixings and signed payments, including principal exchanges.
pub fn extract_cashflows(
    legs: &[Leg<Recorded>],
    table: &CashflowsTable,
    context: &PricingContext,
) -> Result<Vec<CashflowEntry>> {
    let policy = context.csa_policy();
    let curves = context.constructed_elements().discount_curves();
    let mut entries = Vec::new();
    for row in table.rows() {
        let leg = legs
            .get(row.leg_index)
            .ok_or_else(|| QSError::InvalidValueErr("Unknown cashflow leg".into()))?;
        let index = policy.accept(leg)?;
        let element = curves
            .get(&index)
            .ok_or_else(|| QSError::NotFoundErr(format!("Discount curve for {index}")))?;
        let discount_factor = element.curve().discount_factor(row.payment_date)?.value();
        let coupon = row.coupon_details;
        entries.push(CashflowEntry {
            payment_date: row.payment_date.to_string(),
            accrual_start: coupon
                .map_or_else(String::new, |terms| terms.accrual_start().to_string()),
            accrual_end: coupon.map_or_else(String::new, |terms| terms.accrual_end().to_string()),
            cashflow_type: row.kind.to_string(),
            notional: coupon.map_or(row.amount.abs(), |terms| terms.notional().abs()),
            rate: row.fixing.or_else(|| coupon.and_then(CouponDetails::rate)),
            spread: coupon.and_then(CouponDetails::spread),
            year_fraction: row.accrual_period,
            amount: row.amount,
            currency: row.currency.to_string(),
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

pub fn extract_curve_nodes(name: &str, element: &DiscountCurveElement) -> Result<CurveOutput> {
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

pub fn write_results(
    output: &OutputResults,
    path: &Path,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let json = serde_json::to_string_pretty(output)
        .map_err(|e| QSError::InvalidValueErr(e.to_string()))?;
    let mut file = File::create(path)?;
    file.write_all(json.as_bytes())?;
    println!("\n✓ Results written to {}", path.display());
    Ok(())
}
