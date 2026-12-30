# Interest-rate options

A cap limits the interest paid on a floating-rate borrowing. A floor protects
a lender against falling rates. Each consists of a series of single-period
options, called **caplets** and **floorlets** respectively. A **swaption**
gives its holder the right to enter a swap.

QuantSupport prices caps and floors using Black-76 or the one-factor
Hull–White model. The closed-form European swaption pricer uses Hull–White.

## Position direction and valuation dates

Use a positive notional and set the side on the trade. Both the Black and
Hull–White pricers apply `LongReceive` or `ShortPay` once to the reported value
and all risk, including FX conversion. When migrating from 0.1.26, remove any
manual sign adjustment for short caps, floors, caplets or floorlets.

Each valuation computes the requested value and risk once per trade. Repeating
`Request::Sensitivities` leaves the result unchanged. Release any curve or
volatility-surface read guard before calling the pricer. If a guard is still
held, pillar registration returns an error identifying the borrowed market.

## Fixing, accrual and payment dates

A single optionlet has four contractual dates. `MakeCapFloor` sets the
fixing date to the accrual start and the payment date to the accrual end.
A `CapletFloorlet` can specify all four dates separately.

| Date | Role |
| --- | --- |
| Fixing date | The index rate is observed. Both Black-76 and Hull–White use this date for expiry. |
| Accrual start | The underlying interest period begins. A fixing lag separates this date from expiry. |
| Accrual end | The underlying interest period ends. |
| Payment date | The coupon payoff is due. Both pricers discount it using this date. |

Payments before valuation have settled. A payment due today still enters
the valuation. With the default fixing policy, each unpaid coupon requires
any fixing dated before valuation. For a reset today, use the publication
if present, including 0%. Until it is published, use the projected rate.
A future publication is unavailable. The Black and Hull–White pricers
discount the intrinsic payoff for fixings on or before valuation.

For example, consider a caplet on USD 1 million with a strike of 4% and
92 days of accrual on ACT/360. A 6% reset published today fixes the
payment at USD 5,111.11 before discounting and currency conversion.
The rate is now known, so subsequent changes to the projection curve
affect the value only if that curve also discounts the payment.
For a curve-only exercise, `with_anchor_fixings(false)` ignores stored
rates and requires the curve to cover the relevant accrual intervals.

### Day-count conventions

The projection curve supplies discount factors at the accrual start and end.
The index's rate definition converts their ratio to an annualized forward
rate \\(F\\) using the index day count and compounding convention. The curve
can use a different day count to interpolate its discount factors.

The **coupon accrual fraction** \\(\tau_c\\) uses the day-count convention
specified on the coupon, defaulting to the index convention. Changing it
rescales the payoff but leaves the projected rate and time to expiry unchanged.

For example, a 92-day coupon on an ACT/360 index has an index accrual
fraction of 92/360. An ACT/365 Fixed coupon override changes the payoff fraction
to 92/365. All else equal, its value scales by 360/365.

## Black caplets and floorlets

For notional \\(N\\), fixing \\(L\\) and strike \\(K\\), the caplet pays
\\(N\tau_c(L-K)^+\\) and the floorlet pays \\(N\tau_c(K-L)^+\\).
For a future fixing, let \\(T_f\\) be the year fraction from valuation to
fixing under the **index** day-count convention. Let \\(D_p\\) be the
discount factor to the payment date. The Black-76 caplet price is

\\[
C=N\tau_c D_p
\left[F\Phi(d_1)-K\Phi(d_2)\right],\qquad
d_1=\frac{\log(F/K)+\tfrac12\sigma^2T_f}{\sigma\sqrt{T_f}},
\quad d_2=d_1-\sigma\sqrt{T_f}.
\\]

The pricer looks up annualized lognormal volatility \\(\sigma\\) on the
index's surface at the fixing date and resolved strike. The discount policy
can select a separate payment curve. Without a policy the projection curve
also supplies \\(D_p\\).

For a future fixing, both Black and Hull–White resolve `Strike::ATM` to the
forward and `Strike::Relative(p)` to \\(F(1+p)\\) for each coupon. For
example, `Relative(0.01)` turns a 4% forward into a 4.04% strike. The generic
`Strike::resolve` helper uses the additive convention \\(F+p\\). To keep a
contractual strike fixed across valuations, use `Strike::Absolute`. Each
pricer holds the resolved strike fixed when computing sensitivities.

### Normal volatility

The Black pricers reject `VolatilityType::Normal` when a coupon requires a
volatility lookup. A normal volatility \\(\sigma_N\\) is quoted in absolute
rate units per square-root year. For comparison, the Bachelier caplet price is

