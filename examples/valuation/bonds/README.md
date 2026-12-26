# Bond valuation

Compare tree and backward-Fourier prices and quote sensitivities for a callable,
amortizing, mixed fixed/floating USD bond. The Rust example uses a flat SOFR
curve and fixed Hull–White parameters dated 2025-01-01.

Both engines use a supplied 75 bp option-adjusted spread (OAS), a 3%
continuously compounded SOFR curve and fixed Hull–White parameters
(mean reversion 0.05, volatility 0.01). The example checks the reported
spread and compares PVs within USD 1,500, or 15 bp of the USD 1 million
face amount. This tolerance applies to the selected numerical grids.

Run from the repository root:

```bash
cargo run -p valuation-bonds
```

The default grid targets 12 time steps per year with 128 Fourier points.
For a grid refinement check, rerun with 96 steps per year and 512 Fourier
points. The finer grid may take several minutes and several GB of memory.

```bash
cargo run --release -p valuation-bonds -- --fine
```

Compare each engine's PV across both grids as well as the gap between
engines on the same grid. Agreement between engines alone does not establish
convergence. The trade, market, spread and Fourier range remain unchanged.

Return to the [valuation catalog](../README.md).
