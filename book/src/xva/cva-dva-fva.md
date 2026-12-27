# Credit, funding and XVA risk

Credit and funding adjustments combine future exposure with assumptions about
counterparty credit, own credit, or funding cost. QuantSupport:

1. generates market paths and values the portfolio on them;
2. applies netting and variation margin to get the exposure;
3. applies an aggregator for each measure to each path.

This chapter gives the formulas used and the inputs held fixed when
sensitivities are computed.

Notation:

- \\(U_{p,k}\\) is the exposure after the netting and collateral rules for the
  adjustment;
- \\(D_k\\) is the system discount factor;
- \\(\Delta t_k\\) is the funding year fraction between consecutive grid dates.

The sums use the exposure at the end of each grid interval.

## CVA and DVA

For counterparty survival probability \\(Q_k\\) and recovery \\(R\\),

\\[
\mathrm{CVA}=(1-R)\frac1n
\sum_p\sum_{k=1}^{m}D_k\max(U_{p,k},0)(Q_{k-1}-Q_k).
\\]

- A flat spread \\(s\\) is converted to a hazard rate \\(\lambda=s/(1-R)\\),
  and then \\(Q(t)=e^{-\lambda t}\\).
- With a credit curve, survival is interpolated log-linearly, and the last
  hazard rate is extended beyond the final pillar.
- A credit spread is not a hazard rate. The recovery rate affects both the
  flat hazard rate and the loss amount.

DVA uses own-credit survival and recovery, and \\(\max(-U,0)\\). A negative
exposure therefore gives a positive DVA.

`XVAEngine::run` computes CVA and FVA only. For DVA, use `DVAAggregator` and its
factory from the lower-level interface.

Aggregators return named measures. They do not decide whether a measure is
added to or subtracted from a clean price. Choose and document that sign in
your application.

For flat credit spreads, the engine measures survival time using the domestic
curve's day-count convention. A calibrated credit curve uses its own convention
when interpolating survival probabilities. When you build a flat CVA or DVA
estimator directly, supply the day count used to quote the spread.

## Signed funding integration

FVA is

\\[
\mathrm{FVA}=\frac1n\sum_p\sum_{k=1}^{m}
D_k\\,U_{p,k}\\,s_f(t_k)\\,\Delta t_k.
\\]

- FVA uses signed exposure, so positive and negative contributions can cancel.
- One spread is used for both borrowing and lending. Separate borrowing and
  lending spreads are not supported.
- A lower EPE alone therefore does not tell you how FVA changes.

The funding spread can be flat, a dated curve of spreads, or derived from a
funding curve relative to the system curve. At the lower level, system discount
factors are optional. If you leave them out, the result is not discounted. The
high-level engine always supplies them.

For a flat funding spread, the engine uses the domestic curve's day count.
Forward spreads derived from a funding curve accrue on that curve's basis.
An explicit spread curve uses the basis in its rate definition. When both
curves apply, the engine adds the two accruals for each interval. For example,
a 90-day interval with a 20 bp forward spread on ACT/365 and a 40 bp overlay
on ACT/360 contributes `0.002 × 90/365 + 0.004 × 90/360` per unit of signed
exposure before discounting.

## What the returned sensitivities mean

The engine returns one list of labelled derivatives for the whole run.

- Rate-path inputs can carry risk back through curve calibration to the
  market quotes.
- Fixed model lambda and the configured correlations are not reported as risk
  factors.
- For a calibrated Gaussian model, volatility risk is reported against the
  original surface or cube quotes. Each quote can affect two adjacent
  intervals because the second interval starts with variance accumulated
  in the first. A 3.5% strike between 3% and 5% puts 75% of the interpolated
  volatility change on the lower strike and 25% on the upper strike under
  linear interpolation. The calculation holds curves and strikes fixed.
  To check a derivative, bump a single decimal quote up and down, recalibrate
  the full schedule and revalue on the same simulated draws. Divide the
  difference in total adjustments by twice the bump. For Black volatility,
  multiply that derivative by 0.01 to express it per volatility percentage point.
- The system discount factors \\(D_k\\) are held fixed. A quote scenario that
  recomputes them can therefore differ from the reported derivative.

### Credit-curve CVA

The engine treats each survival probability as an independent AD input.
`<set>.CVA.survival_per_unit.<index>.<date>` measures CVA in reporting
currency per unit of survival probability at that date. Recovery has its own
label.

Call `engine.run_with_cs01(&mut netting_sets)?` to obtain the usual exposure
result and a separate list of CDS sensitivities. For a par spread \\(s_j\\)
expressed as a decimal and survival probabilities \\(Q_i\\), the engine
calculates the first-order change in CVA for a one basis point increase as

\\[
\mathrm{CS01}_j = 10^{-4}\sum_i
\frac{\partial \mathrm{CVA}}{\partial Q_i}
\frac{\partial Q_i}{\partial s_j}.
\\]

The sum includes every survival node affected by the quote. The credit
bootstrap supplies the second factor. Exposures, discounts, funding and
recovery stay fixed. Each row identifies the netting set, quote, currency
and amount per basis point. A credit curve with missing or inconsistent
calibration data returns an error when this projection is requested. Flat
credit spreads produce no CDS rows.

### Funding

`<set>.FVA.derived_forward_spread_per_unit.<index>.<date>` measures FVA in
reporting currency per unit of annual decimal forward spread. The date marks
the end of the funding interval. The engine holds the funding and system
curves fixed when differentiating this spread. An explicit funding-spread
overlay has its own dated zero-rate inputs. The example reports these inputs
separately from CDS CS01.

### Validation

The value and its gradient use the same paths and share the same sampling
noise. To check a sensitivity, run with the same seed and a carefully chosen
bump. Compare like with like: a full quote shock rebuilds more than a
derivative to a survival pillar, spread, or model input includes. When you
report a sensitivity, state what input it is for, its units, and what was held
fixed.
