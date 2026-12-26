//! Pathwise CVA, DVA, and signed funding-adjustment estimators.
//!
//! Each [estimator](crate::xva::aggregator::XvaAggregator) divides the
//! contribution of one path by the total path count.
//! Sum these contributions across paths to obtain the adjustment.

use crate::{
    ad::{scalar::Scalar, Recorded},
    rates::yieldtermstructure::zeroratetermstructure::ZeroRateTermStructure,
    time::{date::Date, daycounter::DayCounter},
    xva::aggregationplan::{AggregationPlan, ExposureTransform},
};

/// Aggregates dated NPVs from one path into one normalized adjustment contribution.
///
/// Construct the aggregator before `Recording::checkpoint` so its credit
/// and funding inputs remain available to every path.
pub trait XvaAggregator<T: Scalar>: Send + Sync {
    /// Prepares bucket coefficients for native aggregation, when supported.
    /// The default keeps custom aggregators explicitly unsupported by compiled execution.
    fn compiled_plan(&self, _dates: &[Date]) -> Option<AggregationPlan<T>> {
        None
    }

    /// Human-readable name for this measure (e.g. `"CVA"`, `"DVA"`).
    fn name(&self) -> &'static str;

    /// Combines dated NPVs into one contribution for the implementing measure.
    ///
    /// `npvs[d]` is the portfolio NPV at `dates[d]`.
    /// The returned `T` is the root for `differentiate_accumulating()`.
    fn aggregate_path(&self, npvs: &[T], dates: &[Date]) -> T;
}

/// A path aggregator and the inputs used to report its sensitivities.
pub struct AggregatorBundle {
    /// Evaluates each path using the same model inputs.
    pub aggregator: Box<dyn XvaAggregator<Recorded>>,
    /// Labelled inputs whose derivatives accumulate across the worker's paths.
    pub leaves: Vec<(String, Recorded)>,
}

/// Builds a separate [`XvaAggregator`] for each worker's recording.
pub trait XvaAggregatorFactory: Send + Sync {
    /// Human-readable name for the XVA measure (e.g. `"CVA"`).
    fn name(&self) -> &'static str;

    /// Records the inputs and bucket weights before the first path.
    fn create_aggregator(&self, ref_date: Date, dates: &[Date]) -> AggregatorBundle;
}

/// Unilateral CVA loss magnitude using right-endpoint positive exposure.
///
/// One path contributes
/// `(1-R)/n_paths * sum(d=1.., max(V[d],0) * (S[d-1]-S[d]) * DF[d])`.
/// Discount factors are one unless explicitly supplied. Default probabilities
/// and discount factors are deterministic; this is not a joint default/exposure
/// model and does not model wrong-way risk.
pub struct CvaAggregator<T: Scalar> {
    /// Loss-given-default: `1 − R`.
    lgd: T,
    /// Survival probabilities at each simulation date: `S(t_d) = exp(−λ t_d)`.
    survival_probs: Vec<T>,
    /// System-curve discount factors `DF(0, t_d)` at each simulation date.
    /// When absent, exposures are aggregated undiscounted.
    system_discounts: Option<Vec<f64>>,
    /// `1 / n_paths`.
    inv_n: f64,
}

impl<T: Scalar> CvaAggregator<T> {
    /// Creates a flat-hazard CVA estimator from an annual decimal credit spread.
    ///
    /// `credit_spread` is not the hazard rate: the implementation sets
    /// `hazard = credit_spread / (1-recovery)` and
    /// `S(t) = exp(-hazard * ACT/365(ref_date,t))`. Recovery is a fraction,
    /// for example `0.4`, and `n_paths` must be positive. Callers must supply
    /// finite inputs with `0 <= recovery < 1` and nonnegative spread; this
    /// constructor does not validate them.
    ///
    /// If `credit_spread` and `recovery` are `Recorded` leaves on the capture,
    /// credit sensitivities propagate automatically.  For no credit
    /// sensitivities, pass `T::scalar(val)` constants.
    pub fn new(
        credit_spread: T,
        recovery: T,
        n_paths: usize,
        ref_date: Date,
        dates: &[Date],
    ) -> Self {
        let lgd = T::one().sub_val(recovery);
        let hazard_rate = credit_spread.div_val(lgd);
        let dc = DayCounter::Actual365;
        let survival_probs: Vec<T> = dates
            .iter()
            .map(|d| {
                let t = dc.year_fraction(ref_date, *d);
                hazard_rate.neg_val().mul_val(T::scalar(t)).exp()
            })
            .collect();
        Self {
            lgd,
            survival_probs,
            system_discounts: None,
            inv_n: 1.0 / f64::from(u32::try_from(n_paths).unwrap_or(u32::MAX)),
        }
    }

