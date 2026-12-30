# Loans, prepayment and credit

A loan pays interest and principal according to a repayment schedule in the
contract. Its value also depends on expected prepayment and default.
QuantSupport keeps the contractual schedule fixed. The pricer projects the
expected receipts under your market assumptions.

`Loan<T>` stores the contract as a `Leg<T>` of coupons, redemptions, and the
initial advance. Coupon notionals and principal redemptions are fixed `f64`
amounts. You can supply a leg directly, or use `MakeLoan<T>` to generate it from
repayment and schedule terms.

Builder defaults:

- monthly payments;
- French amortization;
- Actual/365 accrual;
- a null calendar and unadjusted payment dates;
- zero fixing lag;
- no prepayment and no credit risk;
- 40% recovery.

Set the calendar, fixing lag, and payment convention to match the real
contract.

Coupons are given with `with_coupons(Vec<CashflowType<T>>)`, as a positional
list like the one used by `SteppedCouponBond`.

- The last coupon repeats until maturity.
- The list can step fixed coupons, spreads, or floating indices.
- Empty lists, entries that are not coupons, and lists longer than the schedule
  are errors.

For a coupon with an embedded payoff, the `PayoffOps` expression is applied to
the observed index, and then the spread is added. Serialization keeps the full
expression.

## Contractual principal

The builder computes principal before any prepayment. Let \\(B\\) be the
initial principal, \\(r\\) the annual amortization rate, \\(\tau_k\\) the
day-count fraction of period \\(k\\), \\(B_f\\) the final balloon, and
\\(B_{k-1}\\) the scheduled balance at the start of period \\(k\\). Then

\\[
i_k=r\tau_k,\qquad
D_k=\prod_{j=1}^{k}(1+i_j)^{-1},\qquad
A=\frac{B-B_fD_n}{\sum_{k=1}^{n}D_k},
\\]
\\[
I_k=B_{k-1}i_k,\qquad
R_k=A-I_k.
\\]

\\(A\\) is the constant scheduled instalment, \\(I_k\\) is interest, and
\\(R_k\\) is scheduled principal.

These factors use the contract's interest accrual, not market discount curves.
Uneven periods and final stubs use their own fractions.

Example: if every period's fraction is exactly \\(1/12\\), a principal of
100,000 at 6% over 360 payments gives an instalment of 599.550525. Real
fractions depend on the payment dates and the day counter. With zero interest
and no balloon, the instalment is the principal divided by the number of
periods.

### Initial amortization rate

- `MakeInstrument::build_using` takes the initial all-in rate from the first
  coupon's fixing or forecast, including the spread and payoff rules.
- `with_initial_amortization_rate` sets the rate explicitly and takes priority.
- `build()` needs an explicit initial `amortization_rate` for French and
  balloon loans whose first coupon is floating.

The builder stores this baseline schedule and recalculates it at each known
fixed-coupon step.

During valuation, French and balloon loans recalculate the instalment each time
the coupon or reset changes, from the balance at that point and the remaining
maturity. The instalment stays the same within each rate period, even when
periods have different accrual lengths. Bullet loans repay all principal at
maturity.

### Day counts

Day counters belong to the coupons, not to the loan:

- A floating coupon starts with the interest rate index's day count. Creation
  fails if the index lacks rate conventions. The contract can override the
  accrual basis without changing how the index is quoted.
- A fixed coupon uses the day counter of its `InterestRate`.

The loan uses the same conventions to amortize principal and keeps them on each
generated cashflow. Set the day counter on the coupon, not on the loan builder.

If the initial amortization rate equals the first all-in floating fixing,
French payments stay level until the first reset, even in months with
different lengths. Each later reset sets a new level instalment for its rate
period.

The following fragment builds a floating-rate mortgage. The market and
trade come from the surrounding application.

