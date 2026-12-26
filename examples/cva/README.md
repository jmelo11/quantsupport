# Rust CVA/FVA Example

Run from the repository root:

```sh
cargo run -p cva
cargo test -p cva
```

The five-year USD interest rate swap receives 3.78% fixed and pays SOFR on
USD 10 million. The five-year cross-currency swap receives SOFR on USD 10 million
and pays ICP plus 20 bp on CLP 9 billion at an initial spot of 900 CLP per USD.
Both trades share one USD-collateralized netting set.

## Credit and Funding

`data/credit_curve_specs.json` configures a native `CreditCurveConfiguration`
for `{"Credit":"CORPORATE-A"}`, discounted on SOFR with 40% recovery.
Illustrative CDS par spreads in `data/quotes.json` are 80, 100, 120 and
150 basis points at 1Y, 3Y, 5Y and 10Y. The credit curve covers the portfolio
horizon without extrapolation. The CSA's `credit_index` selects its survival
probabilities rather than the retained legacy flat `credit_spread`.

FVA preserves the bootstrapped `TermSOFR3m` funding index plus the existing
40/50/60-basis-point funding-spread overlay. Both contribute sensitivities.
The yield-curve loader accepts the existing data's legacy `currency` metadata
by dropping that field before native configuration deserialization; the
market index determines curve currency.

## Reading the risk output

`XvaEngine::run_with_cs01` returns the ordinary risk list and separate CDS
CS01 rows. The list reports `survival_per_unit` in USD per unit of survival
probability and `derived_forward_spread_per_unit` in USD per unit of annual
decimal forward spread. The date identifies each survival pillar or the end
of the funding interval. Explicit funding overlays have their own dated risks.

Each CDS row gives the first-order CVA change in USD for a one basis point
increase in that par spread. The engine combines all affected survival
pillars using the credit bootstrap Jacobian, with exposure, system discounts,
funding and recovery fixed. The regression test shifts the 3Y quote by
±0.1 bp, rebuilds the credit curve and reruns the same simulated paths on
a semiannual grid to compare the central difference with CS01.

## Variation Margin

Variation margin is enabled with counterparty and own thresholds of
USD 100,000 and a minimum transfer amount of USD 10,000. These represent
1% and 0.1% of each trade's USD-equivalent notional. Margin calls occur on
each monthly simulation date. CVA/FVA aggregates use margin-adjusted
exposures. The table shows pre-margin exposure for the entire netting set.
At each date, EPE averages positive NPV amounts and ENE averages signed
negative amounts, including zero on the opposite side in each average.
Their sum is the mean NPV. This example does not model initial margin, a margin period of
risk, or settlement lag.

## Calibration

The rate factors use calibrated LGM volatility schedules. The SOFR ATM caplet basket explicitly
uses the available 6M, 1Y, 2Y, 3Y and 4Y expiries. The ICP ATM swaption basket
uses 6M, 1Y, 2Y and 3Y expiries with a 1Y tenor. The selected strikes and expiries lie within the supplied volatility grids. Calibration ends before the 5Y
portfolio maturity, so the final calibrated sigma bucket governs the
remaining horizon.

## Reproducing the monthly run on Windows MSVC

Start from an MSVC developer shell with an unmodified environment. Run
`cargo run --release -p cva` first. The default uses the monthly grid
in the data file and Rayon's normal worker placement.

Run the following PowerShell checks in a fresh shell. Each invocation gets a
fresh process, keeping the portfolio, path count and seed fixed. Inspect
the exit code and compare the CVA and FVA at a given grid frequency.

```powershell
$env:RAYON_NUM_THREADS = '1'
foreach ($grid in 'Monthly', 'Quarterly') {
    $env:QS_CVA_GRID = $grid
    foreach ($main in '0', '1') {
        $env:QS_CVA_MAIN_THREAD = $main
        cargo run --release -p cva
        Write-Output "grid=$grid main=$main exit=$LASTEXITCODE"
    }
}
```

With a single participant, `QS_CVA_MAIN_THREAD=1` runs Rayon work on the
calling thread. The default uses a separate worker. Repeat a failing case
while changing one stack at a time.

- For the worker case, set `$env:RUST_MIN_STACK = '33554432'` and rerun.
  Start a fresh shell before testing the main stack.
- For the main thread, set the same grid, placement and thread count as in
  the failure. Run
  `cargo rustc --release -p cva -- -C link-arg=/STACK:33554432,33554432`,
  then run `.\target\release\cva.exe` directly. Use Cargo's configured target
  directory if it differs. A normal Cargo build can relink the executable.

If a case fails, reproduce the same environment in WinDbg. Break on the
first access violation or stack overflow with `sxe av` and `sxe sov`.
Use `.ecxr`, `k` and `~* k` to capture the exception context, failing frame
and other thread stacks. Record the compiler version, grid, number of
participants, placement and both stack settings. The 32 MiB configuration
is a diagnostic control. The underlying MSVC failure remains open.
