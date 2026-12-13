# Exposure simulation

Simulate the future value of four USD and EUR trades with a multi-currency
linear Gaussian Markov (LGM) model, and report the exposure profile of each
trade. The example uses an illustrative market dated 2025-11-11.

Run from the repository root:

```sh
cargo run -p pfe
```

The program rewrites the four `exposure_*.png` plots in this folder.

## Trades

| Identifier | Trade |
| --- | --- |
| `USD_IRS_5Y` | Five-year USD 10 million swap that started six months before the market date, receiving 3.78% fixed and paying SOFR |
| `FX_FWD_EURUSD_1Y` | One-year deliverable forward that buys EUR 5 million at 1.10 USD per EUR |
| `FX_OPT_EURUSD_1Y` | One-year European call on EUR 5 million struck at 1.12 USD per EUR |
| `XCCY_USDEUR_3Y` | Three-year cross-currency swap that exchanges a 3.8% fixed leg on USD 10 million for an ESTR floating leg on EUR 9.2 million |

The swap has coupons that began accruing before the market date, so it reads
past SOFR fixings from `data/fixings.json`.

## Market and model

`data/quotes.json` and `data/curve_specs.json` bootstrap the SOFR and ESTR
curves. `data/vol_specs.json` builds a SOFR caplet volatility surface, which
is used only to calibrate the model.

`data/models.json` configures the simulation:

- The SOFR rate model has a mean reversion of 0.05, and its volatility is
  calibrated to at-the-money caplets from the SOFR surface.
- The ESTR rate model has a mean reversion of 0.03 and a fixed volatility of
  0.008.
- The EUR/USD rate has a spot of 1.08, a lognormal volatility of 8% and a
  correlation of 0.15 with the USD rate.
- The simulation uses 1,000 paths and a fixed seed.

## What the example prints

Each trade is converted into contingent claims and placed in its own netting
set, discounted on SOFR in USD. Exposures are therefore reported per trade,
with no netting between trades. `ExposureEvaluator` values every netting set
on monthly dates over five years.

For each trade the program prints three profiles in USD at every date:

- **EPE**, the expected positive exposure, is the average of the positive part
  of the value.
- **ENE**, the expected negative exposure, is the average of the negative part
  of the value, so it is zero or negative.
- **EE** is the average value, which equals EPE plus ENE.

It then plots the profiles of each trade to `exposure_<identifier>.png`.

The [Claims, exposure and the XVA engine](../../book/src/simulation/exposure.md)
chapter of the Book describes claims, exposure cubes and these profiles. The
[`cva`](../cva/README.md) example adds netting, collateral, and credit and
funding adjustments.
