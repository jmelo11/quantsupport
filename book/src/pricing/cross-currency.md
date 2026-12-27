# Cross-currency contracts

A cross-currency contract exchanges payments in two currencies. To value it you
need:

- a projection curve for each floating leg;
- discount curves that match the collateral agreement;
- an FX rate to convert between the currencies.

Cross-currency quotes are used to calibrate the collateral-adjusted curves.

For example, for a USD/CLP swap collateralized in USD:

- SOFR projects and discounts the USD leg;
- ICP projects the CLP coupons;
- a separate USD-collateralized CLP curve discounts the CLP payments.

The [Índice de Cámara Promedio (ICP)](https://cbf.cl/wp-content/uploads/2023/04/CBF17029s_w-Calculation-Methodology.pdf#page=9)
uses the `Chile(Banking)` calendar for overnight observations. If Monday is
the next banking day after Friday, Friday's rate accrues for three calendar
days on an ACT/360 basis. The coupon needs only Friday's observation for that
interval.

## Swaps and collateral curves

The fixed–floating and floating–floating cross-currency builders create two
legs in different currencies, with principal exchanged at the start and at the
end.

You can make the notionals equal at today's spot rate. For a USD→CLP spot
\\(S\\) quoted in CLP per USD, the CLP principal is the USD principal times
\\(S\\). Always state which direction the spot rate is quoted in, both when you
supply it and when you read results.

A USD CSA policy uses:

- SOFR for USD payments;
- `Collateral(CLP, USD)` for CLP payments. This is not the local ICP
  projection curve.

The collateral curve can be calibrated from FX forward quotes and
cross-currency swaps. An FX store supplies the spot rate used for the starting
notionals.

Under this policy, a CLP payment converted to USD contributes

\\[
PV_{\rm USD}=C_{\rm CLP}\\,S_{\rm CLP\to USD}
\\,P_{\rm CLP|USD}(0,T).
\\]

Currency conversion is done by each pricer, not by the context. Check the rule
of the pricer you use. The payment selection and the zero-based
`FairRate(index)` leg selection described in [Swaps](swaps.md) also apply.

Sensitivities follow the curves each leg uses:

- USD projection and discounting give risk to SOFR quotes.
- CLP coupon projection gives risk to ICP quotes.
- Collateral discounting gives risk to the cross-currency and FX-forward
  quotes used to calibrate it.

Spot FX risk appears only if the spot rate is recorded as an AD input. Having
an FX store does not guarantee that a sensitivity report includes every spot
dependency.

## FX forwards: the implemented convention

`MakeFXForward` creates a future currency exchange. It can optionally be set up
as a non-deliverable forward (NDF).

`FXForwardPricer` needs an explicit discount policy. It supports value, fair
rate, and sensitivities. When the contract has a forward price \\(K\\), it
computes

\\[
F=S\frac{P_{\rm base}(0,T)}{P_{\rm quote}(0,T)},\qquad
V=N\\,s\\,(F-K)P_{\rm quote}(0,T)
\\]

Spot and strike are quoted in quote-currency units per unit of base.
The formula gives the deliverable forward's value in quote currency.
For value and risk, supply the outright strike agreed at inception. A points
quote alone supports calibration and fair-rate queries. Reconstruct the
contractual strike from the original spot and points in matching units
before pricing.

The NDF pricer uses a projected fixing before the fixing date and the
historical fixing afterwards. Conversion to exposure claims returns an
error for an NDF until the claim engine supports a net settlement in the
agreed currency. Deliverable forwards produce two currency payments.

Forwards can be calibrated from outright rates or from forward points:

- `AnchorOutrightPrice` uses the outright quote.
- `AnchorForwardPoints` uses forward points, as configured.

The quote identifiers must match the units of your data feed. To reproduce a
vendor's forward, check the spot direction, quote units, collateral curves, and
settlement rules together.
