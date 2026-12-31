//! Signed funding valuation adjustments from flat spreads or funding curves.
//!
//! Each exposure interval accrues the funding spread and any overlay on
//! their respective day-count bases before discounting the total.

use super::{
    aggregationplan::{AggregationPlan, ExposureTransform},
    aggregator::{AggregatorBundle, XVAAggregator, XVAAggregatorFactory},
};
use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    rates::yieldtermstructure::zeroratetermstructure::ZeroRateTermStructure,
    time::{date::Date, daycounter::DayCounter},
    utils::errors::Result,
};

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
    use super::{FVAAggregator, FVAFactory, FundingCurveFVAFactory};
    use crate::{
        ad::{
            recorded::Recorded,
            recording::{Recording, RecordingScope},
            scalar::Scalar,
        },
        math::interpolation::interpolator::Interpolator,
        rates::{
            interestrate::RateDefinition,
            yieldtermstructure::zeroratetermstructure::ZeroRateTermStructure,
        },
        time::{date::Date, daycounter::DayCounter, enums::TimeUnit},
        utils::errors::Result,
        xva::aggregation::aggregator::{XVAAggregator, XVAAggregatorFactory},
        TestResult,
    };

    const DC: DayCounter = DayCounter::Actual365;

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
        let dates = [reference, Date::new(2027, 1, 1), Date::new(2028, 1, 1)];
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

    fn funding_curve(reference: Date, spreads: [f64; 2]) -> Result<FundingCurveFVAFactory> {
        Ok(FundingCurveFVAFactory::new(
            vec![
                reference.advance(1, TimeUnit::Years)?,
                reference.advance(3, TimeUnit::Years)?,
            ],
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
        let dates = [
            ref_date,
            Date::new(2025, 7, 2),
            Date::new(2026, 1, 2),
            Date::new(2027, 1, 2),
            Date::new(2029, 1, 2),
        ];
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

    /// Time-dependent spreads: each accrual bucket must use the linearly
    /// interpolated spread at the bucket's right endpoint.
    #[test]
    fn funding_curve_time_dependent_spreads_analytic() -> Result<()> {
        let ref_date = Date::new(2025, 1, 2);
        let dates = [
            ref_date,
            Date::new(2026, 1, 2),
            Date::new(2027, 1, 2),
            Date::new(2028, 1, 2),
        ];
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