```rust,ignore
use quantsupport::prelude::*;
use quantsupport::time::calendars::target::TARGET;

let loan = MakeLoan::<Recorded>::default()
    .with_identifier("EUR-MORTGAGE".into())
    .with_start_date(Date::new(2026, 2, 24))
    .with_maturity_date(Date::new(2056, 2, 24))
    .with_notional(250_000.0)
    .with_currency(Currency::EUR)
    .with_coupons(vec![CashflowType::floating(MarketIndex::EURIBOR12m, 0.01, None, None)?])
    .with_initial_amortization_rate(0.05)
    .with_payment_frequency(Frequency::Monthly)
    .with_calendar(Calendar::TARGET(TARGET::new()))
    .with_fixing_lag_business_days(2)
    .build()?;

let contractual_cashflows = loan.contractual_leg().cashflows();
let mut pricer = LoanPricer::default();
pricer.set_discount_policy(Box::new(
    FixedIncomeDiscountPolicy::new(false)
        .with_risk_free_index(Currency::EUR, MarketIndex::ESTR),
));
```

## Coupon observation requests

Payment frequency, reset frequency, and index tenor are separate settings.

- `RateIndexDetails::frequency()` gives how often the index is observed. This
  is separate from the compounding frequency of its quotes.
- The builder reads this from the index details, not from the index name. For
  example, EURIBOR12m gives annual resets and a 12-month observation period,
  even for a loan with monthly payments.
- Frequencies and tenors you set on the builder take priority.
- Daily indices default to a single observation at each payment date. Set the
  loan's real reset conventions if they differ.

Each floating coupon has a `ForwardRateRequest` for its reset. Monthly coupons
can share one annual request. The request holds the fixing date and the start
and end dates of the index period, which can differ from the coupon's accrual
period.

Coupon terms change only at accrual boundaries. Each continuous run of one
floating index starts a new reset grid. Changing only the spread or the
floor/cap keeps the existing grid.

The pricer resolves fixings as follows:

- Past resets use exact stored fixings.
- Today's reset uses the stored fixing if present, and a forecast otherwise.
- Future resets use the index curve and its quote convention.

Fixings are applied to a copy of the leg. The instrument itself is not changed.

## Prepayment functions

A conditional prepayment rate (CPR) is the annual fraction of surviving
principal expected to repay early. The model returns the probability
over **one exposure interval**. The pricer first collects scheduled
principal, then applies this probability to the remaining balance.
Future expected instalments and any balloon shrink in proportion.

| Assumption | Rust constructor | Annual CPR for the interval |
|---|---|---|
| Constant runoff | `PrepaymentModelConfiguration::constant_cpr(0.19)?` | 19% |
| Dated runoff | `PrepaymentModelConfiguration::dated_cpr(effective_rates)?` | Most recent rate effective at the interval start. Zero before the first date. |
| Incentive to refinance | `PrepaymentModelConfiguration::refinancing_incentive(0.04, 2.0, 0.15)?` | 4% plus twice the positive coupon saving, capped at 15% |

A year fraction of `t` gives `1 − (1 − CPR)^t`. A regular monthly
loan period uses `1/12`. Other periods use the coupon's day count.
With 100,000 outstanding and 20,000 due,
19% CPR over half a year prepays 8,000 and leaves 72,000.

```rust
# extern crate quantsupport;
use quantsupport::prelude::*;

fn main() -> Result<()> {
    let model = PrepaymentModelConfiguration::constant_cpr(0.19)?;
    let exposure = PrepaymentModelState::new(
        Date::new(2026, 1, 1), Date::new(2026, 7, 1),
        0.5, 80_000.0, 0.05, 0.03,
    );
    let early_repayment = exposure.outstanding_principal()
        * exposure.prepayment_probability(&model)?;
    assert!((early_repayment - 8_000.0).abs() < 1e-8);

    // All rates are annual decimals. The 5% coupon exceeds the benchmark
    // by two percentage points, raising annual CPR from 4% to 8%.
    let refinancing = PrepaymentModelConfiguration::refinancing_incentive(0.04, 2.0, 0.15)?;
    let expected_fraction = 1.0 - 0.92_f64.sqrt();
    assert!((exposure.prepayment_probability(&refinancing)? - expected_fraction).abs() < 1e-12);
    assert!(PrepaymentModelConfiguration::constant_cpr(1.1).is_err());
    Ok(())
}
```

