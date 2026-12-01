# Volatility markets and model calibration

Option markets quote implied volatility by expiry and strike. For swaptions
they also quote by the tenor of the underlying swap. QuantSupport builds
volatility surfaces and cubes from these quotes. Pricers can read them
directly, or use them as targets to calibrate a stochastic model.

Calibration turns the selected volatility quotes into option prices and then
fits the model parameters to those prices. The parameters are in the units of
that model.

## Coordinates and interpolation

- `VolatilitySurfaceConfiguration` selects quotes by expiry and smile point.
- `VolatilityCubeConfiguration` adds the underlying tenor, as needed for
  swaptions.

The volatility type is Black or Normal. The smile coordinate can be strike,
delta, or log-moneyness.

Strikes are given as `Absolute`, `Atm`, or `Relative`. The generic
`Strike::resolve` turns them into \\(K\\), \\(F\\), and
\\(F+\text{spread}\\). The Black and Hull–White caplet and cap pricers read
`Relative(p)` differently, as \\(F(1+p)\\). When you need an exact contract
rate, use an absolute strike.

The configured quote identifiers give the actual coordinates. Rules:

- Equivalent tenors such as `1Y` and `12M` cannot both appear as nodes.
- Builders reject empty quote sets, zero or negative expiries or tenors,
  non-finite coordinates, and negative or non-finite volatilities.
- The selected bid, mid, or ask level gives the quoted values.

Interpolation order:

- Surfaces interpolate along each smile first, then across expiries.
- Cubes interpolate along the smile, then across tenors, then across expiries.

On a full rectangular grid this is ordinary bilinear or trilinear
interpolation. A sparse grid can have different strikes in each slice and
different tenors for each expiry. A query exactly on a node returns the quoted
value.

Extrapolation:

- `ExtrapolationPolicy::Reject` is the default. A query must fall inside every
  slice it uses. On an axis with a single point, the query must match that
  point exactly.
- `Flat` clamps queries to the boundary and treats a single-point axis as
  constant.
- Both reject non-finite queries.

Interpolation works directly on volatilities. It does not guarantee an
arbitrage-free surface.

An FX market can store one direction of a currency pair. `OrientedFxVolSurface`
answers requests for the reverse pair and maps the strike with \\(K\mapsto1/K\\).

The smile type of a surface does not mean the library converts between strike,
delta, and moneyness for you. The equity option pricer passes a strike to the
surface. Configure a surface that uses strikes; the pricer does not solve for
delta.

## SABR smiles

A surface or cube can describe its smile with the SABR model instead of
interpolating quoted volatilities. Set `smile_model` in the configuration:

```json
{
  "market_index": "SOFR",
  "volatility_type": "Normal",
  "smile_type": "Strike",
  "smile_model": {"Sabr": {"beta": 0.0, "shift": 0.0}},
  "extrapolation_policy": "Flat",
  "quotes": [
    "Swaption_USD_SOFR_1Y_5Y_ATM_Normal",
    "SabrRho_Swaption_USD_SOFR_1Y_5Y",
    "SabrNu_Swaption_USD_SOFR_1Y_5Y"
  ]
}
```

`smile_model` defaults to `"Interpolated"`, the quoted-grid behavior described
above. With `{"Sabr": {...}}`, `beta` is the CEV exponent in \\([0,1]\\) and
`shift` (default zero) is added to forwards and strikes, which lets shifted
SABR handle negative rates. Both are shared by every node of the market.

Each node, an expiry for a surface or an expiry and tenor for a cube, needs
three quotes:

- an ATM volatility, which is the ordinary option quote with an `ATM` strike,
  such as `Swaption_USD_SOFR_1Y_5Y_ATM_Normal`,
  `CapletFloorlet_USD_SOFR_3M_1Y_ATM_Straddle_Normal`, or
  `FxCall_EURUSD_1Y_ATM`;
- the correlation \\(\rho\\), such as `SabrRho_Swaption_USD_SOFR_1Y_5Y`,
  `SabrRho_CapletFloorlet_USD_SOFR_3M_1Y`, or `SabrRho_FxOption_EURUSD_1Y`;
- the volatility of volatility \\(\nu\\), with the same layouts and the
  `SabrNu` prefix.

The ATM quote uses the configuration's volatility type, so a Normal market
quotes normal ATM volatilities. The library solves for \\(\alpha\\) so that the
model reproduces the ATM volatility at the forward of the option being priced.
You therefore quote the volatility you observe, and the ATM price is matched
for any curve.

