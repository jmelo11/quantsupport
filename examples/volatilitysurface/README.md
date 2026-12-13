# Volatility surface

Build an interpolated Black volatility surface for SOFR caplets from quoted
volatilities, and read it at several expiries and strikes. The example uses
illustrative quotes dated 2025-11-11.

Run from the repository root:

```sh
cargo run -p volatilitysurface
```

## Inputs

`data/quotes.json` has 63 caplet volatility quotes on a grid of nine expiries
from 3M to 10Y and seven strikes from 2% to 6%. Each identifier, such as
`CapletFloorlet_USD_SOFR_3M_1Y_Absolute_0.035_Straddle_Black`, gives the index,
the index tenor, the option expiry, the strike and the volatility type.

## What the example prints

The program loads the quotes into a `QuoteStore` and describes the surface
with a `VolatilitySurfaceConfiguration`: the SOFR index, Black volatilities, a
strike axis and the quote identifiers. `VolatilitySurfaceBuilder` builds the
surface from that configuration.

The program then prints the volatility at eight points with
`volatility_from_period`. Six points are quoted nodes, so they return the
quotes. The other two, 9M at 3.25% and 4Y at 4.5%, lie between nodes and are
interpolated.

The [Volatility markets and model calibration](../../book/src/curves/volatility.md)
chapter of the Book describes surfaces, cubes and their configuration. The
[`sabr`](../sabr/README.md) example builds a smile from a model instead of a
quoted grid.