For seasoned loans the pricer replays amortization
and assumed prepayments from origination, using historical fixings.

### Validation and custom assumptions

Each constructor returns the model directly or an error. Annual rates
must be finite and in `[0, 1]`. Dated rates require a nonempty sequence
of strictly increasing effective dates. Refinancing requires a finite,
nonnegative multiplier and a base CPR no higher than its cap.

`MakeLoan::with_custom_prepayment_model` takes priority over a supplied
built-in configuration. Implement `PrepaymentModel<T>::validate_parameters`
to check constraints on a custom rule when the loan accepts it.
Use `conditional_prepayment_probability` for observations available only
when the interval is reached. The valuation and projection both reject
nonfinite probabilities and values outside `[0, 1]`.

A closure with no static constraints can use the default validation.
For example, the following rule runs off 12% a year.

```rust
# extern crate quantsupport;
use quantsupport::prelude::*;

fn main() -> Result<()> {
    let custom_rule = |exposure: &PrepaymentModelState<f64>| -> Result<f64> {
        Ok(1.0 - 0.88_f64.powf(exposure.interval_year_fraction()))
    };
    let _builder = MakeLoan::<f64>::default().with_custom_prepayment_model(custom_rule);
    Ok(())
}
```

For refinancing, implement `requires_refinancing_benchmark` and select
the benchmark index on the loan pricer. The index
determines observation tenor. The benchmark excludes the commercial
spread, fees and transaction costs of a replacement loan.

### Changing the scalar type

`map_parameters` converts the annual assumptions to the target scalar
while preserving each effective date. `Recorded::scalar` treats a rate
as constant. To measure risk to CPR, register an active input with
`Recorded::new` during recording. Both choices produce the same type
of model. A custom function must use the target scalar directly.
This example explicitly installs a 12% CPR for the converted loan. To
keep a built-in rule, read `loan.prepayment_model().configuration()`
before converting the loan and apply `map_parameters` to those terms.

```rust
# extern crate quantsupport;
use quantsupport::prelude::*;
use std::sync::Arc;

fn record_loan(loan: Loan<f64>) -> Result<Loan<Recorded>> {
    let assumption = PrepaymentModelConfiguration::constant_cpr(0.12)?;
    let recorded_model = assumption.map_parameters(|_, rate| Recorded::scalar(rate))?;
    loan.into_scalar(Arc::new(recorded_model))
}
# fn main() {}
```

`Loan::into_scalar` and `LoanTrade::into_scalar` return a `Result`.
The conversion checks the supplied model before changing the cashflow
scalars. It keeps the original dates, principal and trade side.

## Valuation and cashflows

`LoanPricer` supports the standard requests. Cashflow reports use
`HandleCashflows` over three projected legs:

- leg 0: scheduled coupons and redemptions;
- leg 1: prepayment redemptions;
- leg 2: recovery redemptions.

Prepayment is projected from the loan's start, including periods before the
evaluation date. This needs the past coupon and refinancing fixings; a missing
fixing is an error.

Report window:

- `Request::Cashflows(true)` reports payments strictly after the evaluation
  date.
- `Request::Cashflows(false)` reports the whole schedule, including the initial
  advance.

The window does not change the PV. PV includes future receipts and excludes the
initial advance.

Floating rows show their `fixing_date`. Monthly coupons that share an annual
reset show the same date. Fixed and principal rows have no fixing date.

### Schedules and stubs

Payment schedules support forward or backward generation, month-end alignment,
`first_coupon_date`, and `next_to_last_coupon_date`.

- The first-coupon date ends an initial stub. The next-to-last date starts a
  final stub.
- `Backward` generation puts an automatic stub at the start. `Forward` puts it
  at the end.
