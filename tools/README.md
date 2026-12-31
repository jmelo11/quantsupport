# Repository tooling

Run maintenance commands from the repository root. Rust benchmarks live in
`benchmarks/src/bin/`, branch comparisons in `tools/benchmarks/`, Book checks in
`tools/book/`, and core release automation in `tools/release/`. Python and Excel
tooling belongs to their own repositories.

```sh
python -m unittest discover -s tools/tests -v
RUSTUP_TOOLCHAIN=stable python tools/book/check_rust.py
```

## Benchmarks

Run the Criterion benchmarks from the repository root. Append `-- --test`
to exercise each case once without collecting timing statistics.

```sh
cargo +stable bench -p benchmarks --bench ad_core
cargo +stable bench -p benchmarks --bin pfe_benchmark
cargo +stable bench -p benchmarks --bin xva_benchmark
```

The PFE and XVA targets also write JSON for branch comparisons. These commands
run a small swap portfolio with expiring requests and reprice a collateralized
portfolio after a 1% increase in the USD value of one CLP.

```sh
cargo +stable run --release -p benchmarks --bin pfe_benchmark -- 5 8 true 1 target/pfe.json
cargo +stable run --release -p benchmarks --bin xva_benchmark -- --benchmark-refresh 16 1 target/xva.json true 1.01
```

| Workload | Rust target | Branch comparison in `tools/benchmarks/` |
| --- | --- | --- |
| AD compilation, gradients and Hessians | `ad_core` | Criterion reports |
| Pricing engines with a full pricing context | `engine_benchmark` | `engines.py` |
| Monte Carlo, simulation setup and scripts | `monte_carlo_benchmark` | `monte_carlo.py` |
| Swap exposure cubes with and without request expiration | `pfe_benchmark` | `pfe.py` |
| Bond and equity repricing across market scenarios | `pricing_benchmark` | `compare_branches.py` |
| Automatic, prepared and refreshed XVA valuations | `xva_benchmark` | `prepared_xva.py` |

For branch comparisons, use the same benchmark sources and input data in both
worktrees. Keep generated JSON and Criterion reports under `target/`. Compare
numerical results before interpreting timings, and separate cold compilation,
market setup and repeated valuation.
