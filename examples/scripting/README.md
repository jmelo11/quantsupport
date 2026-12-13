# Scripting examples

Three programs write a product in the payoff scripting language and check it
against the same product built as a native instrument. They need no data
files.

Run from the repository root:

```sh
cargo run -p scripting-examples --bin valuation
cargo run -p scripting-examples --bin xva
cargo run -p scripting-examples --bin steppedcouponbond
```

Each program prints both results and their difference, and stops with an error
if the difference exceeds its tolerance.

## The swap used by `valuation` and `xva`

[`src/lib.rs`](src/lib.rs) defines a one-year USD 10 million swap that starts
on 2025-01-01, receives 3.5% fixed and pays SOFR every quarter on unadjusted
dates. It also defines a SOFR discount curve with five discount-factor pillars
labelled `SOFR.0M` to `SOFR.12M`.

The scripted version has one event per quarter. The first event also sets
`fixed_rate` to 0.035. Each event reads the accrual fraction and the SOFR rate
of the period, and pays the net coupon at the end of the period:

```text
accrual = cvg("2025-01-01", "2025-04-01", "Actual360");
floating_rate = RateIndex("SOFR", "2025-01-01", "2025-04-01");
swap pays 10000000 * (fixed_rate - floating_rate) * accrual on "2025-04-01";
```

## `valuation`

`Evaluator` values the native swap with `DiscountedCashflowPricer` and the
scripted trade with `ScriptedProductPricer`. The script uses a linear Gaussian
Markov (LGM) model with zero volatility and one path. The program checks that
the net payments on each date and the two present values agree within `1e-8`.
It also compares the sensitivity to each discount-factor pillar within `1e-6`.

## `xva`

Both versions of the swap are valued with `XvaPricer` using the same 64 paths
on quarterly dates. The LGM rate model has a mean reversion of 0.05, a
volatility of 0.01 and a fixed seed.
The netting set has no variation margin, a credit spread of 1%, a recovery of
40% and a funding spread of 0.5%. The program compares the expected positive
exposure at each date and the sensitivities of the credit and funding
valuation adjustments (CVA and FVA). Both must agree within `1e-8`. It also
checks that the native swap and a short scripted swap offset on every path
when placed in the same netting set.

## `steppedcouponbond`

The bond has a face value of 100 and four annual coupons from 2025-01-01. The
first coupon is fixed at 4%, and the others pay SOFR plus 0.5%, with a floor
at 0% and a cap at 6%. The bond repays 20% of the principal after one year.
The issuer can call it on 2027-01-01 at 70% of the outstanding principal,
which is 56.

The native bond is valued with `TreeBasedBondPricer` and a Hull–White model.
The script states the same payments and calls the bond when the value of the
remaining payments exceeds 56. The volatility is zero in both, so the call
decision is deterministic and the comparison checks the payment schedule and
the call rule. The two values must agree within 0.05, which allows for the
time grid of the tree.

The [Scripting language](../../book/src/scripting/language.md) and
[Pricing a scripted trade](../../book/src/scripting/engine.md)
chapters of the Book describe the language and how scripts are valued.
