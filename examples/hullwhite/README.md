# Hull–White calibration and short-rate paths

Run the example and its regression test from the repository root.

```sh
cargo run -p hullwhite
cargo test -p hullwhite
```

The example bootstraps the USD SOFR discount curve on 24 February 2026.
It uses the mid quotes in [quotes.json](data/quotes.json) and the Black
volatility surface specified in [vol_specs.json](data/vol_specs.json).
[simulation.json](data/simulation.json) sets the mean reversion to 0.10
per year, the day counter to Actual/365 and the seed to 42.

## Caplet prices

Each row represents a three-month caplet struck at its own forward rate.
The nine reset dates range from three months to twelve years and leave gaps
between accrual periods. The premiums therefore describe separate contracts.
The accrual fraction in this calibration is the difference between the two
model times. This convention matters when comparing with an index coupon
that accrues on Actual/360.

The model first fits an equivalent constant short-rate volatility to each
expiry. It then recovers one volatility for each successive interval by
matching the variance at that expiry. Both prices must be within USD 0.01
of the Black target for USD 1 million of notional. Inverting the final
premium must recover the quoted Black volatility within 1e-7 in decimal
units. The Black volatility is relative to the forward. The model volatility
is an absolute short-rate volatility.

## Simulation

The example uses the same fitted schedule for 100 paths on monthly dates
over ten years. The expected terminal short rate equals the initial forward
plus the covariance of the Gaussian factor with its time integral. The
example integrates each volatility interval separately to calculate that
covariance and the variance. The sample mean and unbiased variance must
each be within five standard errors of their analytical values. This
fixed-seed check can detect large simulation errors. It cannot establish
the accuracy of an arbitrary derivative price.

The program writes two PNG files in the current directory. The first,
`hw_calibration.png`, shows the implied and quoted Black volatilities
and the curve's continuously compounded zero rates. The second,
`hw_simulations.png`, shows short rates and their sample mean. The charts
use percentages and the terminal statistics use decimal rates.