\\[
C=N\tau_c D_p
\left[(F-K)\Phi(d)+\sigma_N\sqrt{T_f}\\,\phi(d)\right],
\quad d=\frac{F-K}{\sigma_N\sqrt{T_f}}.
\\]

A cap or floor is the sum of its optionlet values. Black sensitivities
include curve exposures and vega to the relevant surface quotes. Compare
vegas only after accounting for the volatility quoting convention.

## Hull–White bond options

The standard single-curve identity assumes a simple interest rate that
fixes at accrual start and pays at accrual end. A caplet corresponds to a
put on a zero-coupon bond, and a floorlet corresponds to a call.

Let \\(T\\) and \\(S\\) be the year fractions from valuation to accrual
start and payment, respectively, measured using the **index** day count.
The bond option expires at \\(T\\) and the bond matures at \\(S\\). Let
\\(\tau_i\\) be the index accrual fraction from accrual start to accrual
end. The Hull–White pricer computes the caplet value as

\\[
C=N\frac{\tau_c}{\tau_i}(1+\tau_i K)\\,
\operatorname{PutBond}\left(T,S,\frac{1}{1+\tau_i K}\right).
\\]

When the fixing precedes accrual start, the option expires earlier.
The rate volatility uses the time to fixing and the bond loadings at
both accrual dates. For a delayed payment the pricer adjusts the expected
accrual factor under the payment-forward measure. That adjustment is one
when payment falls on the accrual end date. To discount on another curve
or payment date, multiply the bond-option value by the discount factor
at payment divided by the projection factor at accrual end.

For constant short-rate volatility \\(\sigma\\) and positive mean
reversion \\(\alpha\\), the standard deviation of the log forward bond
price in the standard case with no lags is

\\[
B(T,S)=\frac{1-e^{-\alpha(S-T)}}{\alpha},\qquad
\sigma_P=\sigma B(T,S)
\sqrt{\frac{1-e^{-2\alpha T}}{2\alpha}}.
\\]

The Hull–White caplet and cap pricers take finite parameters directly.
Mean reversion is positive and measured in inverse years. Short-rate
volatility is nonnegative and measured in absolute rate units per
square-root year. Zero volatility gives the discounted intrinsic payoff.
At the strike the intrinsic payoff uses a zero derivative. These pricers
hold both parameters fixed and report no calibration-quote sensitivities.

## Swaptions and Jamshidian decomposition

`MakeSwaption` creates a `EuropeanSwaption`. You set the expiry, the maturity of
the underlying swap, payer or receiver, strike, rate convention, and schedule.
A payer swaption gives the right to pay fixed. A receiver swaption gives
the right to receive fixed. The closed-form pricer uses Jamshidian's
decomposition into bond options.

The pricer measures time to expiry and each swap payment from the projection
curve's reference date. It uses the calibration curve's day-count convention
when available, then the projection curve's convention and finally the index
convention. Each fixed coupon retains its own accrual day count.

At expiry \\(T_0\\), find the critical rate \\(r^\ast\\) such that

\\[
\sum_i c_iP(T_0,T_i\mid r^\ast)=1,
\qquad X_i=P(T_0,T_i\mid r^\ast).
\\]

Here \\(c_i\\) are the fixed coupons plus the final principal. A payer
swaption is then a weighted sum of bond puts with strikes \\(X_i\\). A receiver
uses calls. Sensitivity to the critical rate is computed with implicit
differentiation at the solved root.

To use `ClosedFormHullWhiteSwaptionPricer::from_configuration`, select
`HullWhiteClosedForm` for `EuropeanSwaption` and assign a Hull–White model
to the index.

- With fixed parameters, sigma is constant.
- With a calibrated source, the pricer selects caplet-surface or swaption-cube
  contracts and builds a piecewise sigma schedule.
- A custom market data provider must supply the source quote details as well as
  the volatility objects and curves.

### Calibration risk

- The calibrator fits each instrument separately at constant sigma. Repricing
  under the combined schedule can produce a residual. The calibration record
  reports both the independent `model_price` and the final `schedule_price`.
- Its Jacobian (one-sided differences, one quote at a time) includes how sigma
  moves with the volatility quotes. It does not include how sigma moves with
  curve quotes or with calibration strikes that depend on the curve.
- Direct curve risk through pricing is still included.
- Cube calibration uses at most one underlying tenor per expiry, within the
  range of the cube.

Sensitivity reports therefore include only part of the calibration risk.

The [model chapter](../simulation/monte-carlo.md) explains how these closed
forms differ from numerical path generation.
