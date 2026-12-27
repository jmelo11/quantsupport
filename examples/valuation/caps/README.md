# Cap and caplet valuation

Use the Black pricers to value a two-year SOFR cap that starts one year
after the market date. The USD 1 million cap has a 4.5% strike and eight
quarterly caplets. The example builds the cap and extracts the first
caplet with its contractual fixing, accrual and payment dates.

The [market data](../../hullwhite/data) contain a SOFR curve and Black
caplet volatility surface dated 24 February 2026. Each pricer reports
a USD present value and sensitivities to the underlying quotes. The
example displays the first-order P&L for each nonzero exposure.

- A one-basis-point rate increase adds 0.0001 to the decimal quote.
- A one-point Black volatility increase adds 0.01, moving 25% to 26%.

Run the example from the repository root.

```bash
cargo run -p valuation-caps
```

Return to the [valuation catalog](../README.md).
