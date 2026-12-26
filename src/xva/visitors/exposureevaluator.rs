//! Monte Carlo exposure evaluator.
//!
//! [Trade valuation](crate::xva::visitors::exposureevaluator::ExposureEvaluator::evaluate)
//! returns present values by trade, observation date and path.
//! [Valuation with XVA](crate::xva::visitors::exposureevaluator::evaluate_with_xva)
//! also computes adjustments and first derivatives.

use crate::{
    ad::{scalar::Scalar, Recorded, Recording},
    math::solvers::solvertraits::Matrix,
    time::date::Date,
    utils::errors::{QSError, Result},
    xva::{
        aggregator::{AggregatorBundle, XvaAggregatorFactory},
        contigentclaim::ContingentClaim,
        csa::{CsaTerms, VariationMarginAccount},
        visitors::marketmodel::{MarketModel, PathScenario},
    },
};
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use std::{collections::HashMap, hash::BuildHasher};

#[cfg(feature = "plot")]
use crate::utils::plot::Plot;

/// Per-trade NPV cube: `npvs[path][date]`.
pub struct NpvCube {
    /// Identifier of the trade represented by this cube.
    pub trade_id: String,
    /// Exposure observation dates corresponding to each path value.
    pub dates: Vec<Date>,
    /// `npvs[path][date]` -- each inner `Vec` has length `dates.len()`.
    pub npvs: Matrix<f64>,
}

impl NpvCube {
    /// Returns pointwise `(EPE, ENE, EE)` path averages.
    ///
    /// At each date these are `mean(max(V, 0))`, `mean(min(V, 0))`, and
    /// `mean(V)`. ENE is signed (nonpositive), so `EE = EPE + ENE`.
    /// These are neither time-averaged regulatory exposure measures nor PFE
    /// quantiles. An empty path set returns zero profiles.
    ///
    /// Each path must have exactly [`Self::dates`]'s length.
    ///
    /// # Panics
    /// Panics if a path contains more entries than the date grid.
    ///
    /// # Example
    /// ```
    /// use quantsupport::{
    ///     time::date::Date,
    ///     xva::visitors::exposureevaluator::NpvCube,
    /// };
    /// let cube = NpvCube {
    ///     trade_id: "position".into(),
    ///     dates: vec![Date::new(2026, 1, 2), Date::new(2027, 1, 2)],
    ///     npvs: vec![vec![10.0, -4.0], vec![-6.0, 2.0]],
    /// };
    /// let (positive, negative, mean) = cube.exposure_profiles();
    /// assert_eq!(positive, vec![5.0, 1.0]);
    /// assert_eq!(negative, vec![-3.0, -2.0]);
    /// assert_eq!(mean, vec![2.0, -1.0]);
    /// ```
    #[must_use]
    pub fn exposure_profiles(&self) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
        let n_dates = self.dates.len();
        let n_paths = self.npvs.len();
        let mut epe = vec![0.0; n_dates];
        let mut ene = vec![0.0; n_dates];
        let mut ee = vec![0.0; n_dates];

        if n_paths == 0 {
            return (epe, ene, ee);
        }

        for path in &self.npvs {
            for (date_index, &npv) in path.iter().enumerate() {
                epe[date_index] += npv.max(0.0);
                ene[date_index] += npv.min(0.0);
                ee[date_index] += npv;
            }
        }

        let inv_n = 1.0 / f64::from(u32::try_from(n_paths).unwrap_or(u32::MAX));
        for values in [&mut epe, &mut ene, &mut ee] {
            for value in values {
                *value *= inv_n;
            }
        }

        (epe, ene, ee)
    }

    /// Pointwise `mean(max(V, 0))`, not a time average or quantile.
    #[must_use]
    pub fn epe(&self) -> Vec<f64> {
        self.exposure_profiles().0
    }

    /// Pointwise signed `mean(min(V, 0))`, which is nonpositive.
    #[must_use]
    pub fn ene(&self) -> Vec<f64> {
        self.exposure_profiles().1
    }

    /// Pointwise unconditional mean NPV, equal to EPE plus signed ENE.
    #[must_use]
    pub fn ee(&self) -> Vec<f64> {
        self.exposure_profiles().2
    }
}

/// A single XVA measure computed for one netting set.
#[derive(Clone, Debug)]
pub struct XvaValue {
    /// Netting set (client) identifier.
    pub netting_set: String,
    /// Measure name (e.g. `"CVA"`, `"FVA"`).
    pub measure: String,
    /// Value in the simulation's reporting currency.
    ///
    /// CVA and DVA aggregators return positive magnitudes for positive default
    /// probabilities; FVA retains the sign of the funding-weighted exposure.
    /// No automatic clean-price adjustment is applied to a trade's NPV.
    pub value: f64,
}

/// Result of an exposure evaluation.
pub struct ExposureResult {
    /// Raw NPV cubes, before variation margin. XVA values use net-of-margin
    /// exposures when the engine's CSA terms enable variation margin.
    pub cubes: Vec<NpvCube>,
    /// Per-netting-set adjustments, populated by [`evaluate_with_xva`] and
    /// [`evaluate_with_margin`], absent for cube-only evaluation.
    pub xva_values: Option<Vec<XvaValue>>,
    /// Raw adjustment derivatives, populated by [`evaluate_with_xva`] and
    /// [`evaluate_with_margin`], absent for cube-only evaluation.
    pub sensitivities: Option<Vec<(String, f64)>>,
}

