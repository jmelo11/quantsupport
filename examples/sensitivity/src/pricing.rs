//! Discounted swap valuation under the market's collateral agreement.

use quantsupport::prelude::*;

use crate::output::ProductOutput;

/// Prices the swap and requests its quote risk and future cashflows in one evaluation.
///
/// # Errors
/// Propagates market, valuation and cashflow reporting errors.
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
    ProductOutput::from_valuation(label, trade.legs(), &results, context)
}