    /// Creates a CVA estimator from survival probabilities aligned with the
    /// full simulation date grid, including its first date.
    ///
    /// Callers must supply a positive path count and valid nonincreasing
    /// survival probabilities. Input lengths and domains are not validated.
    pub fn from_survival_probs(recovery: T, survival_probs: Vec<T>, n_paths: usize) -> Self {
        Self {
            lgd: T::one().sub_val(recovery),
            survival_probs,
            system_discounts: None,
            inv_n: 1.0 / f64::from(u32::try_from(n_paths).unwrap_or(u32::MAX)),
        }
    }

    /// Sets the system-curve discount factors `DF(0, t_d)` applied to the
    /// exposures so that CVA is expressed in present-value terms.
    ///
    /// Provide one factor per simulation date. These `f64` factors do not
    /// propagate discount-curve sensitivities through this multiplication.
    #[must_use]
    pub fn with_system_discounts(mut self, discounts: Vec<f64>) -> Self {
        self.system_discounts = Some(discounts);
        self
    }
}

impl<T: Scalar> XvaAggregator<T> for CvaAggregator<T> {
    /// Builds the numerical exposure transform and current adjustment coefficients.
    fn compiled_plan(&self, dates: &[Date]) -> Option<AggregationPlan<T>> {
        let weights = dates
            .iter()
            .enumerate()
            .map(|(d, _)| {
                if d == 0 {
                    T::zero()
                } else {
                    let probability = self.survival_probs[d - 1].sub_val(self.survival_probs[d]);
                    self.system_discounts
                        .as_ref()
                        .map_or(probability, |dfs| probability.mul_val(T::scalar(dfs[d])))
                }
            })
            .collect();
        Some(AggregationPlan::new(
            ExposureTransform::Positive,
            weights,
            self.lgd.mul_val(T::scalar(self.inv_n)),
        ))
    }

    fn name(&self) -> &'static str {
        "CVA"
    }

    fn aggregate_path(&self, npvs: &[T], dates: &[Date]) -> T {
        let mut c_p = T::zero();
        let n = dates.len().min(npvs.len());
        for (d, npv) in npvs.iter().enumerate().take(n).skip(1) {
            let mut exposure = npv.max_val(T::zero());
            if let Some(dfs) = &self.system_discounts {
                exposure = exposure.mul_val(T::scalar(dfs[d]));
            }
            let delta_pd = self.survival_probs[d - 1].sub_val(self.survival_probs[d]);
            c_p = c_p.add_val(exposure.mul_val(delta_pd));
        }
        c_p.mul_val(self.lgd).mul_val(T::scalar(self.inv_n))
    }
}

/// Unilateral DVA benefit magnitude from right-endpoint `max(-V, 0)`.
///
/// The formula mirrors [`CvaAggregator`] using own-default probabilities. The
/// returned positive magnitude is not automatically added to a clean value.
pub struct DvaAggregator<T: Scalar> {
    lgd: T,
    survival_probs: Vec<T>,
    system_discounts: Option<Vec<f64>>,
    inv_n: f64,
}

impl<T: Scalar> DvaAggregator<T> {
    /// Creates a DVA estimator with `hazard = own_spread / (1-own_recovery)`.
    ///
    /// Spreads are annual decimals, recovery is a fraction, and survival time
    /// uses ACT/365. A positive path count and valid finite inputs are required
    /// but not checked; in particular, own recovery must be less than one.
    pub fn new(
        own_spread: T,
        own_recovery: T,
        n_paths: usize,
        ref_date: Date,
        dates: &[Date],
    ) -> Self {
        let lgd = T::one().sub_val(own_recovery);
        let hazard_rate = own_spread.div_val(lgd);
        let dc = DayCounter::Actual365;
        let survival_probs: Vec<T> = dates
            .iter()
            .map(|d| {
                let t = dc.year_fraction(ref_date, *d);
                hazard_rate.neg_val().mul_val(T::scalar(t)).exp()
            })
            .collect();
        Self {
            lgd,
            survival_probs,
            system_discounts: None,
            inv_n: 1.0 / f64::from(u32::try_from(n_paths).unwrap_or(u32::MAX)),
        }
    }

    /// Sets the system-curve discount factors `DF(0, t_d)` applied to the
    /// exposures so that DVA is expressed in present-value terms.
    #[must_use]
    pub fn with_system_discounts(mut self, discounts: Vec<f64>) -> Self {
        self.system_discounts = Some(discounts);
        self
    }
}

impl<T: Scalar> XvaAggregator<T> for DvaAggregator<T> {
    /// Builds the numerical exposure transform and current adjustment coefficients.
    fn compiled_plan(&self, dates: &[Date]) -> Option<AggregationPlan<T>> {
        let weights = dates
            .iter()
            .enumerate()
            .map(|(d, _)| {
                if d == 0 {
                    T::zero()
                } else {
                    let probability = self.survival_probs[d - 1].sub_val(self.survival_probs[d]);
                    self.system_discounts
                        .as_ref()
                        .map_or(probability, |dfs| probability.mul_val(T::scalar(dfs[d])))
                }
            })
            .collect();
        Some(AggregationPlan::new(
            ExposureTransform::Negative,
            weights,
            self.lgd.mul_val(T::scalar(self.inv_n)),
        ))
    }