/// Monte Carlo exposure evaluator.
///
/// Generic over `T: Scalar`. Use [`evaluate`](Self::evaluate) for cube-only
/// computation. For XVA values with sensitivities, use the free function
/// [`evaluate_with_xva`].
pub struct ExposureEvaluator<'a, T: Scalar> {
    dates: Vec<Date>,
    model: &'a dyn MarketModel<T>,
}

impl<'a, T: Scalar + 'static> ExposureEvaluator<'a, T> {
    /// Creates a new evaluator for the given dates and market model.
    pub fn new(dates: Vec<Date>, model: &'a dyn MarketModel<T>) -> Self {
        Self { dates, model }
    }

    /// Runs the Monte Carlo simulation and returns per-trade NPV cubes.
    ///
    /// # Errors
    /// Returns an error if claim evaluation fails for any path.
    pub fn evaluate(&self, trades: &HashMap<String, &[ContingentClaim]>) -> Result<ExposureResult> {
        let n_paths = self.model.n_paths();
        let n_dates = self.dates.len();
        let dates = &self.dates;
        let mut trade_ids: Vec<&String> = trades.keys().collect();
        trade_ids.sort_unstable();

        let active_claims_by_date: Vec<Vec<(usize, &ContingentClaim, usize)>> = dates
            .iter()
            .map(|eval_date| {
                trade_ids
                    .iter()
                    .enumerate()
                    .flat_map(|(trade_index, trade_id)| {
                        trades[*trade_id].iter().filter_map(move |claim| {
                            (claim.payment_date() > *eval_date)
                                .then(|| claim.idx().map(|idx| (trade_index, claim, idx)))
                                .flatten()
                        })
                    })
                    .collect()
            })
            .collect();

        let n_trades = trade_ids.len();
        let paths_per_worker = n_paths.div_ceil(rayon::current_num_threads());

        let cube_paths = (0..n_paths)
            .into_par_iter()
            .try_fold(
                || -> Vec<Vec<Vec<f64>>> {
                    (0..n_trades)
                        .map(|_| Vec::with_capacity(paths_per_worker))
                        .collect()
                },
                |mut acc, i| -> Result<Vec<Vec<Vec<f64>>>> {
                    let scenario = self.model.generate_path(i)?;
                    let mut path_npvs = vec![vec![0.0_f64; n_dates]; n_trades];

                    for (date_index, active_claims) in active_claims_by_date.iter().enumerate() {
                        let date_responses = &scenario[date_index];
                        for &(trade_index, claim, response_index) in active_claims {
                            let value = claim.evaluate::<T>(&date_responses[response_index])?;
                            path_npvs[trade_index][date_index] += value.value();
                        }
                    }

                    for (trade_paths, npvs) in acc.iter_mut().zip(path_npvs) {
                        trade_paths.push(npvs);
                    }
                    Ok(acc)
                },
            )
            .try_reduce(
                || (0..n_trades).map(|_| Vec::new()).collect(),
                |mut a, b| {
                    for (target, paths) in a.iter_mut().zip(b) {
                        target.extend(paths);
                    }
                    Ok(a)
                },
            )?;

        let cubes = trade_ids
            .into_iter()
            .zip(cube_paths)
            .map(|(trade_id, npvs)| NpvCube {
                trade_id: trade_id.clone(),
                dates: dates.clone(),
                npvs,
            })
            .collect();

        Ok(ExposureResult {
            cubes,
            xva_values: None,
            sensitivities: None,
        })
    }
}

/// Callback type for [`XvaModelSetup::with_model`].
///
/// Receives a thread-local `MarketModel<Recorded>` and the tracked
/// `(label, Recorded)` leaves, returns an arbitrary `Result<R>`.
pub type ModelCallback<'a, R> =
    dyn FnMut(&dyn MarketModel<Recorded>, &[(String, Recorded)]) -> Result<R> + 'a;

/// Builds a market model and its labelled risk inputs for one recording.
pub trait XvaModelSetup: Send + Sync {
    /// Number of Monte Carlo paths to generate.
    fn n_paths(&self) -> usize;

    /// Invokes `callback` while the model's borrowed curves are available.
    ///
    /// The callback receives the model and the inputs used to differentiate
    /// it. Each label must refer to the same recorded value used by the model.
    ///
    /// # Errors
    /// Returns an error if model construction or callback execution fails.
    fn with_model<R>(&self, dates: &[Date], callback: &mut ModelCallback<'_, R>) -> Result<R>;
}

/// Per-thread accumulation result for the parallel AAD loop.
struct ChunkResult {
    cubes: Vec<Vec<Vec<f64>>>,
    /// `xva_accums[ns][a]` — accumulated value of aggregator `a` for netting set `ns`.
    xva_accums: Vec<Vec<f64>>,
    sensitivities: Vec<(String, f64)>,
}

/// CSA terms and simulation-response slots used to accrue and convert collateral.
pub struct VariationMarginSimulation {
    terms: CsaTerms,
    accrual_request_indices: Vec<usize>,
    fx_request_index: Option<usize>,
}

impl VariationMarginSimulation {
    /// Associates CSA terms with the collateral accrual and optional FX response slots.
    #[must_use]
    pub const fn new(
        terms: CsaTerms,
        accrual_request_indices: Vec<usize>,
        fx_request_index: Option<usize>,
    ) -> Self {
        Self {
            terms,
            accrual_request_indices,
            fx_request_index,
        }
    }

