# Sensitivity examples

Run these commands from the repository root.

## Risk reprojection and post-bootstrap zero-rate risk

```sh
cargo run -p sensitivity --bin risk-reprojection
```

The self-contained [risk-reprojection example](src/bin/risk-reprojection.rs)
bootstraps an ESTR curve from 1Y and 2Y deposit quotes, then prices a EUR 1 million
18-month receive-fixed OIS. It prints the same trade's NPV and sensitivities in
three bases:

- Original deposit quotes, using `PricingContext`.
- Implied 1Y and 2Y OIS par rates, using `context.reproject_risk(...)`.
- Continuously compounded Actual/365 zero rates at the bootstrapped curve nodes,
  using `context.with_zero_rate_risk(...)`.

The OIS reporting contracts need no stored market observations. Their implied
quotes come from the original curves. The example asserts that all three NPVs
are exactly equal and reports raw derivatives and first-order +1 bp P&L in EUR.
It requires no data files and writes no output files.

The target instrument basket must span the original curve risk. Reprojection
changes the local first-order risk basis while preserving the original pricing
curve and interpolation.

## Multi-curve portfolio risk

```sh
cargo run -p sensitivity
```

The example loads `data/quotes.json` and `data/curve_specs.json`, prices
SOFR, Term SOFR, ICP and cross-currency swaps, and writes curve nodes, cashflows
and sensitivities to `data/qs_results.json`.

Each swap starts two calendar days after the quote date. All four use USD
collateral. For each trade the example discounts the signed payments and
converts CLP to USD at 935 CLP per USD. It checks that their sum matches the
pricer's NPV within one US cent. In the JSON, positive amounts are receipts,
negative amounts are payments and `side` describes the leg. An initial
principal exchange has the opposite sign to that leg's coupons. For floating
payments, `rate` is the resolved index fixing and `spread` is the contractual
margin, both expressed as annual decimals.

`exposure` is the USD derivative per unit of the quoted input. For decimal
rates and spreads, `dv01` is the signed first-order P&L from raising that
quote by 0.0001. Spot FX and forward points have different units, so their
`dv01` is null and the parallel rate total excludes them.
