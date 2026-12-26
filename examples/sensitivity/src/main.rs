//! Price four swaps under a common USD collateral agreement.
mod curves;
mod output;
mod pricing;

use quantsupport::prelude::*;

use curves::{load_market, CLP_PER_USD};
use output::{extract_curve_nodes, OutputResults, ProductOutput};
use pricing::price_product;

struct SwapTerms {
    identifier: &'static str,
    label: &'static str,
    index: MarketIndex,
    currency: Currency,
    notional: f64,
    fixed_rate: f64,
}

/// Receive a semiannual fixed coupon and pay the floating index quarterly.
fn price_swap(
    context: &PricingContext,
    start: Date,
    maturity: Date,
    terms: SwapTerms,
) -> Result<ProductOutput> {
    let rate_definition = RateDefinition::new(
        DayCounter::Actual360,
        Compounding::Simple,
        Frequency::Semiannual,
    );
    let swap = MakeSwap::<Recorded>::default()
        .with_identifier(terms.identifier.into())
        .with_start_date(start)
        .with_maturity_date(maturity)
        .with_fixed_rate(terms.fixed_rate)
        .with_notional(terms.notional)
        .with_rate_definition(rate_definition)
        .with_currency(terms.currency)
        .with_market_index(terms.index)
        .with_side(Side::LongReceive)
        .with_fixed_leg_frequency(Frequency::Semiannual)
        .with_floating_leg_frequency(Frequency::Quarterly)
        .build()?;
    let trade = SwapTrade::new(swap, start, terms.notional, Side::LongReceive);
    price_product::<Swap<Recorded>, _>(terms.label, &trade, context)
}

/// Set equal USD and CLP principal values at spot, then exchange quarterly coupons.
fn price_cross_currency_swap(
    context: &PricingContext,
    start: Date,
    maturity: Date,
) -> Result<ProductOutput> {
    let usd_notional = 10_000_000.0;
    let clp_notional = usd_notional * CLP_PER_USD;

    let swap = MakeFloatFloatCrossCurrencySwap::<Recorded>::default()
        .with_identifier("XCCY_CLP_ICP_SOFR_USD_5Y".to_string())
        .with_start_date(start)
        .with_maturity_date(maturity)
        .with_domestic_notional(clp_notional)
        .with_foreign_notional(usd_notional)
        .with_domestic_spread(0.0050)
        .with_domestic_currency(Currency::CLP)
        .with_foreign_currency(Currency::USD)
        .with_domestic_market_index(MarketIndex::ICP)
        .with_foreign_market_index(MarketIndex::SOFR)
        .with_side(Side::LongReceive)
        .with_domestic_leg_frequency(Frequency::Quarterly)
        .with_foreign_leg_frequency(Frequency::Quarterly)
        .build()?;

    let trade = FloatFloatCrossCurrencySwapTrade::new(
        swap,
        start,
        clp_notional,
        usd_notional,
        Side::LongReceive,
    );
    price_product::<FloatFloatCrossCurrencySwap<Recorded>, FloatFloatCrossCurrencySwapTrade<Recorded>>(
        "Cross-Currency Swap CLP/USD 5Y (receive CLP ICP + 50 bp, pay USD SOFR)",
        &trade,
        context,
    )
}

/// Value three single-currency swaps and one cross-currency swap under USD collateral.
fn price_swaps(context: &PricingContext) -> Result<Vec<ProductOutput>> {
    let reference_date = context.evaluation_date();
    let start = reference_date + "2D".parse::<Period>()?;
    let maturity = start + "5Y".parse::<Period>()?;
    let swaps = [
        SwapTerms {
            identifier: "USD_SOFR_IRS_5Y",
            label: "SOFR OIS 5Y Swap",
            index: MarketIndex::SOFR,
            currency: Currency::USD,
            notional: 10_000_000.0,
            fixed_rate: 0.0378,
        },
        SwapTerms {
            identifier: "USD_TermSOFR3m_IRS_5Y",
            label: "TermSOFR3m 5Y Swap",
            index: MarketIndex::TermSOFR3m,
            currency: Currency::USD,
            notional: 10_000_000.0,
            fixed_rate: 0.04,
        },
        SwapTerms {
            identifier: "CLP_ICP_OIS_5Y",
            label: "CLP ICP OIS 5Y Swap (USD collateral)",
            index: MarketIndex::ICP,
            currency: Currency::CLP,
            notional: 5_000_000_000.0,
            fixed_rate: 0.044,
        },
    ];
    let mut products = Vec::new();
    for terms in swaps {
        products.push(price_swap(context, start, maturity, terms)?);
    }
    products.push(price_cross_currency_swap(context, start, maturity)?);

    Ok(products)
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let data_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
    let context = load_market(&data_dir)?;
    let reference_date = context.evaluation_date();
    println!("Reference date: {reference_date}");
    let products = price_swaps(&context)?;

    let mut curves = Vec::new();
    for (index, element) in context.constructed_elements().discount_curves() {
        curves.push(extract_curve_nodes(&index.to_string(), element)?);
    }
    curves.sort_by(|left, right| left.name.cmp(&right.name));
    let results = OutputResults {
        reference_date: reference_date.to_string(),
        curves,
        products,
    };
    output::write_results(&results, &data_dir.join("qs_results.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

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
        let data_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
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