    fn name(&self) -> &'static str {
        "DVA"
    }

    fn aggregate_path(&self, npvs: &[T], dates: &[Date]) -> T {
        let mut d_p = T::zero();
        let n = dates.len().min(npvs.len());
        for (d, npv) in npvs.iter().enumerate().take(n).skip(1) {
            let mut exposure = npv.neg_val().max_val(T::zero());
            if let Some(dfs) = &self.system_discounts {
                exposure = exposure.mul_val(T::scalar(dfs[d]));
            }
            let delta_pd = self.survival_probs[d - 1].sub_val(self.survival_probs[d]);
            d_p = d_p.add_val(exposure.mul_val(delta_pd));
        }
        d_p.mul_val(self.lgd).mul_val(T::scalar(self.inv_n))
    }
}

/// Funding spread term used by the [`FvaAggregator`]: either a single flat
/// spread or one spread per simulation date.
enum FundingSpreadTerm<T> {
    /// Flat spread applied to every accrual bucket.
    Flat(T),
    /// `spreads[d]` applies over the bucket ending at simulation date `d`.
    PerDate(Vec<T>),
}

/// Signed funding adjustment using right-endpoint exposure and ACT/365 buckets.
///
/// One path contributes
/// `sum(d=1.., V[d] * spread[d] * ACT/365(dates[d-1],dates[d]) * DF[d]) / n_paths`.
/// Unlike CVA, this does not replace exposure with its positive part and does
/// not multiply by a survival probability. Negative exposure can therefore
/// produce negative FVA. Discount factors default to one.
pub struct FvaAggregator<T: Scalar> {
    spread: FundingSpreadTerm<T>,
    system_discounts: Option<Vec<f64>>,
    inv_n: f64,
}

impl<T: Scalar> FvaAggregator<T> {
    /// Creates an FVA estimator with a flat annual decimal funding spread.
    ///
    /// `0.005` denotes 50 bp. The caller must supply a positive path count;
    /// this constructor does not validate it.
    pub fn new(funding_spread: T, n_paths: usize) -> Self {
        Self {
            spread: FundingSpreadTerm::Flat(funding_spread),
            system_discounts: None,
            inv_n: 1.0 / f64::from(u32::try_from(n_paths).unwrap_or(u32::MAX)),
        }
    }

    /// Creates an FVA aggregator with a time-dependent funding spread.
    ///
    /// `spreads[d]` is the spread applied over the accrual bucket ending at
    /// simulation date `d` (one entry per simulation date, e.g. interpolated
    /// from a funding spread curve). Spreads are annual decimals. Index zero
    /// is retained for grid alignment but is not used in the bucket sum.
    /// Lengths and the required positive path count are not validated.
    #[must_use]
    pub fn from_spreads(spreads: Vec<T>, n_paths: usize) -> Self {
        Self {
            spread: FundingSpreadTerm::PerDate(spreads),
            system_discounts: None,
            inv_n: 1.0 / f64::from(u32::try_from(n_paths).unwrap_or(u32::MAX)),
        }
    }

    /// Sets the system-curve discount factors `DF(0, t_d)` applied to the
    /// funding cost so that FVA is expressed in present-value terms.
    #[must_use]
    pub fn with_system_discounts(mut self, discounts: Vec<f64>) -> Self {
        self.system_discounts = Some(discounts);
        self
    }
}

impl<T: Scalar> XvaAggregator<T> for FvaAggregator<T> {
    /// Builds the numerical exposure transform and current adjustment coefficients.
    fn compiled_plan(&self, dates: &[Date]) -> Option<AggregationPlan<T>> {
        let weights = dates
            .iter()
            .enumerate()
            .map(|(d, date)| {
                if d == 0 {
                    return T::zero();
                }
                let spread = match &self.spread {
                    FundingSpreadTerm::Flat(s) => *s,
                    FundingSpreadTerm::PerDate(v) => v[d],
                };
                let weight = spread.mul_val(T::scalar(
                    DayCounter::Actual365.year_fraction(dates[d - 1], *date),
                ));
                self.system_discounts
                    .as_ref()
                    .map_or(weight, |dfs| weight.mul_val(T::scalar(dfs[d])))
            })
            .collect();
        Some(AggregationPlan::new(
            ExposureTransform::Signed,
            weights,
            T::scalar(self.inv_n),
        ))
    }

    fn name(&self) -> &'static str {
        "FVA"
    }

    fn aggregate_path(&self, npvs: &[T], dates: &[Date]) -> T {
        let dc = DayCounter::Actual365;
        let mut f_p = T::zero();
        for d in 1..dates.len().min(npvs.len()) {
            let dt = dc.year_fraction(dates[d - 1], dates[d]);
            let spread = match &self.spread {
                FundingSpreadTerm::Flat(s) => *s,
                FundingSpreadTerm::PerDate(v) => v[d],
            };
            let mut term = npvs[d].mul_val(spread).mul_val(T::scalar(dt));
            if let Some(dfs) = &self.system_discounts {
                term = term.mul_val(T::scalar(dfs[d]));
            }
            f_p = f_p.add_val(term);
        }
        f_p.mul_val(T::scalar(self.inv_n))
    }
}

