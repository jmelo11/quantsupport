# Checking scripted cash flows against native instruments

Run these commands from the repository root.

```sh
cargo run -p scripting-examples --bin valuation
cargo run -p scripting-examples --bin xva
cargo run -p scripting-examples --bin stepped-coupon-bond
cargo test -p scripting-examples
```

## Receive-fixed swap

Both versions receive 3.5% and pay SOFR on USD 10 million for one year.
They share quarterly unadjusted dates and Actual/360 accruals. The script
pays the difference between the two coupons on each payment date.

- `valuation` uses zero volatility so one path suffices. It checks NPV within
  USD 1e-8 and sensitivities within USD 1e-6 per unit change in a discount factor.
- `xva` uses 1,000 paths with the same random seed for both versions.
  It compares dated positive and signed negative exposure averages, separate
  CVA and FVA amounts, and their combined sensitivities. The absolute
  tolerance is 1e-8 in the displayed units. Common paths isolate differences
  in contract implementation. They do not measure convergence of the estimates.
- Each XVA path starts at the swap value computed independently from the
  fixed coupons and the floating leg worth one minus the final discount
  factor per unit of notional. Simulation and the curve share Actual/360.
- The XVA test shifts the final SOFR discount factor by ±1e-7 and ±1e-8.
  It checks that no path switches between positive and negative exposure
  across either shift, then compares both central differences with the
  reported derivative. Larger shifts can cross zero, where the positive
  part of exposure changes slope. The system discount at maturity has no
  direct effect on this check because the last payment has settled.

## Callable stepped-coupon bond

The issuer can call the bond in 2027 at 70% of the USD 80 outstanding
principal, after payment of the coupon. The script compares the USD 56
redemption amount with the discounted remaining payments. Zero volatility
makes those payments deterministic. The script converts the model's
Actual/365 annualized forward to Actual/360 before applying the coupon
spread, floor and cap. The daily Hull–White tree and the scripted LGM
valuation must each agree with the two discounted payments within
USD 1e-8 per USD 100 face.
