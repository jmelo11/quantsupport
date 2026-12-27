# Scripted payments and valuation

These examples show how to write payments as dated events, value them with
a rate model and use them in a netting set. Run the commands from the
repository root.

## Price a receive-fixed swap

```sh
cargo run -p scripting-examples --bin valuation
```

The [event builder](src/lib.rs) creates four quarterly payments over one year.
At each accrual start, `RateIndex` reads SOFR for the quarter and `cvg`
calculates the Actual/360 accrual fraction. The `pays` statement schedules
the net payment at the end of the quarter. The position receives 3.5% fixed
and pays floating on USD 10 million. Dates are unadjusted.

The [valuation example](src/bin/valuation.rs) passes the event stream to
`ScriptEngine`. The LGM model has zero volatility, so one path suffices.
The output gives the swap's USD present value and its derivative with
respect to each SOFR discount factor. A discount factor is dimensionless.
Multiply each derivative by the change in that factor to estimate USD P&L.

## Calculate exposure and valuation adjustments

```sh
cargo run -p scripting-examples --bin xva
```

The [XVA example](src/bin/xva.rs) turns the same events into a
`ScriptedProduct` and places its contingent claims in a USD netting set.
The model generates 1,000 paths with quarterly observation dates and a
fixed seed. The agreement uses a 1% credit spread, 40% recovery, a 0.5%
funding spread and no variation margin.

The first table reports mean positive exposure (EPE), signed mean negative
exposure (ENE) and mean net value (EE) in USD at each date. The next lines
show the credit and funding valuation adjustments (CVA and FVA) and the
sensitivity of their sum per unit change in each input.

## Script a callable stepped-coupon bond

```sh
cargo run -p scripting-examples --bin stepped-coupon-bond
```

The [bond example](src/bin/stepped-coupon-bond.rs) starts with USD 100 face,
pays a fixed coupon and returns USD 20 of principal in 2026. Later coupons
pay SOFR plus 50 bp with a 0% floor and 6% cap. The model annualizes forward
rates on Actual/365. The script converts them to Actual/360 before applying
the spread and limits.

After the 2027 coupon, the issuer can redeem the outstanding USD 80 at 70%
of par. The script pays USD 56 if the remaining payments are worth more
than that amount on the call date. The `alive` variable controls whether
later payments are scheduled. This example uses zero volatility, so the
future resets are already known when the issuer decides.

## Tests

Run the numerical tests separately with `cargo test -p scripting-examples`.
The test modules cover swap valuation and risk, exposure profiles, valuation
adjustments and payment order on the bond's call date.
