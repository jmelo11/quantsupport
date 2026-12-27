//! Pathwise CVA, DVA, and signed funding-adjustment estimators.
//!
//! Each [estimator](crate::xva::aggregator::XVAAggregator) divides the
//! contribution of one path by the total path count.
//! Sum these contributions across paths to obtain the adjustment.

use crate::{
    ad::{scalar::Scalar, Recorded},
    rates::yieldtermstructure::zeroratetermstructure::ZeroRateTermStructure,
    time::{date::Date, daycounter::DayCounter},
    utils::errors::Result,
    xva::aggregationplan::{AggregationPlan, ExposureTransform},
};

/// Aggregates dated NPVs from one path into one normalized adjustment contribution.
///
/// Construct the aggregator before `Recording::checkpoint` so its credit
/// and funding inputs remain available to every path.
pub trait XVAAggregator<T: Scalar>: Send + Sync {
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
    aggregator: Box<dyn XVAAggregator<Recorded>>,
    /// Labelled inputs whose derivatives accumulate across the worker's paths.
    leaves: Vec<(String, Recorded)>,
}

impl AggregatorBundle {
    /// Associates the path estimator with the labelled inputs on its recording.
    #[must_use]
    pub const fn new(
        aggregator: Box<dyn XVAAggregator<Recorded>>,
        leaves: Vec<(String, Recorded)>,
    ) -> Self {
        Self { aggregator, leaves }
    }

    /// Returns the estimator shared by all paths on this recording.
    #[must_use]
    pub fn aggregator(&self) -> &dyn XVAAggregator<Recorded> {
        &*self.aggregator
    }

    /// Returns each input label and its recorded value for sensitivity reporting.
    #[must_use]
    pub fn leaves(&self) -> &[(String, Recorded)] {
        &self.leaves
    }
}

/// Builds a separate [`XVAAggregator`] for each worker's recording.
pub trait XVAAggregatorFactory: Send + Sync {
    /// Human-readable name for the XVA measure (e.g. `"CVA"`).
    fn name(&self) -> &'static str;

    /// Records the inputs and bucket weights before the first path.
    ///
    /// # Errors
    /// Returns an error if a required curve cannot supply a finite spread on the grid.
    fn create_aggregator(&self, ref_date: Date, dates: &[Date]) -> Result<AggregatorBundle>;
}

/// Converts an annual spread into survival on the credit day-count basis.
fn flat_survival_probabilities<T: Scalar>(
    spread: T,
    lgd: T,
    ref_date: Date,
    dates: &[Date],
    day_counter: DayCounter,
) -> Vec<T> {
    let hazard_rate = spread.div_val(lgd);
    dates
        .iter()
        .map(|&date| {
            let time = day_counter.year_fraction(ref_date, date);
            hazard_rate.neg_val().mul_val(T::scalar(time)).exp()
        })
        .collect()
}

