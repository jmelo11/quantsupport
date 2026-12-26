# Monthly potential future exposure

Run these commands from the repository root.

```sh
cargo run --release -p pfe
cargo test -p pfe
```

The example simulates four trades in USD, each in a separate netting set.
No variation margin or offset between trades is applied.

| Trade | Contract from the holder's perspective |
|---|---|
| USD swap | Receive 3.78% fixed and pay SOFR on USD 10 million. The five-year swap started six months before valuation. |
| EUR/USD forward | Buy EUR 5 million in one year at 1.10 USD per EUR. |
| EUR/USD call | Hold a one-year call on EUR 5 million at 1.12 USD per EUR. |
| Cross-currency swap | Receive 3.8% fixed on USD 10 million and pay €STR on EUR 9.2 million for three years. |

The supplied market uses a caplet-calibrated SOFR volatility schedule, fixed
€STR parameters and EUR/USD spot of 1.08. The example assumes zero
cross-currency basis, so EUR cash flows under USD collateral use the same
initial curve and simulated factor as €STR. The model annualizes forward
rates with Actual/360, matching the SOFR and €STR coupon accruals.
The seasoned swap uses historical SOFR fixings.

## Reading the results

For each date, let `V` be the simulated netting-set value in USD. EPE is the
mean of `max(V, 0)`, ENE is the mean of `min(V, 0)`, and their sum is the
mean NPV. Each mean includes all paths.

The 95% PFE is the observation at rank `ceil(0.95 × N)` among the ordered
positive exposures, including zeros. The supplied 1,000 paths give rank 950.
These are monthly risk-neutral simulation estimates. The example does not
estimate a regulatory capital requirement or a real-world loss quantile.

The swap and forward tables include PFE. The three PNG files in
`target/pfe/` show the means, with mean NPV labelled `EE` in the charts.

The call example reports how many paths end in the money. The payoff
depends on EUR/USD at expiry. Using that future spot at earlier dates
would give the simulation information unavailable to the holder.
A pre-expiry PFE profile for the option requires conditional repricing,
which this example does not perform.
