//! Credit and debit valuation adjustments from exposure and survival probabilities.
//!
//! CVA measures the loss on positive exposures to counterparty default.
//! DVA measures the benefit on negative exposures to the firm's own default.

use super::{
    aggregationplan::{AggregationPlan, ExposureTransform},
    aggregator::{AggregatorBundle, XVAAggregator, XVAAggregatorFactory},
};
use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    time::{date::Date, daycounter::DayCounter},
    utils::errors::Result,
};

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
/// Use [`XVAEngine::run_with_cs01`](crate::xva::engine::xvaengine::XVAEngine::run_with_cs01) to project survival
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

#[cfg(test)]
mod tests {
    use std::iter::once;

    use super::{CVAAggregator, CVAFactory, CreditCurveCVAFactory, DVAAggregator};
    use crate::{
        ad::{
            recorded::Recorded,
            recording::{Recording, RecordingScope},
            scalar::Scalar,
        },
        time::{date::Date, daycounter::DayCounter, enums::TimeUnit},
        utils::errors::Result,
        xva::aggregation::aggregator::{XVAAggregator, XVAAggregatorFactory},
        TestResult,
    };

    const DC: DayCounter = DayCounter::Actual365;

    fn sim_dates(reference: Date, months: &[i32]) -> Result<Vec<Date>> {
        once(Ok(reference))
            .chain(
                months
                    .iter()
                    .map(|&month| reference.advance(month, TimeUnit::Months)),
            )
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
            let pillar_dates = years
                .iter()
                .map(|&year| reference.advance(year, TimeUnit::Years))
                .collect::<Result<Vec<_>>>()?;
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
}
