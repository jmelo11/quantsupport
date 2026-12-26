# Mortgage valuation

Value a EUR 250,000 mortgage with monthly payments over 30 years.
The [market data](data) are an illustrative snapshot dated 24 February
2026. The example loads historical fixings for the annual EURIBOR resets
and discounts projected receipts on the €STR curve.

## Coupon and repayment choices

The fixed mortgage pays 6%. The floating mortgage resets annually at
12-month EURIBOR plus 100 bp. The mixed mortgage starts with five years
at 4% and then switches to floating. The example also shows the effect
of borrower credit risk, refinancing and a 25% annual conditional
prepayment rate on the lender's projected receipts.

Use `Request::FairRate(0)` to obtain the par fixed coupon or par floating
spread. The output shows both choices of principal schedule. One keeps
the agreed amortization and the other recalculates principal repayments
as the trial coupon changes.

## Funding scenario

A composite curve combines EURIBOR and treasury funding spreads.
The example reports the floating mortgage's cost-of-funds value, its
sensitivity to each funding spread and the change in value when EURIBOR
rises by 100 bp and funding spreads rise by 50 bp.

Run the example from the repository root.

```bash
cargo run -p valuation-loans
```

Return to the [valuation catalog](../README.md).