/// Unilateral CVA loss magnitude using right-endpoint positive exposure.
///
/// One path contributes
/// `(1-R)/n_paths * sum(d=1.., max(V[d],0) * (S[d-1]-S[d]) * DF[d])`.
/// Discount factors are one unless explicitly supplied. Default probabilities
/// and discount factors are deterministic; this is not a joint default/exposure
/// model and does not model wrong-way risk.
pub struct CVAAggregator<T: Scalar> {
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

impl<T: Scalar> CVAAggregator<T> {
    /// Creates a flat-hazard CVA estimator from an annual decimal credit spread.
    ///
    /// The hazard rate is `credit_spread / (1 - recovery)`. Survival at each
    /// date is `exp(-hazard * t)`, where `day_counter` measures `t` in years
    /// from `ref_date`. Supply a positive path count, a finite nonnegative
    /// spread and a recovery fraction in `[0, 1)`.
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
        day_counter: DayCounter,
    ) -> Self {
        let lgd = T::one().sub_val(recovery);
        let survival_probs =
            flat_survival_probabilities(credit_spread, lgd, ref_date, dates, day_counter);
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

impl<T: Scalar> XVAAggregator<T> for CVAAggregator<T> {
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
/// The formula mirrors [`CVAAggregator`] using own-default probabilities. The
/// returned positive magnitude is not automatically added to a clean value.
pub struct DVAAggregator<T: Scalar> {
    lgd: T,
    survival_probs: Vec<T>,
    system_discounts: Option<Vec<f64>>,
    inv_n: f64,
}

impl<T: Scalar> DVAAggregator<T> {
    /// Creates a DVA estimator with `hazard = own_spread / (1-own_recovery)`.
    ///
    /// The annual decimal spread and the survival times from `ref_date` use
    /// the supplied `day_counter`. Supply a positive path count, a finite
    /// nonnegative spread and an own recovery fraction in `[0, 1)`.
    pub fn new(
        own_spread: T,
        own_recovery: T,
        n_paths: usize,
        ref_date: Date,
        dates: &[Date],
        day_counter: DayCounter,
    ) -> Self {
        let lgd = T::one().sub_val(own_recovery);
        let survival_probs =
            flat_survival_probabilities(own_spread, lgd, ref_date, dates, day_counter);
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

impl<T: Scalar> XVAAggregator<T> for DVAAggregator<T> {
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

/// Funding spread term used by the [`FVAAggregator`]: either a single flat
/// spread or one spread per simulation date.
enum FundingSpreadTerm<T> {
    /// Flat spread applied to every accrual bucket.
    Flat(T),
    /// `spreads[d]` applies over the bucket ending at simulation date `d`.
    PerDate(Vec<T>),
}

/// Signed funding adjustment using the exposure at the end of each interval.
///
/// One path contributes `sum(V[d] * spread[d] * dt[d] * DF[d]) / n_paths`.
/// The spread's day-count convention determines the year fraction `dt[d]`
/// between consecutive dates. Negative exposure can produce negative FVA.
/// Discount factors default to one.
pub struct FVAAggregator<T: Scalar> {
    spread: FundingSpreadTerm<T>,
    day_counter: DayCounter,
    /// Additive spreads can accrue on a different basis from the funding index.
    overlay: Option<(DayCounter, Vec<T>)>,
    system_discounts: Option<Vec<f64>>,
    inv_n: f64,
}

impl<T: Scalar> FVAAggregator<T> {
    /// Creates an FVA estimator with a flat annual decimal funding spread.
    ///
    /// A spread of `0.005` denotes 50 bp per year on the supplied day-count
    /// basis. Supply a positive path count.
    pub fn new(funding_spread: T, n_paths: usize, day_counter: DayCounter) -> Self {
        Self {
            spread: FundingSpreadTerm::Flat(funding_spread),
            day_counter,
            overlay: None,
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
    /// The supplied day count governs the accrual of each spread. Supply a
    /// positive path count and one spread for each date.
    #[must_use]
    pub fn from_spreads(spreads: Vec<T>, n_paths: usize, day_counter: DayCounter) -> Self {
        Self {
            spread: FundingSpreadTerm::PerDate(spreads),
            day_counter,
            overlay: None,
            system_discounts: None,
            inv_n: 1.0 / f64::from(u32::try_from(n_paths).unwrap_or(u32::MAX)),
        }
    }

    /// Accrue each component on its own basis before discounting the total.
    fn funding_weight(&self, dates: &[Date], d: usize) -> T {
        let start = dates[d - 1];
        let end = dates[d];
        let spread = match &self.spread {
            FundingSpreadTerm::Flat(spread) => *spread,
            FundingSpreadTerm::PerDate(spreads) => spreads[d],
        };
        let mut weight = spread.mul_val(T::scalar(self.day_counter.year_fraction(start, end)));
        if let Some((basis, spreads)) = &self.overlay {
            let accrual = basis.year_fraction(start, end);
            weight = weight.add_val(spreads[d].mul_val(T::scalar(accrual)));
        }
        if let Some(discounts) = &self.system_discounts {
            weight = weight.mul_val(T::scalar(discounts[d]));
        }
        weight
    }

    /// Sets the system-curve discount factors `DF(0, t_d)` applied to the
    /// funding cost so that FVA is expressed in present-value terms.
    #[must_use]
    pub fn with_system_discounts(mut self, discounts: Vec<f64>) -> Self {
        self.system_discounts = Some(discounts);
        self
    }
}

impl<T: Scalar> XVAAggregator<T> for FVAAggregator<T> {
    /// Builds the numerical exposure transform and current adjustment coefficients.
    fn compiled_plan(&self, dates: &[Date]) -> Option<AggregationPlan<T>> {
        let mut weights = Vec::with_capacity(dates.len());
        if !dates.is_empty() {
            weights.push(T::zero());
        }
        for d in 1..dates.len() {
            weights.push(self.funding_weight(dates, d));
        }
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
        let mut funding = T::zero();
        for (d, &npv) in npvs.iter().enumerate().take(dates.len()).skip(1) {
            funding = funding.add_val(npv.mul_val(self.funding_weight(dates, d)));
        }
        funding.mul_val(T::scalar(self.inv_n))
    }
}

/// Factory for [`CVAAggregator`].
pub struct CVAFactory {
    /// Flat counterparty credit spread used to derive default probabilities.
    credit_spread: f64,
    /// Counterparty recovery rate.
    recovery: f64,
    /// Number of Monte Carlo paths used to normalize the aggregate.
    n_paths: usize,
    /// System-curve discount factors `DF(0, t_d)` at the simulation dates.
    system_dfs: Option<Vec<f64>>,
    day_counter: DayCounter,
}

impl CVAFactory {
    /// Records an annual credit spread on the supplied basis, a recovery
    /// fraction and optional system discounts aligned with the simulation dates.
    #[must_use]
    pub const fn new(
        credit_spread: f64,
        recovery: f64,
        n_paths: usize,
        day_counter: DayCounter,
        system_dfs: Option<Vec<f64>>,
    ) -> Self {
        Self {
            credit_spread,
            recovery,
            n_paths,
            system_dfs,
            day_counter,
        }
    }
}

impl XVAAggregatorFactory for CVAFactory {
    fn name(&self) -> &'static str {
        "CVA"
    }

    fn create_aggregator(&self, ref_date: Date, dates: &[Date]) -> Result<AggregatorBundle> {
        let cs = Recorded::new(self.credit_spread);
        let rec = Recorded::new(self.recovery);
        let mut agg = CVAAggregator::new(cs, rec, self.n_paths, ref_date, dates, self.day_counter);
        if let Some(dfs) = &self.system_dfs {
            agg = agg.with_system_discounts(dfs.clone());
        }
        Ok(AggregatorBundle::new(
            Box::new(agg),
            vec![
                ("CVA.credit_spread".to_string(), cs),
                ("CVA.recovery".to_string(), rec),
            ],
        ))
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
/// Use [`crate::xva::engine::XVAEngine::run_with_cs01`] to project survival
/// sensitivities to CDS par spreads using the credit calibration Jacobian.
pub struct CreditCurveCVAFactory {
    /// Pillar dates of the credit curve (strictly after the reference date).
    pillar_dates: Vec<Date>,
    /// Survival probabilities at the pillar dates.
    pillar_survivals: Vec<f64>,
    /// Labels for the survival probability at each pillar.
    pillar_labels: Vec<String>,
    /// Counterparty recovery rate.
    recovery: f64,
    /// Number of Monte Carlo paths.
    n_paths: usize,
    /// Day counter of the credit curve.
    day_counter: DayCounter,
    /// System-curve discount factors `DF(0, t_d)` at the simulation dates.
    system_dfs: Option<Vec<f64>>,
}

impl CreditCurveCVAFactory {
    /// Uses survival probabilities and labels aligned with the strictly
    /// increasing credit pillar dates. The credit curve supplies the day count.
    /// Optional system discounts must align with the simulation dates.
    #[must_use]
    pub const fn new(
        pillar_dates: Vec<Date>,
        pillar_survivals: Vec<f64>,
        pillar_labels: Vec<String>,
        recovery: f64,
        n_paths: usize,
        day_counter: DayCounter,
        system_dfs: Option<Vec<f64>>,
    ) -> Self {
        Self {
            pillar_dates,
            pillar_survivals,
            pillar_labels,
            recovery,
            n_paths,
            day_counter,
            system_dfs,
        }
    }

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

impl XVAAggregatorFactory for CreditCurveCVAFactory {
    fn name(&self) -> &'static str {
        "CVA"
    }

    fn create_aggregator(&self, ref_date: Date, dates: &[Date]) -> Result<AggregatorBundle> {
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

        let mut agg = CVAAggregator::from_survival_probs(rec, survival_probs, self.n_paths);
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

        Ok(AggregatorBundle::new(Box::new(agg), leaves))
    }
}

/// Factory for [`DVAAggregator`].
pub struct DVAFactory {
    /// Flat own-credit spread used to derive default probabilities.
    own_spread: f64,
    /// Own recovery rate.
    own_recovery: f64,
    /// Number of Monte Carlo paths used to normalize the aggregate.
    n_paths: usize,
    day_counter: DayCounter,
}

impl DVAFactory {
    /// Records the annual own-credit spread on the supplied basis and the
    /// recovery fraction for a positive number of paths.
    #[must_use]
    pub const fn new(
        own_spread: f64,
        own_recovery: f64,
        n_paths: usize,
        day_counter: DayCounter,
    ) -> Self {
        Self {
            own_spread,
            own_recovery,
            n_paths,
            day_counter,
        }
    }
}

impl XVAAggregatorFactory for DVAFactory {
    fn name(&self) -> &'static str {
        "DVA"
    }

    fn create_aggregator(&self, ref_date: Date, dates: &[Date]) -> Result<AggregatorBundle> {
        let sp = Recorded::new(self.own_spread);
        let rec = Recorded::new(self.own_recovery);
        let agg = DVAAggregator::new(sp, rec, self.n_paths, ref_date, dates, self.day_counter);
        Ok(AggregatorBundle::new(
            Box::new(agg),
            vec![
                ("DVA.own_spread".to_string(), sp),
                ("DVA.own_recovery".to_string(), rec),
            ],
        ))
    }
}

/// Factory for [`FVAAggregator`].
pub struct FVAFactory {
    /// Flat funding spread applied to the simulated exposure profile.
    funding_spread: f64,
    /// Number of Monte Carlo paths used to normalize the aggregate.
    n_paths: usize,
    /// System-curve discount factors `DF(0, t_d)` at the simulation dates.
    system_dfs: Option<Vec<f64>>,
    day_counter: DayCounter,
}

impl FVAFactory {
    /// Accrues the annual funding spread on the supplied basis. Optional
    /// system discounts must align with the simulation dates.
    #[must_use]
    pub const fn new(
        funding_spread: f64,
        n_paths: usize,
        day_counter: DayCounter,
        system_dfs: Option<Vec<f64>>,
    ) -> Self {
        Self {
            funding_spread,
            n_paths,
            system_dfs,
            day_counter,
        }
    }
}

impl XVAAggregatorFactory for FVAFactory {
    fn name(&self) -> &'static str {
        "FVA"
    }

    fn create_aggregator(&self, _ref_date: Date, _dates: &[Date]) -> Result<AggregatorBundle> {
        let fs = Recorded::new(self.funding_spread);
        let mut agg = FVAAggregator::new(fs, self.n_paths, self.day_counter);
        if let Some(dfs) = &self.system_dfs {
            agg = agg.with_system_discounts(dfs.clone());
        }
        Ok(AggregatorBundle::new(
            Box::new(agg),
            vec![("FVA.funding_spread".to_string(), fs)],
        ))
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
pub struct FundingCurveFVAFactory {
    /// Pillar dates of the funding spread curve.
    pillar_dates: Vec<Date>,
    /// Funding spreads at the pillar dates.
    pillar_spreads: Vec<f64>,
    /// Labels for the annual decimal forward spread at each pillar.
    pillar_labels: Vec<String>,
    /// Reusable curve of annualized spreads, optionally added to the
    /// funding-index basis. Each spread accrues on its own day-count basis.
    spread_curve: Option<ZeroRateTermStructure>,
    /// Number of Monte Carlo paths.
    n_paths: usize,
    /// Day counter used to convert dates into year fractions.
    day_counter: DayCounter,
    /// System-curve discount factors `DF(0, t_d)` at the simulation dates.
    system_dfs: Option<Vec<f64>>,
}

impl FundingCurveFVAFactory {
    /// Uses annual spreads and labels aligned with the funding pillar dates.
    /// The funding day count governs interpolation and accrual. An optional
    /// spread curve adds an accrual on its own basis. Optional system discounts
    /// must align with the simulation dates.
    #[must_use]
    pub const fn new(
        pillar_dates: Vec<Date>,
        pillar_spreads: Vec<f64>,
        pillar_labels: Vec<String>,
        spread_curve: Option<ZeroRateTermStructure>,
        n_paths: usize,
        day_counter: DayCounter,
        system_dfs: Option<Vec<f64>>,
    ) -> Self {
        Self {
            pillar_dates,
            pillar_spreads,
            pillar_labels,
            spread_curve,
            n_paths,
            day_counter,
            system_dfs,
        }
    }

    /// Uses an explicit annual spread curve and its own day count for accrual.
    #[must_use]
    pub const fn from_spread_curve(
        curve: ZeroRateTermStructure,
        n_paths: usize,
        system_dfs: Option<Vec<f64>>,
    ) -> Self {
        Self {
            pillar_dates: Vec::new(),
            pillar_spreads: Vec::new(),
            pillar_labels: Vec::new(),
            day_counter: curve.rate_definition().day_counter(),
            spread_curve: Some(curve),
            n_paths,
            system_dfs,
        }
    }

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

impl XVAAggregatorFactory for FundingCurveFVAFactory {
    fn name(&self) -> &'static str {
        "FVA"
    }

    fn create_aggregator(&self, ref_date: Date, dates: &[Date]) -> Result<AggregatorBundle> {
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
        let overlay = if let Some(curve) = &spread_curve {
            let spreads = dates
                .iter()
                .map(|&date| curve.zero_rate(date))
                .collect::<Result<Vec<_>>>()?;
            Some((curve.rate_definition().day_counter(), spreads))
        } else {
            None
        };
        let mut agg = match (pillar_times.is_empty(), overlay) {
            (true, Some((basis, spreads))) => {
                FVAAggregator::from_spreads(spreads, self.n_paths, basis)
            }
            (_, overlay) => {
                let spreads = dates
                    .iter()
                    .map(|&date| {
                        let t = self.day_counter.year_fraction(ref_date, date);
                        Self::spread_at(t, &pillar_times, &pillar_leaves)
                    })
                    .collect();
                let mut aggregator =
                    FVAAggregator::from_spreads(spreads, self.n_paths, self.day_counter);
                aggregator.overlay = overlay;
                aggregator
            }
        };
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

        Ok(AggregatorBundle::new(Box::new(agg), leaves))
    }
}

#[cfg(test)]
mod tests {
    use std::iter::once;

    use super::{
        CVAAggregator, CVAFactory, CreditCurveCVAFactory, DVAAggregator, DVAFactory, FVAAggregator,
        FVAFactory, FundingCurveFVAFactory, XVAAggregator, XVAAggregatorFactory,
    };
    use crate::{
        ad::{scalar::Scalar, Recorded, Recording, RecordingScope},
        math::interpolation::interpolator::Interpolator,
        rates::{
            interestrate::RateDefinition,
            yieldtermstructure::zeroratetermstructure::ZeroRateTermStructure,
        },
        time::{date::Date, daycounter::DayCounter, enums::TimeUnit},
        utils::errors::Result,
        TestResult,
    };

    const DC: DayCounter = DayCounter::Actual365;

    #[test]
    fn flat_credit_and_funding_spreads_use_the_supplied_basis() -> Result<()> {
        let reference = Date::new(2025, 1, 2);
        let dates = [reference, reference + 90];
        let _scope = RecordingScope::new();
        Recording::start();
        for (day_counter, years) in [
            (DayCounter::Actual360, 90.0_f64 / 360.0),
            (DayCounter::Actual365, 90.0_f64 / 365.0),
        ] {
            let cva = CVAFactory::new(0.012, 0.4, 1, day_counter, None)
                .create_aggregator(reference, &dates)?;
            let dva =
                DVAFactory::new(0.012, 0.4, 1, day_counter).create_aggregator(reference, &dates)?;
            let fva = FVAFactory::new(0.005, 1, day_counter, None)
                .create_aggregator(reference, &dates)?;
            let positive = [Recorded::scalar(1_000.0); 2];
            let negative = [Recorded::scalar(-1_000.0); 2];
            // A 120 bp spread and 40% recovery imply a 2% annual hazard rate.
            let loss = 600.0 * (1.0 - (-0.02 * years).exp());
            let funding = 5.0 * years;
            assert!(
                (cva.aggregator().aggregate_path(&positive, &dates).value() - loss).abs() < 1e-12
            );
            assert!(
                (dva.aggregator().aggregate_path(&negative, &dates).value() - loss).abs() < 1e-12
            );
            assert!(
                (fva.aggregator().aggregate_path(&positive, &dates).value() - funding).abs()
                    < 1e-12
            );
        }
        Ok(())
    }

    #[test]
    fn funding_and_overlay_accrue_on_their_own_bases() -> TestResult {
        let reference = Date::new(2025, 1, 2);
        let dates = [reference, reference + 90];
        let overlay = ZeroRateTermStructure::new(
            reference,
            dates.to_vec(),
            vec![0.004, 0.004],
            RateDefinition::default().with_day_counter(DayCounter::Actual360),
            Interpolator::Linear,
            false,
        )?;
        let factory = FundingCurveFVAFactory::new(
            vec![dates[1]],
            vec![0.002],
            vec!["3M".into()],
            Some(overlay),
            1,
            DayCounter::Actual365,
            None,
        );
        let _scope = RecordingScope::new();
        Recording::start();
        let bundle = factory.create_aggregator(reference, &dates)?;
        let npvs = [Recorded::scalar(1_000.0); 2];
        let expected = 1_000.0 * (0.002 * 90.0 / 365.0 + 0.004 * 90.0 / 360.0);
        let estimate = bundle.aggregator().aggregate_path(&npvs, &dates);
        assert!((estimate.value() - expected).abs() < 1e-12);
        let plan = bundle
            .aggregator()
            .compiled_plan(&dates)
            .ok_or("missing FVA plan")?;
        assert!((plan.evaluate_with(&npvs, &plan.coefficients()).value() - expected).abs() < 1e-12);
        let beyond_curve = [reference, reference + 91];
        assert!(factory.create_aggregator(reference, &beyond_curve).is_err());
        Ok(())
    }

    #[test]
    fn funding_curve_reuses_zero_rate_interpolation() -> Result<()> {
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
                curve.zero_rate(pair[1]).map(|spread| {
                    1_000.0
                        * spread
                        * curve
                            .rate_definition()
                            .day_counter()
                            .year_fraction(pair[0], pair[1])
                })
            })
            .sum::<Result<f64>>()?;
        let factory = FundingCurveFVAFactory::from_spread_curve(curve, 1, None);
        let _scope = RecordingScope::new();
        Recording::start();
        let bundle = factory.create_aggregator(reference, &dates)?;
        let npvs = vec![Recorded::scalar(1_000.0); dates.len()];
        let result = bundle.aggregator().aggregate_path(&npvs, &dates);
        result.differentiate()?;
        assert!((result.value() - expected).abs() < 1e-12);
        assert_eq!(bundle.leaves().len(), 2);
        assert!(bundle
            .leaves()
            .iter()
            .all(|(_, leaf)| leaf.derivative().is_ok_and(|value| value > 0.0)));
        Recording::stop();
        Ok(())
    }

    fn sim_dates(reference: Date, months: &[i32]) -> Result<Vec<Date>> {
        once(Ok(reference))
            .chain(
                months
                    .iter()
                    .map(|&month| reference.advance(month, TimeUnit::Months)),
            )
            .collect()
    }

    fn pillar_dates(reference: Date, years: &[i32]) -> Result<Vec<Date>> {
        years
            .iter()
            .map(|&year| reference.advance(year, TimeUnit::Years))
            .collect()
    }

    /// For constant positive exposure `E`, the CVA sum telescopes exactly to
    /// `E · LGD · (1 − S(t_last))` with `S(t) = exp(−(s/LGD)·t)`.
    #[test]
    fn cva_constant_exposure_telescopes() -> Result<()> {
        let ref_date = Date::new(2025, 1, 2);
        let dates = sim_dates(ref_date, &[3, 6, 9, 12, 24, 36])?;
        let (spread, recovery, exposure) = (0.02_f64, 0.4_f64, 1_000.0_f64);
        let lgd = 1.0 - recovery;

        let agg = CVAAggregator::<f64>::new(spread, recovery, 1, ref_date, &dates, DC);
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
    fn cva_and_dva_use_opposite_sides_of_exposure() -> Result<()> {
        let reference = Date::new(2025, 1, 2);
        for (months, spread, recovery, paths, amount) in [
            (&[6, 12, 24][..], 0.02, 0.4, 1, 500.0),
            (&[3, 12, 30, 60][..], 0.015, 0.35, 4, 750.0),
        ] {
            let dates = sim_dates(reference, months)?;
            let cva = CVAAggregator::<f64>::new(spread, recovery, paths, reference, &dates, DC);
            let dva = DVAAggregator::<f64>::new(spread, recovery, paths, reference, &dates, DC);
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

    fn funding_curve(reference: Date, spreads: [f64; 2]) -> Result<FundingCurveFVAFactory> {
        Ok(FundingCurveFVAFactory::new(
            pillar_dates(reference, &[1, 3])?,
            spreads.to_vec(),
            vec!["1Y".into(), "3Y".into()],
            None,
            1,
            DC,
            None,
        ))
    }

    /// Constant exposure and spread give FVA equal to their product times elapsed years.
    #[test]
    fn fva_constant_npv_analytic() -> Result<()> {
        let ref_date = Date::new(2025, 1, 2);
        let dates = sim_dates(ref_date, &[6, 12, 24, 48])?;
        let (funding_spread, exposure) = (0.005_f64, 2_000.0_f64);
        let npvs = vec![exposure; dates.len()];

        let agg = FVAAggregator::<f64>::new(funding_spread, 1, DC);
        let fva = agg.aggregate_path(&npvs, &dates);
        let t_last = DC.year_fraction(ref_date, dates[dates.len() - 1]);
        let expected = exposure * funding_spread * t_last;
        assert!(
            (fva - expected).abs() < 1e-12 * expected,
            "FVA {fva} vs analytic {expected}"
        );

        let discounted = FVAAggregator::<f64>::new(funding_spread, 1, DC)
            .with_system_discounts(vec![1.0; dates.len()])
            .aggregate_path(&npvs, &dates);
        assert!((discounted - fva).abs() < 1e-15 * fva.abs());

        let curve_factory = funding_curve(ref_date, [funding_spread; 2])?;
        let flat_factory = FVAFactory::new(funding_spread, 1, DC, None);

        let _scope = RecordingScope::new();
        Recording::start();
        let curve_bundle = curve_factory.create_aggregator(ref_date, &dates)?;
        let flat_bundle = flat_factory.create_aggregator(ref_date, &dates)?;

        let npvs = vec![Recorded::scalar(exposure); dates.len()];
        let from_curve = curve_bundle
            .aggregator()
            .aggregate_path(&npvs, &dates)
            .value();
        let from_flat = flat_bundle
            .aggregator()
            .aggregate_path(&npvs, &dates)
            .value();
        Recording::stop();

        assert!((from_flat - expected).abs() < 1e-12 * expected);
        assert!(
            (from_curve - from_flat).abs() < 1e-12 * from_flat.abs(),
            "curve-driven FVA {from_curve} vs flat FVA {from_flat}"
        );
        assert!(
            curve_bundle.leaves().iter().any(|(l, _)| l == "FVA.1Y"),
            "pillar leaves must be labeled with the pillar ids"
        );
        Ok(())
    }

    /// System discounting scales each bucket by `DF(t_d)`; verify against a
    /// direct hand-computed sum.
    #[test]
    fn cva_system_discounts_apply_per_bucket() -> Result<()> {
        let ref_date = Date::new(2025, 1, 2);
        let dates = sim_dates(ref_date, &[12, 24, 36])?;
        let (spread, recovery, exposure, r) = (0.02_f64, 0.4_f64, 1_000.0_f64, 0.03_f64);
        let lgd = 1.0 - recovery;
        let hazard = spread / lgd;

        let dfs: Vec<f64> = dates
            .iter()
            .map(|d| (-r * DC.year_fraction(ref_date, *d)).exp())
            .collect();
        let agg = CVAAggregator::<f64>::new(spread, recovery, 1, ref_date, &dates, DC)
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
    fn credit_curve_factory_matches_flat_hazard() -> TestResult {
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
            let curve = CreditCurveCVAFactory::new(
                pillar_dates,
                pillar_survivals,
                years.iter().map(|year| format!("{year}Y")).collect(),
                recovery,
                n_paths,
                DC,
                None,
            );
            let flat = CVAFactory::new(hazard * (1.0 - recovery), recovery, n_paths, DC, None);
            let _scope = RecordingScope::new();
            Recording::start();
            let curve = curve.create_aggregator(reference, &dates)?;
            let flat = flat.create_aggregator(reference, &dates)?;
            assert_eq!(curve.leaves().len(), years.len() + 1);
            for (year, (label, _)) in years.iter().zip(curve.leaves()) {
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
                let from_curve = curve.aggregator().aggregate_path(&path, &dates).value();
                let from_flat = flat.aggregator().aggregate_path(&path, &dates).value();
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
    fn funding_curve_time_dependent_spreads_analytic() -> Result<()> {
        let ref_date = Date::new(2025, 1, 2);
        let dates = sim_dates(ref_date, &[12, 24, 36])?;
        let exposure = 1_000.0_f64;

        let factory = funding_curve(ref_date, [0.002, 0.006])?;
        let _scope = RecordingScope::new();
        Recording::start();
        let bundle = factory.create_aggregator(ref_date, &dates)?;
        let npvs = vec![Recorded::scalar(exposure); dates.len()];
        let fva = bundle.aggregator().aggregate_path(&npvs, &dates).value();

        // Each interval is 365 days. The interpolated 2Y spread is 40 bp.
        let expected = exposure * (0.002 + 0.004 + 0.006);
        assert!(
            (fva - expected).abs() < 1e-12 * expected,
            "time-dependent FVA {fva} vs analytic {expected}"
        );
        Ok(())
    }
}
