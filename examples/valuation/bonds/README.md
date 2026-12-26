# Callable bond valuation

Value a six-year USD note with semiannual coupons and two issuer call
windows. The first coupon pays 4.5%. Later coupons pay SOFR plus 60 bp,
floored at zero and capped at 6%. The outstanding principal falls from
USD 1 million to 90% and then 75% of the original amount. The issuer can
call the note at 101 per 100 during the first window and at par during
the second.

## Pricing inputs

The example uses a flat 3% continuously compounded SOFR curve dated
1 January 2025. The Hull–White model has a mean reversion speed of 0.05
per year and an absolute volatility of 0.01. The trade specifies an
option-adjusted spread (OAS) of 75 bp.

The tree and backward Fourier pricers each report the position PV,
OAS and estimated USD P&L for a one-basis-point move in each rate
or spread input.

## Choose a grid

The quick setting uses 12 time steps per year and 128 Fourier points.
The intermediate setting uses 24 and 256. The default uses 96 and 512
and can require several minutes and several GB of memory.

Run one of these commands from the repository root.

```bash
cargo run --release -p valuation-bonds -- --quick
cargo run --release -p valuation-bonds -- --intermediate
cargo run --release -p valuation-bonds
```

Return to the [valuation catalog](../README.md).