/// Factory for [`CvaAggregator`].
pub struct CvaFactory {
    /// Flat counterparty credit spread used to derive default probabilities.
    pub credit_spread: f64,
    /// Counterparty recovery rate.
    pub recovery: f64,
    /// Number of Monte Carlo paths used to normalize the aggregate.
    pub n_paths: usize,
    /// System-curve discount factors `DF(0, t_d)` at the simulation dates.
    pub system_dfs: Option<Vec<f64>>,
}

impl XvaAggregatorFactory for CvaFactory {
    fn name(&self) -> &'static str {
        "CVA"
    }

    fn create_aggregator(&self, ref_date: Date, dates: &[Date]) -> AggregatorBundle {
        let cs = Recorded::new(self.credit_spread);
        let rec = Recorded::new(self.recovery);
        let mut agg = CvaAggregator::new(cs, rec, self.n_paths, ref_date, dates);
        if let Some(dfs) = &self.system_dfs {
            agg = agg.with_system_discounts(dfs.clone());
        }
        AggregatorBundle {
            aggregator: Box::new(agg),
            leaves: vec![
                ("CVA.credit_spread".to_string(), cs),
                ("CVA.recovery".to_string(), rec),
            ],
        }
    }
}

/// Factory for a CVA aggregator driven by a bootstrapped credit curve.
///
/// Survival probabilities at the simulation dates are log-linearly
/// interpolated between the curve pillars (flat-hazard extrapolation beyond
/// the last pillar). Each pillar sensitivity measures the change in CVA per
/// unit of survival probability at that date. `CVA.recovery` measures the
/// change per unit of recovery with the survival curve held fixed.
/// System discount factors stay fixed during differentiation.
///
/// Use [`crate::xva::engine::XvaEngine::run_with_cs01`] to project survival
/// sensitivities to CDS par spreads using the credit calibration Jacobian.
pub struct CreditCurveCvaFactory {
    /// Pillar dates of the credit curve (strictly after the reference date).
    pub pillar_dates: Vec<Date>,
    /// Survival probabilities at the pillar dates.
    pub pillar_survivals: Vec<f64>,
    /// Labels for the survival probability at each pillar.
    pub pillar_labels: Vec<String>,
    /// Counterparty recovery rate.
    pub recovery: f64,
    /// Number of Monte Carlo paths.
    pub n_paths: usize,
    /// Day counter of the credit curve.
    pub day_counter: DayCounter,
    /// System-curve discount factors `DF(0, t_d)` at the simulation dates.
    pub system_dfs: Option<Vec<f64>>,
}

impl CreditCurveCvaFactory {
    /// Log-linear survival interpolation at time `t` (year fraction from the
    /// reference date), with flat-hazard extrapolation beyond the last pillar.
    fn survival_at(t: f64, pillar_times: &[f64], leaves: &[Recorded]) -> Recorded {
        let n = pillar_times.len();
        if t <= 0.0 || n == 0 {
            return Recorded::scalar(1.0);
        }
        // Before or at the first pillar: interpolate between (0, S=1) and t_1.
        if t <= pillar_times[0] {
            let w = t / pillar_times[0];
            return leaves[0].ln().mul_val(Recorded::scalar(w)).exp();
        }
        // Between pillars.
        for k in 1..n {
            if t <= pillar_times[k] {
                let w = (t - pillar_times[k - 1]) / (pillar_times[k] - pillar_times[k - 1]);
                let ln_s = leaves[k - 1].ln().add_val(
                    leaves[k]
                        .ln()
                        .sub_val(leaves[k - 1].ln())
                        .mul_val(Recorded::scalar(w)),
                );
                return ln_s.exp();
            }
        }
        // Beyond the last pillar: flat hazard from the last bucket.
        let last = n - 1;
        let (t_prev, ln_prev) = if n >= 2 {
            (pillar_times[last - 1], leaves[last - 1].ln())
        } else {
            (0.0, Recorded::scalar(0.0))
        };
        let dt_bucket = pillar_times[last] - t_prev;
        let hazard = ln_prev
            .sub_val(leaves[last].ln())
            .div_val(Recorded::scalar(dt_bucket));
        leaves[last]
            .ln()
            .sub_val(hazard.mul_val(Recorded::scalar(t - pillar_times[last])))
            .exp()
    }
}