    /// Applies the configured variation-margin terms to one exposure path.
    ///
    /// # Errors
    /// Rejects missing collateral responses and nonpositive or nonfinite
    /// remuneration discounts or conversion rates, including during replay.
    pub fn adjust_path<T: Scalar>(&self, npvs: &[T], scenario: &PathScenario<T>) -> Result<Vec<T>> {
        if !self.terms.variation_margin {
            return Ok(npvs.to_vec());
        }
        let mut account = VariationMarginAccount::new(
            self.terms.counterparty_threshold,
            self.terms.own_threshold,
            self.terms.minimum_transfer_amount,
        )?;
        npvs.iter()
            .enumerate()
            .map(|(date_index, &npv)| {
                let accrual = if date_index == 0 {
                    T::one()
                } else {
                    let discount = self
                        .accrual_request_indices
                        .get(date_index - 1)
                        .and_then(|&slot| scenario.get(date_index - 1)?.get(slot))
                        .and_then(|response| response.discounts)
                        .ok_or_else(|| {
                            QSError::EvaluationErr("Missing CSA remuneration discount".into())
                        })?;
                    if !(discount > 0.0 && discount <= f64::MAX) {
                        return Err(QSError::InvalidValueErr(
                            "CSA remuneration discount must be finite and positive".into(),
                        ));
                    }
                    T::one().div_val(discount)
                };
                let fx = if let Some(slot) = self.fx_request_index {
                    scenario
                        .get(date_index)
                        .and_then(|responses| responses.get(slot))
                        .and_then(|response| response.fx_rates)
                        .ok_or_else(|| {
                            QSError::EvaluationErr("Missing CSA collateral FX rate".into())
                        })?
                } else {
                    T::one()
                };
                if !(fx > 0.0 && fx <= f64::MAX) {
                    return Err(QSError::InvalidValueErr(
                        "CSA collateral FX rate must be finite and positive".into(),
                    ));
                }
                Ok(account
                    .exposure_after_call(npv.div_val(fx), accrual)
                    .mul_val(fx))
            })
            .collect()
    }
}

/// Evaluates exposures, adjustments and first derivatives in parallel.
///
/// Each worker records the model and aggregators once for its batch of
/// paths. It restarts at that checkpoint for each path and accumulates the
/// sensitivities of the adjustment sum before returning the batch results.
///
/// `factories` maps each netting-set id to the aggregators to apply to it
/// (reflecting the client's CSA/credit terms). Netting sets without an
/// entry contribute exposure cubes but no XVA values.
///
/// Returns NPV cubes, per-netting-set XVA values, and total sensitivities
/// summed across threads. Aggregator leaf sensitivities are prefixed with
/// the netting-set id (e.g. `"clientA.CVA.credit_spread"`).
///
/// # Errors
/// Returns an error if model construction, claim evaluation, or derivative
/// propagation fails for any thread or path.
#[allow(clippy::too_many_lines)]
pub fn evaluate_with_xva<S, H1, H2>(
    dates: &[Date],
    trades: &HashMap<String, &[ContingentClaim], H1>,
    factories: &HashMap<String, Vec<Box<dyn XvaAggregatorFactory>>, H2>,
    model_setup: &S,
) -> Result<ExposureResult>
where
    S: XvaModelSetup,
    H1: BuildHasher + Sync,
    H2: BuildHasher + Sync,
{
    evaluate_with_margin(
        dates,
        trades,
        factories,
        &HashMap::<String, VariationMarginSimulation>::new(),
        model_setup,
    )
}

/// Evaluates exposure and XVA using each netting set's variation-margin terms.
/// Exposure cubes retain raw NPVs; XVA aggregators use exposure after margin calls.
///
/// # Errors
/// Returns an error for invalid margin parameters, missing simulated collateral
/// observations, failed claim evaluation or failed derivative propagation.
pub fn evaluate_with_margin<S, H1, H2, H3>(
    dates: &[Date],
    trades: &HashMap<String, &[ContingentClaim], H1>,
    factories: &HashMap<String, Vec<Box<dyn XvaAggregatorFactory>>, H2>,
    margins: &HashMap<String, VariationMarginSimulation, H3>,
    model_setup: &S,
) -> Result<ExposureResult>
where
    S: XvaModelSetup,
    H1: BuildHasher + Sync,
    H2: BuildHasher + Sync,
    H3: BuildHasher + Sync,
{
    let path_count = model_setup.n_paths();
    if dates.is_empty() || path_count == 0 {
        return Err(QSError::InvalidValueErr(
            "Exposure requires dates and paths".into(),
        ));
    }
    let mut netting_set_ids: Vec<_> = trades.keys().cloned().collect();
    netting_set_ids.sort();
    let factories_by_set: Vec<_> = netting_set_ids
        .iter()
        .map(|id| factories.get(id).map_or(&[][..], Vec::as_slice))
        .collect();
    let margin_by_set: Vec<_> = netting_set_ids.iter().map(|id| margins.get(id)).collect();
    let claims_by_date = active_claims(dates, &netting_set_ids, trades);

    let chunk_size = path_count.div_ceil(rayon::current_num_threads());
    let chunks = (0..path_count).step_by(chunk_size).collect::<Vec<_>>();
    let chunk_results = chunks
        .into_par_iter()
        .map(|start| {
            let _scope = crate::ad::RecordingScope::new();
            Recording::start();
            model_setup.with_model(dates, &mut |model, model_leaves| {
                let bundles: Vec<Vec<_>> = factories_by_set
                    .iter()
                    .map(|factories| {
                        factories
                            .iter()
                            .map(|factory| factory.create_aggregator(dates[0], dates))
                            .collect()
                    })
                    .collect();
                let paths = start..(start + chunk_size).min(path_count);
                let mut chunk = ChunkResult::new(paths.len(), &bundles);
                Recording::checkpoint();
                for path_index in paths {
                    Recording::restart();
                    let scenario = model.generate_path(path_index)?;
                    let values =
                        value_active_claims(dates, &claims_by_date, &scenario, bundles.len())?;
                    chunk.accumulate_path(dates, &scenario, &values, &margin_by_set, &bundles)?;
                }
                Recording::release_checkpoint();
                chunk.collect_sensitivities(model_leaves, &netting_set_ids, &bundles);
                Ok(chunk)
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(reduce_chunk_results(
        &chunk_results,
        &netting_set_ids,
        &factories_by_set,
        dates,
    ))
}

type ActiveClaims<'a> = Vec<(usize, &'a ContingentClaim)>;

fn active_claims<'a, H: BuildHasher>(
    dates: &[Date],
    netting_set_ids: &[String],
    trades: &HashMap<String, &'a [ContingentClaim], H>,
) -> Vec<ActiveClaims<'a>> {
    dates
        .iter()
        .map(|date| {
            netting_set_ids
                .iter()
                .enumerate()
                .flat_map(|(set_index, id)| {
                    trades[id]
                        .iter()
                        .filter(move |claim| claim.payment_date() > *date)
                        .map(move |claim| (set_index, claim))
                })
                .collect()
        })
        .collect()
}

fn value_active_claims(
    dates: &[Date],
    claims_by_date: &[ActiveClaims<'_>],
    scenario: &PathScenario<Recorded>,
    set_count: usize,
) -> Result<Vec<Vec<Recorded>>> {
    if scenario.len() != dates.len() {
        return Err(QSError::InvalidValueErr(
            "Exposure scenario does not match the date grid".into(),
        ));
    }
    let mut values = vec![vec![Recorded::zero(); dates.len()]; set_count];
    for (date_index, claims) in claims_by_date.iter().enumerate() {
        for &(set_index, claim) in claims {
            let value = claim.evaluate_recorded(dates[date_index], &scenario[date_index])?;
            let position = &mut values[set_index][date_index];
            *position = position.add_val(value);
        }
    }
    Ok(values)
}

impl ChunkResult {
    fn new(path_count: usize, bundles: &[Vec<AggregatorBundle>]) -> Self {
        Self {
            cubes: bundles
                .iter()
                .map(|_| Vec::with_capacity(path_count))
                .collect(),
            xva_accums: bundles.iter().map(|set| vec![0.0; set.len()]).collect(),
            sensitivities: Vec::new(),
        }
    }

    fn accumulate_path(
        &mut self,
        dates: &[Date],
        scenario: &PathScenario<Recorded>,
        values: &[Vec<Recorded>],
        margins: &[Option<&VariationMarginSimulation>],
        bundles: &[Vec<AggregatorBundle>],
    ) -> Result<()> {
        let mut total = Recorded::zero();
        for (set_index, raw_values) in values.iter().enumerate() {
            // Report the pre-margin cube even when adjustments use collateral.
            self.cubes[set_index].push(raw_values.iter().map(Recorded::value).collect());
            let adjusted = margins[set_index]
                .map(|margin| margin.adjust_path(raw_values, scenario))
                .transpose()?;
            let exposures = adjusted.as_deref().unwrap_or(raw_values);
            for (aggregator_index, bundle) in bundles[set_index].iter().enumerate() {
                let contribution = bundle.aggregator.aggregate_path(exposures, dates);
                self.xva_accums[set_index][aggregator_index] += contribution.value();
                total = total.add_val(contribution);
            }
        }
        if total.is_recorded() {
            total.differentiate_accumulating()?;
        }
        Ok(())
    }

    fn collect_sensitivities(
        &mut self,
        model_leaves: &[(String, Recorded)],
        netting_set_ids: &[String],
        bundles: &[Vec<AggregatorBundle>],
    ) {
        for (label, leaf) in model_leaves {
            if let Ok(derivative) = leaf.derivative() {
                self.sensitivities.push((label.clone(), derivative.value()));
            }
        }
        for (set_id, set_bundles) in netting_set_ids.iter().zip(bundles) {
            for bundle in set_bundles {
                for (label, leaf) in &bundle.leaves {
                    if let Ok(derivative) = leaf.derivative() {
                        self.sensitivities
                            .push((format!("{set_id}.{label}"), derivative.value()));
                    }
                }
            }
        }
    }
}

/// Merges per-thread chunk results into a single [`ExposureResult`].
fn reduce_chunk_results(
    chunk_results: &[ChunkResult],
    netting_set_ids: &[String],
    factories_by_set: &[&[Box<dyn XvaAggregatorFactory>]],
    dates: &[Date],
) -> ExposureResult {
    let mut total_xva: Vec<Vec<f64>> = factories_by_set
        .iter()
        .map(|factories| vec![0.0_f64; factories.len()])
        .collect();
    let mut sensitivities_by_label: HashMap<String, f64> = HashMap::new();
    let mut merged_cubes: Vec<Vec<Vec<f64>>> = netting_set_ids.iter().map(|_| Vec::new()).collect();

    for chunk in chunk_results {
        for (totals, accums) in total_xva.iter_mut().zip(&chunk.xva_accums) {
            for (total, &value) in totals.iter_mut().zip(accums) {
                *total += value;
            }
        }
        for (label, derivative) in &chunk.sensitivities {
            *sensitivities_by_label.entry(label.clone()).or_insert(0.0) += derivative;
        }
        for (cube, paths) in merged_cubes.iter_mut().zip(&chunk.cubes) {
            cube.extend(paths.iter().cloned());
        }
    }

    let xva_values: Vec<XvaValue> = netting_set_ids
        .iter()
        .enumerate()
        .flat_map(|(set_index, set_id)| {
            factories_by_set[set_index].iter().enumerate().map(
                move |(aggregator_index, factory)| {
                    (
                        set_index,
                        set_id.clone(),
                        aggregator_index,
                        factory.name().to_string(),
                    )
                },
            )
        })
        .map(
            |(set_index, netting_set, aggregator_index, measure)| XvaValue {
                netting_set,
                measure,
                value: total_xva[set_index][aggregator_index],
            },
        )
        .collect();

    let sensitivities: Vec<(String, f64)> = sensitivities_by_label.into_iter().collect();

    let cubes = netting_set_ids
        .iter()
        .cloned()
        .zip(merged_cubes)
        .map(|(trade_id, npvs)| NpvCube {
            trade_id,
            dates: dates.to_vec(),
            npvs,
        })
        .collect();

    ExposureResult {
        cubes,
        xva_values: Some(xva_values),
        sensitivities: Some(sensitivities),
    }
}

#[cfg(feature = "plot")]
impl Plot for NpvCube {
    /// Displays the result's time-dependent exposure profiles.
    #[allow(clippy::too_many_lines)]
    fn plot(&self, path: &str) -> Result<()> {
        use crate::{
            time::daycounter::DayCounter,
            utils::{
                errors::QSError,
                plot::plotting::{
                    AreaSeries, BitMapBackend, ChartBuilder, Color, IntoDrawingArea, IntoFont,
                    LineSeries, PathElement, SeriesLabelPosition, BG_COLOR, BLACK, EE_COLOR,
                    ENE_COLOR, EPE_COLOR, GRID_COLOR, ZERO_LINE_COLOR,
                },
            },
        };

        let dc = DayCounter::Actual365;
        let ref_date = self.dates[0];
        let (epe, ene, ee) = self.exposure_profiles();

        // Find the last date with non-zero exposure, then include one more
        // point so the plot shows the drop to zero at expiry.
        let last_active = epe
            .iter()
            .zip(ene.iter())
            .zip(ee.iter())
            .rposition(|((e, n), ee)| e.abs() > 1e-12 || n.abs() > 1e-12 || ee.abs() > 1e-12)
            .map_or(self.dates.len(), |i| (i + 2).min(self.dates.len()))
            .min(self.dates.len());

        let dates = &self.dates[..last_active];
        let times: Vec<f64> = dates
            .iter()
            .map(|d| dc.year_fraction(ref_date, *d))
            .collect();
        let epe = &epe[..last_active];
        let ene = &ene[..last_active];
        let ee = &ee[..last_active];

        let all_vals: Vec<f64> = epe
            .iter()
            .chain(ene.iter())
            .chain(ee.iter())
            .copied()
            .collect();
        let y_min_raw = all_vals.iter().copied().fold(f64::MAX, f64::min);
        let y_max_raw = all_vals.iter().copied().fold(f64::MIN, f64::max);

        let margin = ((y_max_raw - y_min_raw).abs() * 0.10).max(1.0);
        let y_min = y_min_raw - margin;
        let y_max = y_max_raw + margin;
        let t_max = times.last().copied().unwrap_or(1.0);

        let root = BitMapBackend::new(path, (1024, 576)).into_drawing_area();
        root.fill(&BG_COLOR)
            .map_err(|e| QSError::EvaluationErr(e.to_string()))?;

        let mut chart = ChartBuilder::on(&root)
            .caption(
                format!("Exposure Profile - {}", self.trade_id),
                ("sans-serif", 24).into_font().color(&BLACK),
            )
            .margin(20)
            .x_label_area_size(45)
            .y_label_area_size(75)
            .build_cartesian_2d(0.0..t_max, y_min..y_max)
            .map_err(|e| QSError::EvaluationErr(e.to_string()))?;

        chart
            .configure_mesh()
            .x_desc("Time (years)")
            .y_desc("Exposure")
            .axis_desc_style(("sans-serif", 16))
            .label_style(("sans-serif", 13))
            .light_line_style(GRID_COLOR)
            .bold_line_style(GRID_COLOR.mix(0.6))
            .draw()
            .map_err(|e| QSError::EvaluationErr(e.to_string()))?;

        chart
            .draw_series(LineSeries::new(
                [(0.0, 0.0), (t_max, 0.0)],
                ZERO_LINE_COLOR.stroke_width(1),
            ))
            .map_err(|e| QSError::EvaluationErr(e.to_string()))?;

        chart
            .draw_series(AreaSeries::new(
                times.iter().zip(epe.iter()).map(|(&t, &v)| (t, v)),
                0.0,
                EPE_COLOR.mix(0.15),
            ))
            .map_err(|e| QSError::EvaluationErr(e.to_string()))?;
        chart
            .draw_series(LineSeries::new(
                times.iter().zip(epe.iter()).map(|(&t, &v)| (t, v)),
                EPE_COLOR.stroke_width(2),
            ))
            .map_err(|e| QSError::EvaluationErr(e.to_string()))?
            .label("EPE")
            .legend(move |(x, y)| {
                PathElement::new(vec![(x, y), (x + 18, y)], EPE_COLOR.stroke_width(2))
            });

        chart
            .draw_series(AreaSeries::new(
                times.iter().zip(ene.iter()).map(|(&t, &v)| (t, v)),
                0.0,
                ENE_COLOR.mix(0.15),
            ))
            .map_err(|e| QSError::EvaluationErr(e.to_string()))?;
        chart
            .draw_series(LineSeries::new(
                times.iter().zip(ene.iter()).map(|(&t, &v)| (t, v)),
                ENE_COLOR.stroke_width(2),
            ))
            .map_err(|e| QSError::EvaluationErr(e.to_string()))?
            .label("ENE")
            .legend(move |(x, y)| {
                PathElement::new(vec![(x, y), (x + 18, y)], ENE_COLOR.stroke_width(2))
            });

        chart
            .draw_series(LineSeries::new(
                times.iter().zip(ee.iter()).map(|(&t, &v)| (t, v)),
                EE_COLOR.stroke_width(1),
            ))
            .map_err(|e| QSError::EvaluationErr(e.to_string()))?
            .label("EE")
            .legend(move |(x, y)| {
                PathElement::new(vec![(x, y), (x + 18, y)], EE_COLOR.stroke_width(1))
            });

        chart
            .configure_series_labels()
            .position(SeriesLabelPosition::UpperRight)
            .margin(10)
            .background_style(BG_COLOR.mix(0.9))
            .border_style(GRID_COLOR)
            .label_font(("sans-serif", 14))
            .draw()
            .map_err(|e| QSError::EvaluationErr(e.to_string()))?;

        root.present()
            .map_err(|e| QSError::EvaluationErr(e.to_string()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xva::visitors::preprocessorexecutor::SimulationRequest;
    use crate::{
        ad::{scalar::Scalar, Recorded},
        core::{
            collateral::SingleCurveCSADiscountPolicy, makeinstrument::MakeInstrument, trade::Side,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::rates::{makeswap::MakeSwap, swap::SwapTrade},
        math::interpolation::interpolator::Interpolator,
        models::lgm::{lgmcomponents::LgmRateModel, lgmmarketmodel::LgmMarketModel},
        rates::{
            compounding::Compounding, interestrate::RateDefinition,
            yieldtermstructure::discounttermstructure::DiscountTermStructure,
        },
        time::{
            daycounter::DayCounter,
            enums::{Frequency, TimeUnit},
            schedule::MakeSchedule,
        },
        xva::{
            aggregator::{CvaAggregator, CvaFactory, XvaAggregator, XvaAggregatorFactory},
            nettingset::NettingSet,
            visitors::preprocessorexecutor::PreprocessorExecutor,
        },
    };
    use std::iter::once;

    #[test]
    fn exposure_profiles_compute_all_means() {
        let cube = NpvCube {
            trade_id: "test".to_string(),
            dates: vec![Date::new(2025, 1, 1), Date::new(2025, 2, 1)],
            npvs: vec![vec![2.0, -2.0], vec![-1.0, 4.0]],
        };

        let (epe, ene, ee) = cube.exposure_profiles();

        assert_eq!(epe, vec![1.0, 2.0]);
        assert_eq!(ene, vec![-0.5, -1.0]);
        assert_eq!(ee, vec![0.5, 1.0]);
        assert_eq!(cube.epe(), epe);
        assert_eq!(cube.ene(), ene);
        assert_eq!(cube.ee(), ee);
    }

    #[test]
    fn variation_margin_uses_collateral_currency_and_checks_market_data() -> Result<()> {
        use crate::xva::visitors::marketmodel::SimulationResponse;

        let terms = CsaTerms {
            collateral_index: MarketIndex::SOFR,
            collateral_currency: Currency::EUR,
            variation_margin: true,
            counterparty_threshold: 10.0,
            own_threshold: 20.0,
            minimum_transfer_amount: 0.0,
            credit_spread: 0.01,
            recovery: 0.4,
            funding_spread: 0.0,
            funding_spread_curve: None,
            funding_index: None,
            credit_index: None,
        };
        let margin = VariationMarginSimulation {
            terms,
            accrual_request_indices: vec![0],
            fx_request_index: Some(1),
        };
        let mut scenario: PathScenario<Recorded> = [2.0, 2.2]
            .into_iter()
            .map(|fx| {
                vec![
                    SimulationResponse {
                        discounts: Some(Recorded::one()),
                        ..SimulationResponse::default()
                    },
                    SimulationResponse {
                        fx_rates: Some(Recorded::scalar(fx)),
                        ..SimulationResponse::default()
                    },
                ]
            })
            .collect();
        let npvs = [Recorded::scalar(200.0), Recorded::scalar(220.0)];
        let adjusted = margin.adjust_path(&npvs, &scenario)?;
        assert_eq!(adjusted[0].value(), 20.0);
        assert_eq!(adjusted[1].value(), 22.0);
        let adjusted = margin.adjust_path(&npvs.map(Scalar::neg_val), &scenario)?;
        assert_eq!(adjusted[0].value(), -40.0);
        assert_eq!(adjusted[1].value(), -44.0);
        scenario[0][0].discounts = None;
        assert!(margin.adjust_path(&npvs, &scenario).is_err());
        for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            scenario[0][0].discounts = Some(Recorded::scalar(invalid));
            assert!(margin.adjust_path(&npvs, &scenario).is_err());
            scenario[0][0].discounts = Some(Recorded::one());
            scenario[0][1].fx_rates = Some(Recorded::scalar(invalid));
            assert!(margin.adjust_path(&npvs, &scenario).is_err());
            scenario[0][1].fx_rates = Some(Recorded::scalar(2.0));
        }
        Ok(())
    }

    fn make_flat_curve(ref_date: Date, rate: f64) -> (Vec<Date>, Vec<f64>) {
        let dc = DayCounter::Actual365;
        let mut dates = vec![ref_date];
        let mut dfs = vec![1.0_f64];
        for y in 1..=5 {
            let d = ref_date
                .advance(y, TimeUnit::Years)
                .expect("valid date advancement");
            let t = dc.year_fraction(ref_date, d);
            dates.push(d);
            dfs.push((-rate * t).exp());
        }
        (dates, dfs)
    }

    struct TestModelSetup {
        curve_dates: Vec<Date>,
        discount_factors: Vec<f64>,
        lambda: f64,
        sigma: f64,
        n_paths: usize,
        seed: u64,
        ref_date: Date,
        dc: DayCounter,
        requests: Vec<SimulationRequest>,
    }

    impl XvaModelSetup for TestModelSetup {
        fn n_paths(&self) -> usize {
            self.n_paths
        }

        fn with_model<R>(&self, dates: &[Date], callback: &mut ModelCallback<'_, R>) -> Result<R> {
            // The curve must use the same recorded inputs as the risk report.
            // The time-zero discount is fixed at one.
            let leaves: Vec<_> = self
                .discount_factors
                .iter()
                .enumerate()
                .skip(1)
                .map(|(index, &discount)| (format!("DF_{index}"), Recorded::new(discount)))
                .collect();
            let discounts = once(Recorded::one())
                .chain(leaves.iter().map(|(_, discount)| *discount))
                .collect();
            let curve = DiscountTermStructure::<Recorded>::new(
                self.curve_dates.clone(),
                discounts,
                self.dc,
                Interpolator::LogLinear,
                true,
            )?;

            let rate_model = LgmRateModel::new(
                Recorded::scalar(self.lambda),
                Recorded::scalar(self.sigma),
                &curve,
            );

            let mut model =
                LgmMarketModel::new(Currency::USD, MarketIndex::SOFR, self.ref_date, self.dc)
                    .with_n_paths(self.n_paths)
                    .with_seed(self.seed);

            model.add_curve_model(MarketIndex::SOFR, rate_model);
            model.set_evaluation_dates(dates.to_vec());
            model.set_requests(self.requests.clone());

            callback(&model, &leaves)
        }
    }
    struct TestData {
        ref_date: Date,
        dc: DayCounter,
        curve_dates: Vec<Date>,
        discount_factors: Vec<f64>,
        claims: Vec<ContingentClaim>,
        requests: Vec<SimulationRequest>,
        sim_dates: Vec<Date>,
    }

    fn setup() -> TestData {
        let dc = DayCounter::Actual365;
        let ref_date = Date::new(2025, 1, 15);
        let (curve_dates, discount_factors) = make_flat_curve(ref_date, 0.04);

        let swap = MakeSwap::<f64>::default()
            .with_identifier("USD_IRS_5Y".to_string())
            .with_start_date(ref_date)
            .with_maturity_date(
                ref_date
                    .advance(5, TimeUnit::Years)
                    .expect("valid date advancement"),
            )
            .with_fixed_rate(0.038)
            .with_notional(10_000_000.0)
            .with_rate_definition(RateDefinition::new(
                DayCounter::Actual360,
                Compounding::Simple,
                Frequency::Semiannual,
            ))
            .with_currency(Currency::USD)
            .with_market_index(MarketIndex::SOFR)
            .with_side(Side::LongReceive)
            .with_fixed_leg_frequency(Frequency::Quarterly)
            .with_floating_leg_frequency(Frequency::Semiannual)
            .build()
            .unwrap();
        let irs_trade = SwapTrade::new(swap, ref_date, 10_000_000.0, Side::LongReceive);
        let claims = irs_trade.into_contingent_claims().unwrap();

        let discount_policy = SingleCurveCSADiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
        let mut ns = NettingSet::new(claims, Box::new(discount_policy));
        let mut inspector = PreprocessorExecutor::new();
        inspector.visit(once(&mut ns)).expect("valid swap requests");
        let requests = inspector.requests().to_vec();
        let claims = ns.into_claims();

        let max_maturity = ref_date
            .advance(5, TimeUnit::Years)
            .expect("valid date advancement");
        let schedule = MakeSchedule::new(ref_date, max_maturity)
            .with_frequency(Frequency::Quarterly)
            .build()
            .unwrap();
        let sim_dates = schedule.dates().clone();

        TestData {
            ref_date,
            dc,
            curve_dates,
            discount_factors,
            claims,
            requests,
            sim_dates,
        }
    }

    const PATHS: usize = 1_000;
    const CREDIT_SPREAD: f64 = 0.01;
    const RECOVERY: f64 = 0.40;

    fn cva_from_cube(cube: &NpvCube, spread: f64, recovery: f64) -> f64 {
        let aggregator = CvaAggregator::new(
            spread,
            recovery,
            cube.npvs.len(),
            cube.dates[0],
            &cube.dates,
        );
        cube.npvs
            .iter()
            .map(|path| aggregator.aggregate_path(path, &cube.dates))
            .sum()
    }

    /// Revalue from the shifted discount curve using the original Sobol draws.
    fn bumped_cva(data: &TestData, pillar: usize, shift: f64) -> Result<f64> {
        let mut discounts = data.discount_factors.clone();
        discounts[pillar] += shift;
        let curve = DiscountTermStructure::<f64>::new(
            data.curve_dates.clone(),
            discounts,
            data.dc,
            Interpolator::LogLinear,
            true,
        )?;
        let mut model =
            LgmMarketModel::new(Currency::USD, MarketIndex::SOFR, data.ref_date, data.dc)
                .with_n_paths(PATHS)
                .with_seed(42);
        model.add_curve_model(MarketIndex::SOFR, LgmRateModel::new(0.05, 0.01, &curve));
        model.set_evaluation_dates(data.sim_dates.clone());
        model.set_requests(data.requests.clone());
        let evaluator = ExposureEvaluator::<f64>::new(data.sim_dates.clone(), &model);
        let trades = HashMap::from([("USD_IRS_5Y".to_string(), data.claims.as_slice())]);
        let result = evaluator.evaluate(&trades)?;
        Ok(cva_from_cube(&result.cubes[0], CREDIT_SPREAD, RECOVERY))
    }

    fn run_aad(data: &TestData) -> Result<ExposureResult> {
        let model_setup = TestModelSetup {
            curve_dates: data.curve_dates.clone(),
            discount_factors: data.discount_factors.clone(),
            lambda: 0.05,
            sigma: 0.01,
            n_paths: PATHS,
            seed: 42,
            ref_date: data.ref_date,
            dc: data.dc,
            requests: data.requests.clone(),
        };
        let factory = CvaFactory {
            credit_spread: CREDIT_SPREAD,
            recovery: RECOVERY,
            n_paths: PATHS,
            system_dfs: None,
        };
        let mut factories: HashMap<String, Vec<Box<dyn XvaAggregatorFactory>>> = HashMap::new();
        factories.insert("USD_IRS_5Y".to_string(), vec![Box::new(factory)]);
        let trades = HashMap::from([("USD_IRS_5Y".to_string(), data.claims.as_slice())]);
        evaluate_with_xva(&data.sim_dates, &trades, &factories, &model_setup)
    }

    #[test]
    fn cva_credit_and_discount_risks_match_central_bumps() -> Result<()> {
        let data = setup();
        let result = run_aad(&data)?;
        let cube = &result.cubes[0];
        let adjustment = result
            .xva_values
            .as_ref()
            .unwrap()
            .iter()
            .find(|row| row.measure == "CVA")
            .unwrap()
            .value;
        let base = cva_from_cube(cube, CREDIT_SPREAD, RECOVERY);
        assert!(base > 0.0 && (base - adjustment).abs() < 1e-6 * base);

        let sensitivities: HashMap<_, _> = result.sensitivities.unwrap().into_iter().collect();
        let check = |label: &str, central: f64, tolerance: f64| {
            let recorded = sensitivities[label];
            assert!(
                (recorded - central).abs() <= tolerance * central.abs().max(1e-8),
                "{label} reported {recorded}, central difference {central}"
            );
        };

        // Credit changes only reweight the existing exposures.
        let shift = 1e-5;
        let spread = |change| cva_from_cube(cube, CREDIT_SPREAD + change, RECOVERY);
        let recovery = |change| cva_from_cube(cube, CREDIT_SPREAD, RECOVERY + change);
        check(
            "USD_IRS_5Y.CVA.credit_spread",
            (spread(shift) - spread(-shift)) / (2.0 * shift),
            0.02,
        );
        check(
            "USD_IRS_5Y.CVA.recovery",
            (recovery(shift) - recovery(-shift)) / (2.0 * shift),
            0.02,
        );

        // Discount changes affect the paths themselves. A small bump limits
        // crossings of the positive-exposure boundary.
        let shift = 1e-7;
        for pillar in 1..data.discount_factors.len() {
            let central = (bumped_cva(&data, pillar, shift)? - bumped_cva(&data, pillar, -shift)?)
                / (2.0 * shift);
            assert!(central.abs() > 1e-6, "inactive discount DF_{pillar}");
            check(&format!("DF_{pillar}"), central, 0.05);
        }
        Ok(())
    }
}
