use std::{cell::RefCell, rc::Rc};

use quantsupport::prelude::*;

/// Build a 5-year receive-fixed / pay-floating vanilla USD swap.
fn create_swap(fixed_rate: f64) -> Result<SwapTrade<Recorded>> {
    let start_date = Date::new(2024, 1, 15);
    let maturity_date = Date::new(2029, 1, 15);
    let notional = 10_000_000.0;

    let rate_definition = RateDefinition::new(
        DayCounter::Actual360,
        Compounding::Simple,
        Frequency::Semiannual,
    );

    let swap = MakeSwap::<Recorded>::default()
        .with_identifier("USD_IRS_5Y".to_string())
        .with_start_date(start_date)
        .with_maturity_date(maturity_date)
        .with_fixed_rate(fixed_rate)
        .with_notional(notional)
        .with_rate_definition(rate_definition)
        .with_currency(Currency::USD)
        .with_market_index(MarketIndex::SOFR)
        .with_side(Side::LongReceive) // receive fixed, pay floating
        .with_fixed_leg_frequency(Frequency::Semiannual)
        .with_floating_leg_frequency(Frequency::Semiannual)
        .build()?;

    Ok(SwapTrade::new(
        swap,
        start_date,
        notional,
        Side::LongReceive,
    ))
}

/// Build a pricing context backed by a flat SOFR discount curve at 3.0%.
fn create_pricing_context() -> PricingContext {
    let evaluation_date = Date::new(2024, 1, 15);
    let discount_rate = 0.03; // 3.0% flat curve

    // -- Discount curve (flat forward) --
    let curve_definition = RateDefinition::new(
        DayCounter::Actual360,
        Compounding::Continuous,
        Frequency::Annual,
    );
    let discount_curve = FlatForwardTermStructure::new(
        evaluation_date,
        Recorded::from(discount_rate),
        curve_definition,
    )
    .with_pillar_label("SOFR_flat".to_string());

    let mut constructed_elements = ConstructedElementStore::default();
    constructed_elements.discount_curves_mut().insert(
        MarketIndex::SOFR,
        DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(discount_curve))),
    );

    // -- Quote / Fixing stores (empty for this example) --
    let quote_store = QuoteStore::new(evaluation_date);
    let fixing_store = FixingStore::default();

    PricingContext::new()
        .with_quote_store(quote_store)
        .with_fixing_store(fixing_store)
        .with_base_currency(Currency::USD)
        .with_constructed_elements(constructed_elements)
}

/// Rebuild the receive-fixed swap at the solved coupon and check that its NPV is zero.
fn main() -> Result<()> {
    let context = create_pricing_context();
    let trade = create_swap(0.03)?;
    let pricer = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new();
    let requests = [
        Request::Value,
        Request::FairRate(0),
        Request::Cashflows(true),
        Request::Sensitivities,
    ];
    let results = pricer.evaluate(&trade, &requests, &context)?;
    let price = results
        .price()
        .ok_or_else(|| QSError::ValueNotSetErr("Swap NPV".into()))?;
    let fair_rate = results
        .fair_rate()
        .ok_or_else(|| QSError::ValueNotSetErr("Fixed leg par rate".into()))?;
    let repriced = pricer.evaluate(&create_swap(fair_rate)?, &[Request::Value], &context)?;
    let residual = repriced
        .price()
        .ok_or_else(|| QSError::ValueNotSetErr("Par swap NPV".into()))?;
    if !residual.is_finite() || residual.abs() > 1e-6 {
        return Err(QSError::InvalidValueErr(format!(
            "Par swap residual {residual} USD"
        )));
    }
    println!("Swap NPV = {price:.2} USD");
    println!(
        "Par coupon = {:.6}%, repriced NPV = {residual:.8} USD",
        fair_rate * 100.0
    );

    let risk = results
        .sensitivities()
        .ok_or_else(|| QSError::ValueNotSetErr("Swap sensitivities".into()))?;
    for (pillar, derivative) in risk.instrument_keys().iter().zip(risk.exposure()) {
        println!(
            "{pillar}: dV/dq = {derivative:.4} USD, +1 bp P&L = {:.2} USD",
            derivative * 1e-4
        );
    }

    let cashflows = results
        .cashflows()
        .ok_or_else(|| QSError::ValueNotSetErr("Swap cashflows".into()))?;
    println!("\nDate         Type                 Signed amount");
    for row in cashflows.rows() {
        println!(
            "{}   {:<22} {:>14.2} {}",
            row.payment_date,
            row.kind.as_str(),
            row.amount,
            row.currency
        );
    }
    Ok(())
}