impl XvaAggregatorFactory for CreditCurveCvaFactory {
    fn name(&self) -> &'static str {
        "CVA"
    }

    fn create_aggregator(&self, ref_date: Date, dates: &[Date]) -> AggregatorBundle {
        // Tracked leaves: one per pillar survival + recovery.
        let pillar_leaves: Vec<Recorded> = self
            .pillar_survivals
            .iter()
            .map(|s| Recorded::new(*s))
            .collect();
        let rec = Recorded::new(self.recovery);

        let pillar_times: Vec<f64> = self
            .pillar_dates
            .iter()
            .map(|d| self.day_counter.year_fraction(ref_date, *d))
            .collect();

        let survival_probs: Vec<Recorded> = dates
            .iter()
            .map(|d| {
                let t = self.day_counter.year_fraction(ref_date, *d);
                Self::survival_at(t, &pillar_times, &pillar_leaves)
            })
            .collect();

        let mut agg = CvaAggregator::from_survival_probs(rec, survival_probs, self.n_paths);
        if let Some(dfs) = &self.system_dfs {
            agg = agg.with_system_discounts(dfs.clone());
        }

        let mut leaves: Vec<(String, Recorded)> = self
            .pillar_labels
            .iter()
            .zip(&pillar_leaves)
            .map(|(label, leaf)| (format!("CVA.{label}"), *leaf))
            .collect();
        leaves.push(("CVA.recovery".to_string(), rec));

        AggregatorBundle {
            aggregator: Box::new(agg),
            leaves,
        }
    }
}

/// Factory for [`DvaAggregator`].
pub struct DvaFactory {
    /// Flat own-credit spread used to derive default probabilities.
    pub own_spread: f64,
    /// Own recovery rate.
    pub own_recovery: f64,
    /// Number of Monte Carlo paths used to normalize the aggregate.
    pub n_paths: usize,
}

impl XvaAggregatorFactory for DvaFactory {
    fn name(&self) -> &'static str {
        "DVA"
    }

    fn create_aggregator(&self, ref_date: Date, dates: &[Date]) -> AggregatorBundle {
        let sp = Recorded::new(self.own_spread);
        let rec = Recorded::new(self.own_recovery);
        let agg = DvaAggregator::new(sp, rec, self.n_paths, ref_date, dates);
        AggregatorBundle {
            aggregator: Box::new(agg),
            leaves: vec![
                ("DVA.own_spread".to_string(), sp),
                ("DVA.own_recovery".to_string(), rec),
            ],
        }
    }
}

/// Factory for [`FvaAggregator`].
pub struct FvaFactory {
    /// Flat funding spread applied to the simulated exposure profile.
    pub funding_spread: f64,
    /// Number of Monte Carlo paths used to normalize the aggregate.
    pub n_paths: usize,
    /// System-curve discount factors `DF(0, t_d)` at the simulation dates.
    pub system_dfs: Option<Vec<f64>>,
}

impl XvaAggregatorFactory for FvaFactory {
    fn name(&self) -> &'static str {
        "FVA"
    }

    fn create_aggregator(&self, _ref_date: Date, _dates: &[Date]) -> AggregatorBundle {
        let fs = Recorded::new(self.funding_spread);
        let mut agg = FvaAggregator::new(fs, self.n_paths);
        if let Some(dfs) = &self.system_dfs {
            agg = agg.with_system_discounts(dfs.clone());
        }
        AggregatorBundle {
            aggregator: Box::new(agg),
            leaves: vec![("FVA.funding_spread".to_string(), fs)],
        }
    }
}

/// Factory for an FVA aggregator driven by a funding spread term structure.
///
/// Curve-implied spreads use linear interpolation with flat extrapolation.
/// An explicit zero-rate curve uses its own interpolation and conventions.
/// Numerical pillar spreads become independent tracked leaves, labeled with
/// `"FVA."` prefixes. If the spreads were derived from funding and system
/// curves, this factory does not replay that derivation or either curve's
/// original quote calibration. The derivatives are per unit decimal spread.
/// An explicit spread curve contributes separate dated zero-rate leaves.
/// Optional numerical system discount factors are held fixed during AD.
pub struct FundingCurveFvaFactory {
    /// Pillar dates of the funding spread curve.
    pub pillar_dates: Vec<Date>,
    /// Funding spreads at the pillar dates.
    pub pillar_spreads: Vec<f64>,
    /// Labels for the annual decimal forward spread at each pillar.
    pub pillar_labels: Vec<String>,
    /// Reusable curve of annualized spreads, optionally added to the
    /// funding-index basis. Validate it at simulation dates before use.
    pub spread_curve: Option<ZeroRateTermStructure>,
    /// Number of Monte Carlo paths.
    pub n_paths: usize,
    /// Day counter used to convert dates into year fractions.
    pub day_counter: DayCounter,
    /// System-curve discount factors `DF(0, t_d)` at the simulation dates.
    pub system_dfs: Option<Vec<f64>>,
}

