# Cap and caplet valuation

Price a single SOFR caplet and a quarterly cap strip with the Black pricers.
The example uses illustrative curves and a Black caplet surface dated
2026-02-24 and prints raw quote derivatives.

The USD 1 million cap runs from year one to year three at a 4.5% strike.
The first caplet uses the strip's actual dates. The tests price all eight
quarterly caplets individually and compare their sum to the cap premium.
A one-point Black volatility move is 0.01 in decimal units. A one-basis-point
rate move is 0.0001.

Run from the repository root:

```bash
cargo run -p valuation-caps
```

Return to the [valuation catalog](../README.md).