A query interpolates the ATM volatility, \\(\rho\\), and \\(\nu\\) linearly in
expiry (and tenor for a cube), using the configured extrapolation policy. It
then evaluates the smile of Hagan et al. (2002) at the requested strike:

- for Black markets, the lognormal implied volatility;
- for Normal markets, the normal implied volatility. With \\(\beta=0\\) it is
  \\(\sigma_N=\alpha\\,\zeta/x(\zeta)\\,[1+(2-3\rho^2)\nu^2T/24]\\) with
  \\(\zeta=\nu(F-K)/\alpha\\), which depends only on \\(K-F\\) and accepts
  negative rates.

A SABR market evaluates absolute strikes against a forward, so its smile type
must be `Strike`. The Black cap and caplet pricers, the FX option pricer, and
the Black swaption pricer pass the forward they compute. A Black SABR market
with a nonzero shift returns shifted-lognormal volatilities, and these pricers
apply the Black formula to the shifted forward and strike.

The three quotes of every node are risk pillars, so sensitivity reports show
the exposure to each ATM volatility, \\(\rho\\), and \\(\nu\\) quote. Curve
sensitivities include the move of the smile with the forward.

For FX, the surface's market index is the pair, such as `FX:EURUSD`, and
strikes and forwards are quote currency per unit of base currency. The reverse
pair can be read from a stored Black SABR surface without shift.

Hull–White calibration and forward-market rolling read volatilities without a
forward, so they report an error for a SABR market. Use a quoted grid for
those workflows.

The [`examples/sabr`](https://github.com/jmelo11/quantsupport/tree/main/examples/sabr)
program builds a SABR swaption cube from these quotes, prints the smile of one
node, and reports the risk of a swaption to every ATM volatility, \\(\rho\\),
and \\(\nu\\) quote.

## Source instruments and risk pillars

Each built volatility object keeps the identifiers of the options it was built
from. An identifier gives the option's expiry, tenor, and strike, so model
calibration can pick a sensible basket.

Risk pillars are the inputs whose labels appear in sensitivity results. On an
interpolated quote grid, the pillars usually have the same identifiers as the
source options, but they serve a different purpose.

`CalibrationBasket` selects expiries, tenors, and a strike rule from the
configured source:

- If you leave out an axis, all its values are included.
- Every value you list must exist and must remain after the other filters.
- For a caplet surface, the tenor is the index tenor. For a cube, it is the
  underlying swap tenor. A basket asking for six-month caplets cannot use a
  surface of three-month caplets.

## Parameter sources

- `ParameterSource::Fixed` gives a complete set of model parameters.
- `ParameterSource::Calibrated` names a surface or cube and a calibration
  basket.

Hull–White and LGM use Gaussian sigma parameters. Lognormal Brownian motion
uses a volatility parameter. These have different units and meanings, even if
both are fitted to the same option prices.

### Gaussian models (Hull–White, LGM)

Calibration converts the Black or Normal volatility of each selected caplet or
swaption into an option price. It then:

1. fits a constant sigma to each option on its own;
2. combines the fitted values into a piecewise sigma schedule.

Because each option is fitted separately, repricing with the combined schedule
can differ from the target prices.

Hull–White quality reports list, for each option: identifier, target
volatility and price, fitted price, sigma, forward, and strike. The fitted
price comes from the single-option fit, not from repricing with the combined
schedule.

### Lognormal Brownian motion

Term volatilities are stripped so that

\\[
\int_0^{T_i}\sigma(u)^2\\,du=\sigma_{\rm term}(T_i)^2T_i.
\\]

Negative forward variance is an error. The stripped period volatilities
reproduce the total variance implied by the selected quotes.

### Calibration sensitivities

The Gaussian calibration Jacobian uses forward differences with an absolute
volatility bump \\(h=10^{-6}\\), one quote at a time:

\\[
\frac{\partial\sigma_i}{\partial\nu_j}
\approx\delta_{ij}
\frac{\sigma_i(\nu_i+h)-\sigma_i(\nu_i)}{h}.
\\]

- Curve inputs and calibration strikes are held fixed in this calculation.
- It is not the Jacobian of a joint fit of the whole schedule.
- Direct pricing may still have curve risk.

Cube calibration uses at most one underlying tenor per expiry, within the
range of the source cube. Stored Monte Carlo simulations add further limits on
derivatives; see [Stochastic models](../simulation/monte-carlo.md).
