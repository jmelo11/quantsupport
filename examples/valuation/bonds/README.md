# Bond valuation

Compare tree and backward-Fourier prices and quote sensitivities for a callable,
amortizing, mixed fixed/floating USD bond. The Rust example uses a flat SOFR
curve and fixed Hull–White parameters dated 2025-01-01.

Both engines use a supplied 75 bp option-adjusted spread (OAS), a 3%
continuously compounded SOFR curve and fixed Hull–White parameters
(mean reversion 0.05, volatility 0.01). The example checks the reported
spread and compares PVs within USD 1,500, or 15 bp of the USD 1 million
face amount. This tolerance applies to the selected numerical grids.

## Grid refinement

Run the following commands from the repository root, from the smallest
grid to the default grid. The default may take several minutes and several
GB of memory. All runs keep the trade, market, OAS and Fourier range fixed.

```bash
cargo run --release -p valuation-bonds -- --quick
cargo run --release -p valuation-bonds -- --intermediate
cargo run --release -p valuation-bonds
```

The example produced the following present values in USD. The last column
is the absolute difference between the two engines on the same grid.

| Grid | Steps per year | Fourier points | Tree PV | Fourier PV | Gap |
| --- | ---: | ---: | ---: | ---: | ---: |
| Quick | 12 | 128 | 980,480.16 | 980,433.08 | 47.08 |
| Intermediate | 24 | 256 | 979,554.85 | 979,536.45 | 18.41 |
| Default | 96 | 512 | 978,868.59 | 978,855.56 | 13.03 |

The quick grid overstates the default tree value by USD 1,611.58 and
the default Fourier value by USD 1,577.53. Even the intermediate grid
differs from the default by USD 686.27 and USD 680.89, respectively.
All three grids pass the agreement check. That check alone cannot establish
numerical convergence. For a required pricing accuracy, refine the grids
further and compare each engine's values and sensitivities across runs.

Return to the [valuation catalog](../README.md).
