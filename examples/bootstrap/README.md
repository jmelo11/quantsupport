# Curve bootstrapping

Build five discount curves from one set of market quotes: SOFR, Term SOFR 3M,
a corporate bond curve, and two Chilean peso (CLP) curves. The example uses an
illustrative market dated 2026-02-24. A second program reconciles a Euribor 3M
curve against a set of target discount factors.

Run from the repository root:

```sh
cargo run -p bootstrap
cargo run -p bootstrap --bin euribor3m-reconciliation
```

## Multi-curve bootstrap

`data/quotes.json` holds the quotes and `data/curve_specs.json` lists the
quotes that calibrate each curve:

| Curve | Calibration quotes |
| --- | --- |
| `SOFR` | Overnight deposit and overnight index swaps (OIS) from 1Y to 30Y |
| `TermSOFR3m` | 3M deposit and SOFR against Term SOFR basis swaps from 6M to 30Y |
| `OTHER:CORP` | Six semiannual fixed-rate bonds from 1Y to 10Y, quoted by price |
| `COLL:CLP/USD` | USD/CLP forward points from 1M to 6M and CLP fixed against SOFR cross-currency swaps from 1Y to 20Y |
| `ICP` | Deposits and OIS on the Chilean overnight index from 1D to 20Y |

`MultiCurveBootstrapper` builds all five curves in one call. The discount
policy names SOFR as the collateral curve for USD, so USD cashflows are
discounted on SOFR. The `COLL:CLP/USD` curve discounts CLP cashflows that are
collateralized in USD, and it needs the FX spot rate, which the example sets to
935 CLP per USD.

For each curve the program prints one row per calibration quote with the quote,
the discount factor at the pillar date and the continuously compounded
Actual/360 zero rate. Rates are shown in percent, while bond prices and forward
points are shown as quoted. It then prints discount factors at 6M, 4Y, 15Y and
20Y, which the curve interpolates or extrapolates.

## Euribor 3M reconciliation

[`euribor3m-reconciliation`](src/bin/euribor3m-reconciliation.rs) needs no
data files. It bootstraps a Euribor 3M curve from swap par rates at 3M, 6M, 9M
and 1Y, discounted on an ESTR curve, and compares the result with four target
discount factors. Matching a curve built elsewhere requires the same swap
conventions, so the program repeats the bootstrap while changing one convention
at a time:

- the settlement lag: zero, one or two business days;
- the fixed-leg frequency: annual or semiannual;
- the fixed-leg day count: 30/360 or Actual/360;
- discounting on ESTR or on the Euribor curve itself.

Each run prints the target, the discount factor from the reference date, the
discount factor from the swap start date and the difference to the target. For
the annual fixed legs, the program also rebuilds the discount factors with a
closed-form cashflow recursion that uses no interpolation or solver. It stops
with an error if the library and the recursion differ by more than `1e-10`.

The [Calibration and dependent curves](../../book/src/curves/bootstrapping.md)
chapter of the Book describes curve configurations, quote conventions and how
to reproduce a published curve.
