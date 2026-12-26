# Hull–White calibration and short-rate paths

Run the example from the repository root.

```sh
cargo run -p hullwhite
```

## Build the market

The example uses SOFR quotes dated 24 February 2026. The curve
[configuration](data/curve_specs.json) selects the instruments used to
bootstrap the discount curve. The [surface configuration](data/vol_specs.json)
selects three-month caplet quotes by expiry and absolute strike. Both
builders use mid quotes from [quotes.json](data/quotes.json).

## Read the calibration report

`SimulationBuilder` calibrates a one-factor Hull–White model and simulates
short rates using the fitted volatility schedule. Call `calibration_quality()`
on the returned simulation element to see each caplet in the calibration.

The nine caplets expire between three months and twelve years. Each has
its own at-the-money strike, equal to the forward rate for that caplet.
The table reports the strike and Black volatility as percentages.
The equivalent sigma is the constant absolute short-rate volatility that
fits that expiry, in decimal rate units per square-root year. The premium
uses the full volatility schedule and a USD 1 million notional.

## Explore the paths

[simulation.json](data/simulation.json) sets mean reversion to 0.10 per
year and uses Actual/365 for model times. The supplied configuration
generates 100 paths with monthly observations over ten years and seed 42.
Change `n_paths` to plot more paths or `seed` to sample another set.

The program writes two charts in the current directory.

- `hw_calibration.png` shows ATM Black volatilities and the continuously
  compounded SOFR zero curve. Dots mark calibration expiries and curve nodes.
- `hw_simulations.png` shows short rates in blue and their sample mean in black.