- By default, French amortization keeps the same instalment for a stub. Interest
  uses the stub's actual accrual fraction, and the rest goes to principal.

### Floors and caps

Floating templates with a floor or cap become `OptionEmbeddedCoupon`. The
floor/cap is applied to the resolved index rate on the loan's accrual basis.
This is a cashflow projection only; it adds no option time value.

### Credit

With a borrower `credit_index`, receipts are weighted by the probability of
survival from the evaluation date. On default between payments, recovery on
the balance at the start of the period is paid on the period's payment date.
This is an approximation of recovery timing. Credit and prepayment affect only
the valuation, not the contract.

### Pricer settings

Set the refinancing benchmark and the fair-rate schedule option on the pricer.
By default there is no refinancing benchmark, and fair-rate trials keep the
existing amortization.

Configure a `FixedIncomeDiscountPolicy` explicitly. The loan has a payment
currency, and the policy chooses the discount curve. You can value the same
contract on ESTR, EURIBOR, or a funding curve by changing the policy.

### Sensitivities

Sensitivities are derivatives with respect to labelled market pillars.
Multiply a rate-quote derivative by 0.0001 to get the first-order PV change for
a one-basis-point rise. Refinancing and survival weights are included in AD.
Principal schedules that depend on rates are included in market
sensitivities.

## Fair rate and schedule choice

`FairRate` solves one fixed coupon or floating spread per segment of the
contract. A new segment starts when the fixed rate, spread, coupon type, or
floating index changes. Index resets do not start a new segment. The
evaluation date must be on or before the loan's start date.

The solver works segment by segment:

1. Shorten the loan to the end of the first segment and repay all remaining
   principal there.
2. Solve that segment's rate so the PV of receipts equals the PV of the
   original advance.
3. Fix that rate, extend the loan to the end of the next segment, and repeat.

Each solved part of the loan therefore lends at par, with the remaining
principal repaid at its end. Coupons with a floor or cap are not supported.

`Request::FairRate(index)` selects one zero-based segment and returns its rate
in `fair_rate`. Only the earlier segments needed for that target are solved.
Use separate evaluations for several targets. An invalid index is an error.

### Amortization during the solve

The pricer setting `rebuild_amortization_for_fair_rate` controls how trial
rates affect principal:

- `false` (default): keep the existing amortization schedule.
- `true`: on each trial, regenerate the French, bullet, or balloon schedule
  using the first trial coupon's all-in rate. Once the first segment is solved,
  its rate stays fixed for later trials. A custom leg needs explicit repayment
  details to use this mode.

Neither mode changes the original instrument. Both apply the French reset rule
when projecting receipts.

To rebuild, use `LoanPricer::default().with_fair_rate_amortization_rebuild(true)`.

The solver searches between -5% and 50%. It lowers the upper bound if a trial
rate would give an invalid amortization schedule. If it cannot bracket a
solution, it returns an error.

### Repricing with the solved rate

- In keep-amortization mode, keep the original initial amortization rate and
  change only the coupon or spread.
- In rebuild mode, use the solved all-in rate for amortization too.
- In both modes, keep the original coupon's day count, compounding, and
  frequency.

The mortgage example uses an Actual/360 fixed coupon. Reprice the loan with
`CashflowType::fixed(rate, DayCounter::Actual360)` so the interest on each
instalment accrues on the same basis as the original contract.

## Example and scenarios

Run `cargo run -p valuation-loans` for the complete example. It uses sample
EUR market and borrower-credit data in
`examples/valuation/loans/data/loan_*.json`.

`Scenario::new(vec![Shock::new(target, value, ScenarioType::Absolute)])`
creates a quote shock. `scenario.apply(&context)?` returns a
`MarketDataProvider` that pricers and `Evaluator` accept. The original context
is unchanged.

Funding-spread sensitivities keep the original quote identifiers
`ZeroRate_EUR_OTHER:FUNDINGSPREAD_<tenor>`. Multiply decimal-rate derivatives by
`0.0001` to get the approximate EUR change for a one-basis-point move.