impl FundingCurveFvaFactory {
    /// Linear spread interpolation at time `t` (year fraction from the
    /// reference date), with flat extrapolation on both sides.
    fn spread_at(t: f64, pillar_times: &[f64], leaves: &[Recorded]) -> Recorded {
        let n = pillar_times.len();
        if n == 0 {
            return Recorded::scalar(0.0);
        }
        if t <= pillar_times[0] {
            return leaves[0];
        }
        for k in 1..n {
            if t <= pillar_times[k] {
                let w = (t - pillar_times[k - 1]) / (pillar_times[k] - pillar_times[k - 1]);
                return leaves[k - 1].add_val(
                    leaves[k]
                        .sub_val(leaves[k - 1])
                        .mul_val(Recorded::scalar(w)),
                );
            }
        }
        leaves[n - 1]
    }
}

impl XvaAggregatorFactory for FundingCurveFvaFactory {
    fn name(&self) -> &'static str {
        "FVA"
    }

    fn create_aggregator(&self, ref_date: Date, dates: &[Date]) -> AggregatorBundle {
        // Tracked leaves: one per pillar spread (base curve + overlay).
        let pillar_leaves: Vec<Recorded> = self
            .pillar_spreads
            .iter()
            .map(|s| Recorded::new(*s))
            .collect();
        let spread_curve = self
            .spread_curve
            .as_ref()
            .map(ZeroRateTermStructure::to_dual);

        let pillar_times: Vec<f64> = self
            .pillar_dates
            .iter()
            .map(|d| self.day_counter.year_fraction(ref_date, *d))
            .collect();
        let spreads: Vec<Recorded> = dates
            .iter()
            .map(|d| {
                let t = self.day_counter.year_fraction(ref_date, *d);
                let base = Self::spread_at(t, &pillar_times, &pillar_leaves);
                spread_curve.as_ref().map_or(base, |curve| {
                    base.add_val(curve.zero_rate(*d).unwrap_or_else(|error| {
                        panic!("Funding curve must be validated before aggregation: {error}")
                    }))
                })
            })
            .collect();

        let mut agg = FvaAggregator::from_spreads(spreads, self.n_paths);
        if let Some(dfs) = &self.system_dfs {
            agg = agg.with_system_discounts(dfs.clone());
        }

        let leaves: Vec<(String, Recorded)> = self
            .pillar_labels
            .iter()
            .zip(&pillar_leaves)
            .map(|(label, leaf)| (format!("FVA.{label}"), *leaf))
            .chain(
                spread_curve
                    .iter()
                    .flat_map(|curve| curve.dates().iter().zip(curve.rates()))
                    .map(|(date, leaf)| (format!("FVA.funding_spread.{date}"), *leaf)),
            )
            .collect();

        AggregatorBundle {
            aggregator: Box::new(agg),
            leaves,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ad::{Recording, RecordingScope},
        time::enums::TimeUnit,
        utils::errors::Result as QSResult,
    };
    use std::iter::once;

    const DC: DayCounter = DayCounter::Actual365;

    #[test]
    fn funding_curve_reuses_zero_rate_interpolation() -> QSResult<()> {
        use crate::{
            math::interpolation::interpolator::Interpolator, rates::interestrate::RateDefinition,
        };
        let reference = Date::new(2026, 1, 1);
        let dates = sim_dates(reference, &[12, 24])?;
        let curve = ZeroRateTermStructure::new(
            reference,
            vec![reference, dates[2]],
            vec![0.002, 0.008],
            RateDefinition::default(),
            Interpolator::LogLinear,
            true,
        )?;
        let expected = dates
            .windows(2)
            .map(|pair| {
                curve
                    .zero_rate(pair[1])
                    .map(|spread| 1_000.0 * spread * DC.year_fraction(pair[0], pair[1]))
            })
            .sum::<QSResult<f64>>()?;
        let factory = FundingCurveFvaFactory {
            pillar_dates: vec![],
            pillar_spreads: vec![],
            pillar_labels: vec![],
            spread_curve: Some(curve),
            n_paths: 1,
            day_counter: DC,
            system_dfs: None,
        };
        let _scope = RecordingScope::new();
        Recording::start();
        let bundle = factory.create_aggregator(reference, &dates);
        let npvs = vec![Recorded::scalar(1_000.0); dates.len()];
        let result = bundle.aggregator.aggregate_path(&npvs, &dates);
        result.differentiate()?;
        assert!((result.value() - expected).abs() < 1e-12);
        assert_eq!(bundle.leaves.len(), 2);
        assert!(bundle
            .leaves
            .iter()
            .all(|(_, leaf)| leaf.derivative().is_ok_and(|value| value > 0.0)));
        Recording::stop();
        Ok(())
    }

    fn sim_dates(reference: Date, months: &[i32]) -> QSResult<Vec<Date>> {
        once(Ok(reference))
            .chain(
                months
                    .iter()
                    .map(|&month| reference.advance(month, TimeUnit::Months)),
            )
            .collect()
    }

    fn pillar_dates(reference: Date, years: &[i32]) -> QSResult<Vec<Date>> {
        years
            .iter()
            .map(|&year| reference.advance(year, TimeUnit::Years))
            .collect()
    }

    /// For constant positive exposure `E`, the CVA sum telescopes exactly to
    /// `E · LGD · (1 − S(t_last))` with `S(t) = exp(−(s/LGD)·t)`.
    #[test]
    fn cva_constant_exposure_telescopes() -> QSResult<()> {
        let ref_date = Date::new(2025, 1, 2);
        let dates = sim_dates(ref_date, &[3, 6, 9, 12, 24, 36])?;
        let (spread, recovery, exposure) = (0.02_f64, 0.4_f64, 1_000.0_f64);
        let lgd = 1.0 - recovery;

        let agg = CvaAggregator::<f64>::new(spread, recovery, 1, ref_date, &dates);
        let npvs = vec![exposure; dates.len()];
        let cva = agg.aggregate_path(&npvs, &dates);

        let t_last = DC.year_fraction(ref_date, dates[dates.len() - 1]);
        let expected = exposure * lgd * (1.0 - (-(spread / lgd) * t_last).exp());
        assert!(
            (cva - expected).abs() < 1e-12 * expected,
            "telescoping CVA {cva} vs analytic {expected}"
        );
        Ok(())
    }

    #[test]
    fn cva_and_dva_use_opposite_sides_of_exposure() -> QSResult<()> {
        let reference = Date::new(2025, 1, 2);
        for (months, spread, recovery, paths, amount) in [
            (&[6, 12, 24][..], 0.02, 0.4, 1, 500.0),
            (&[3, 12, 30, 60][..], 0.015, 0.35, 4, 750.0),
        ] {
            let dates = sim_dates(reference, months)?;
            let cva = CvaAggregator::<f64>::new(spread, recovery, paths, reference, &dates);
            let dva = DvaAggregator::<f64>::new(spread, recovery, paths, reference, &dates);
            let positive = vec![amount; dates.len()];
            let negative = vec![-amount; dates.len()];
            assert!(cva.aggregate_path(&negative, &dates).abs() < 1e-15);
            assert!(dva.aggregate_path(&positive, &dates).abs() < 1e-15);
            let loss = cva.aggregate_path(&positive, &dates);
            let benefit = dva.aggregate_path(&negative, &dates);
            assert!(loss > 0.0 && (loss - benefit).abs() < 1e-14 * loss);
        }
        Ok(())
    }

    fn funding_curve(reference: Date, spreads: [f64; 2]) -> QSResult<FundingCurveFvaFactory> {
        Ok(FundingCurveFvaFactory {
            pillar_dates: pillar_dates(reference, &[1, 3])?,
            pillar_spreads: spreads.to_vec(),
            pillar_labels: vec!["1Y".into(), "3Y".into()],
            spread_curve: None,
            n_paths: 1,
            day_counter: DC,
            system_dfs: None,
        })
    }

    /// Constant exposure and spread give FVA equal to their product times elapsed years.
    #[test]
    fn fva_constant_npv_analytic() -> QSResult<()> {
        let ref_date = Date::new(2025, 1, 2);
        let dates = sim_dates(ref_date, &[6, 12, 24, 48])?;
        let (funding_spread, exposure) = (0.005_f64, 2_000.0_f64);
        let npvs = vec![exposure; dates.len()];

        let agg = FvaAggregator::<f64>::new(funding_spread, 1);
        let fva = agg.aggregate_path(&npvs, &dates);
        let t_last = DC.year_fraction(ref_date, dates[dates.len() - 1]);
        let expected = exposure * funding_spread * t_last;
        assert!(
            (fva - expected).abs() < 1e-12 * expected,
            "FVA {fva} vs analytic {expected}"
        );

        let discounted = FvaAggregator::<f64>::new(funding_spread, 1)
            .with_system_discounts(vec![1.0; dates.len()])
            .aggregate_path(&npvs, &dates);
        assert!((discounted - fva).abs() < 1e-15 * fva.abs());

        let curve_factory = funding_curve(ref_date, [funding_spread; 2])?;
        let flat_factory = FvaFactory {
            funding_spread,
            n_paths: 1,
            system_dfs: None,
        };

        let _scope = RecordingScope::new();
        Recording::start();
        let curve_bundle = curve_factory.create_aggregator(ref_date, &dates);
        let flat_bundle = flat_factory.create_aggregator(ref_date, &dates);

        let npvs = vec![Recorded::scalar(exposure); dates.len()];
        let from_curve = curve_bundle
            .aggregator
            .aggregate_path(&npvs, &dates)
            .value();
        let from_flat = flat_bundle.aggregator.aggregate_path(&npvs, &dates).value();
        Recording::stop();

        assert!((from_flat - expected).abs() < 1e-12 * expected);
        assert!(
            (from_curve - from_flat).abs() < 1e-12 * from_flat.abs(),
            "curve-driven FVA {from_curve} vs flat FVA {from_flat}"
        );
        assert!(
            curve_bundle.leaves.iter().any(|(l, _)| l == "FVA.1Y"),
            "pillar leaves must be labeled with the pillar ids"
        );
        Ok(())
    }

    /// System discounting scales each bucket by `DF(t_d)`; verify against a
    /// direct hand-computed sum.
    #[test]
    fn cva_system_discounts_apply_per_bucket() -> QSResult<()> {
        let ref_date = Date::new(2025, 1, 2);
        let dates = sim_dates(ref_date, &[12, 24, 36])?;
        let (spread, recovery, exposure, r) = (0.02_f64, 0.4_f64, 1_000.0_f64, 0.03_f64);
        let lgd = 1.0 - recovery;
        let hazard = spread / lgd;

        let dfs: Vec<f64> = dates
            .iter()
            .map(|d| (-r * DC.year_fraction(ref_date, *d)).exp())
            .collect();
        let agg = CvaAggregator::<f64>::new(spread, recovery, 1, ref_date, &dates)
            .with_system_discounts(dfs.clone());
        let npvs = vec![exposure; dates.len()];
        let cva = agg.aggregate_path(&npvs, &dates);

        let mut expected = 0.0;
        let mut s_prev = 1.0;
        for (d, date) in dates.iter().enumerate().skip(1) {
            let t = DC.year_fraction(ref_date, *date);
            let s = (-hazard * t).exp();
            expected = (exposure * dfs[d]).mul_add(s_prev - s, expected);
            s_prev = s;
        }
        expected *= lgd;
        assert!(
            (cva - expected).abs() < 1e-12 * expected,
            "discounted CVA {cva} vs hand-computed {expected}"
        );
        Ok(())
    }

    /// Flat hazard implies log-linear survival on the full horizon. Check
    /// interpolation and extrapolation against the equivalent flat spread.
    #[test]
    fn credit_curve_factory_matches_flat_hazard() -> crate::TestResult {
        let reference = Date::new(2025, 1, 2);
        let recovery = 0.4;
        for (years, months, hazard, exposure, n_paths) in [
            (&[1][..], &[6, 12, 36][..], 0.05_f64, 500.0, 1),
            (
                &[1, 3, 5][..],
                &[3, 9, 18, 30, 54, 84][..],
                0.04,
                1_000.0,
                2,
            ),
        ] {
            let dates = sim_dates(reference, months)?;
            let pillar_dates = pillar_dates(reference, years)?;
            let pillar_survivals = pillar_dates
                .iter()
                .map(|&date| (-hazard * DC.year_fraction(reference, date)).exp())
                .collect();
            let curve = CreditCurveCvaFactory {
                pillar_dates,
                pillar_survivals,
                pillar_labels: years.iter().map(|year| format!("{year}Y")).collect(),
                recovery,
                n_paths,
                day_counter: DC,
                system_dfs: None,
            };
            let flat = CvaFactory {
                credit_spread: hazard * (1.0 - recovery),
                recovery,
                n_paths,
                system_dfs: None,
            };
            let _scope = RecordingScope::new();
            Recording::start();
            let curve = curve.create_aggregator(reference, &dates);
            let flat = flat.create_aggregator(reference, &dates);
            assert_eq!(curve.leaves.len(), years.len() + 1);
            for (year, (label, _)) in years.iter().zip(&curve.leaves) {
                assert_eq!(label, &format!("CVA.{year}Y"));
            }
            // Vary exposure by date so a wrong intermediate survival cannot
            // disappear when successive default probabilities telescope.
            for path in [
                vec![Recorded::scalar(exposure); dates.len()],
                dates
                    .iter()
                    .map(|&date| Recorded::scalar(exposure * DC.year_fraction(reference, date)))
                    .collect(),
            ] {
                let from_curve = curve.aggregator.aggregate_path(&path, &dates).value();
                let from_flat = flat.aggregator.aggregate_path(&path, &dates).value();
                assert!(from_curve > 0.0);
                assert!(
                    (from_curve - from_flat).abs() < 1e-10 * from_flat,
                    "pillars {years:?}, curve CVA {from_curve}, flat CVA {from_flat}"
                );
            }
        }
        Ok(())
    }

    /// Time-dependent spreads: each accrual bucket must use the linearly
    /// interpolated spread at the bucket's right endpoint.
    #[test]
    fn funding_curve_time_dependent_spreads_analytic() -> QSResult<()> {
        let ref_date = Date::new(2025, 1, 2);
        let dates = sim_dates(ref_date, &[12, 24, 36])?;
        let exposure = 1_000.0_f64;

        let factory = funding_curve(ref_date, [0.002, 0.006])?;
        let _scope = RecordingScope::new();
        Recording::start();
        let bundle = factory.create_aggregator(ref_date, &dates);
        let npvs = vec![Recorded::scalar(exposure); dates.len()];
        let fva = bundle.aggregator.aggregate_path(&npvs, &dates).value();

        // Each interval is 365 days. The interpolated 2Y spread is 40 bp.
        let expected = exposure * (0.002 + 0.004 + 0.006);
        assert!(
            (fva - expected).abs() < 1e-12 * expected,
            "time-dependent FVA {fva} vs analytic {expected}"
        );
        Ok(())
    }
}
