# Swap valuation

Use `DiscountedCashflowPricer` to value a five-year USD swap that receives
3% fixed and pays floating on USD 10 million. Both legs pay semiannually.
The illustrative market is dated 15 January 2024.

A single `evaluate` call requests the position NPV, the fixed leg's par
coupon, signed cashflows and rate sensitivities. The fixed coupon uses
simple Actual/360 interest. The flat SOFR curve uses 3% continuous
compounding and the same day count. Because the compounding conventions
differ, the par coupon differs from the quoted flat rate.

The output shows the estimated USD change in PV for a one-basis-point
rise in the flat curve. Receipts are positive and payments are negative
from the fixed receiver's perspective.

Run the example from the repository root.

```bash
cargo run -p valuation-swaps
```

Return to the [valuation catalog](../README.md).
