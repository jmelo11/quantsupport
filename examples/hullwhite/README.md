# Hull–White calibration and simulation

Calibrate a Hull–White one-factor short-rate model to SOFR caplet
volatilities, check how well it reprices them, and simulate short-rate paths.
The example uses an illustrative market dated 2026-02-24.

Run from the repository root:

```sh
cargo run -p hullwhite
```

The program writes `hw_simulations.png` and `hw_calibration.png` to the
directory it is run from.

## Inputs

All inputs are JSON files in `data/`:

- `quotes.json` has the SOFR deposit and overnight index swap quotes, and
  caplet Black volatilities at strikes of 3.5%, 4.5% and 5.5% for nine expiries
  from 3M to 12Y.
- `curve_specs.json` and `vol_specs.json` list the quotes that build the SOFR
  curve and the caplet volatility surface.
- `simulation.json` selects the model and the simulation. The mean reversion
  `alpha` is fixed at 0.1. The volatility is calibrated to the SOFR surface
  with an at-the-money (ATM) basket, which uses one ATM caplet per expiry. The
  simulation has 100 paths, a fixed seed, and monthly steps over ten years.

## What the example prints

The program bootstraps the SOFR curve, builds the volatility surface and
calibrates the model. It then prints two tables:

- **Calibration quality** has one row per calibration caplet with the market
  volatility, the Black volatility implied by the model price, both prices and
  the absolute price error.
- **ATM cap prices** adds up the model prices of the calibration caplets in
  expiry order.

The Monte Carlo simulation is built from `simulation.json` with
`SimulationBuilder`. `hw_simulations.png` shows the simulated short-rate paths.
`hw_calibration.png` compares market and model caplet volatilities and shows
the bootstrapped SOFR zero curve.

The [Stochastic models and simulation](../../book/src/simulation/monte-carlo.md)
chapter of the Book describes the model and its configuration.
