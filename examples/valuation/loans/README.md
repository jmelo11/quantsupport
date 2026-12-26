# Loan valuation

Fixed, floating and mixed EUR loan valuation, with fixed contractual principal,
annual reset requests, historical fixings, prepayment functions, both fair-rate
schedule modes, credit, refinancing and AAD-versus-scenario checks. Local `data/loan_*.json` files hold
the illustrative 2026-02-24 market.

The EUR 250,000 mortgage pays monthly over 30 years. Floating coupons
reset annually at 12-month EURIBOR plus 100 bp. The example compares the
largest quote derivative with a central difference using ±0.1 bp changes
and reports a separate funding scenario with EURIBOR up 100 bp and
funding spreads up 50 bp. The tests also check that the fair coupon or
spread returns the loan to par under both amortization policies.

Run from the repository root:

```bash
cargo run -p valuation-loans
```

Return to the [valuation catalog](../README.md).
