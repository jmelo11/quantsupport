# SABR swaption smile, valuation and risk

Build a SOFR swaption volatility cube whose smile follows the SABR model, then
read the smile, value swaptions across strikes and report quote risk. The
example uses an illustrative SOFR curve and SABR quotes dated 2026-02-24.

Run from the repository root:

```sh
cargo run -p sabr
cargo test -p sabr
```

## Market inputs

`data/vol_specs.json` configures the cube with
`"smile_model": {"Sabr": {"beta": 0.5, "shift": 0.0}}` and Normal volatilities.
Each node of the cube, an option expiry and an underlying swap tenor, takes
three quotes from `data/quotes.json`:

- the at-the-money (ATM) normal volatility, such as
  `Swaption_USD_SOFR_1Y_5Y_ATM_Normal`;
- the correlation between the forward and its volatility, such as
  `SabrRho_Swaption_USD_SOFR_1Y_5Y`;
- the volatility of volatility, such as `SabrNu_Swaption_USD_SOFR_1Y_5Y`.

The cube has four nodes: 1Y and 5Y expiries on 5Y and 10Y swaps. The exponent
`beta` and the shift are shared by all of them. `data/curve_specs.json`
bootstraps the SOFR curve from a deposit and OIS quotes.

## What the example prints

The first table is the smile of the 1Y into 5Y node. `PricingContext` builds
the cube, and `ClosedFormBlackSwaptionPricer` reports the forward swap rate as
the fair rate of the swaption. The cube solves for the SABR level `alpha` that
reproduces the ATM quote at that forward, so the volatility at a zero offset
equals the quote. The example repeats this step with `SabrShape` and
`SabrParameters` to show the implied `alpha`. Each row then values the
out-of-the-money swaption at its strike with the Bachelier formula: a receiver
below the forward and a payer at or above it.

The second table is the risk of a 2Y into 7Y payer struck 50 basis points
above its forward. This swaption lies between the quoted nodes, so the cube
interpolates the ATM volatility, `rho` and `nu` in expiry and tenor. The
report therefore shows a sensitivity to all twelve SABR quotes and to the
curve quotes. The curve sensitivities include the move of the smile with the
forward swap rate.

Each risk row gives the raw derivative of the value with respect to the quote
and the first-order value change in USD for a customary bump: one basis point
for rates and normal volatilities, and 0.01 for `rho` and `nu`.

The [Volatility markets and model calibration](../../book/src/curves/volatility.md#sabr-smiles)
chapter of the Book describes the configuration, quote layouts and formulas.
