# Swap valuation

This example values a five-year receive-fixed USD swap against a flat SOFR
curve and reports cashflows and rate sensitivities. The illustrative market
is dated 15 January 2024.

The fixed coupon accrues at 3% simple Actual/360. The flat curve uses
3% continuous compounding with the same day count. These conventions give
different interest amounts over a semiannual period. The example solves
for the par coupon and checks the rebuilt swap has zero NPV within
USD 0.000001. Cashflows are signed from the fixed receiver’s perspective.

Run from the repository root:

```bash
cargo run -p valuation-swaps
```

Return to the [valuation catalog](../README.md).
