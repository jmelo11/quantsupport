//! Monte Carlo exposure evaluator.
//!
//! [`ExposureEvaluator`](crate::xva::visitors::exposureevaluator::ExposureEvaluator) computes per-trade NPV cubes and optionally
//! XVA values with sensitivities through per-path capture and native gradients.
//!
//! Two modes:
//! - `evaluate` -- generic `T`, returns NPV cubes only.
//! - `evaluate_with_xva` -- `Recorded`-only free function, returns cubes
//!   plus XVA values and sensitivities.

use crate::{
    ad::{scalar::Scalar, Recorded, Recording, RecordingScope},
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
use std::{
    collections::{BTreeMap, HashMap},
    hash::BuildHasher,
};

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

/// Selects which positions are summed into each raw exposure cube.
/// Adjustments always use the complete netting agreement.
#[derive(Clone, Copy, Default)]
pub enum CubeGrouping {
    /// A cube for each netting agreement.
    #[default]
    NettingSet,
    /// A cube for each distinct trade identifier.
    Trade,
}

impl CubeGrouping {
    /// Returns the reporting identifier of a claim under this grouping.
    #[must_use]
    pub fn identifier<'a>(self, agreement: &'a str, claim: &'a ContingentClaim) -> &'a str {
        match self {
            Self::NettingSet => agreement,
            Self::Trade => claim.trade_id(),
        }
    }

    /// Returns sorted cube identifiers and their positions in the result.
    #[must_use]
    pub fn layout<H: BuildHasher>(
        self,
        agreements: &HashMap<String, &[ContingentClaim], H>,
    ) -> (Vec<String>, HashMap<String, usize>) {
        let mut ids: Vec<String> = match self {
            Self::NettingSet => agreements.keys().cloned().collect(),
            Self::Trade => agreements
                .values()
                .flat_map(|claims| claims.iter().map(|claim| claim.trade_id().to_owned()))
                .collect(),
        };
        ids.sort();
        ids.dedup();
        let indices = ids
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, id)| (id, index))
            .collect();
        (ids, indices)
    }
}

/// Selects raw exposure cubes and first-order adjustment derivatives for one run.
#[derive(Clone, Copy)]
pub struct ExposureOutputs {
    /// Groups the raw path values, or omits their storage when only risk is requested.
    pub cubes: Option<CubeGrouping>,
    /// Whether to differentiate the combined adjustments.
    pub sensitivities: bool,
}

impl From<CubeGrouping> for ExposureOutputs {
    fn from(cubes: CubeGrouping) -> Self {
        Self {
            cubes: Some(cubes),
            sensitivities: true,
        }
    }
}

impl ExposureOutputs {
    /// Returns the cube identifiers and offsets needed for the selected output.
    #[must_use]
    pub fn cube_layout<H: BuildHasher>(
        self,
        agreements: &HashMap<String, &[ContingentClaim], H>,
    ) -> (Vec<String>, HashMap<String, usize>) {
        self.cubes
            .map_or_else(Default::default, |group| group.layout(agreements))
    }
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
    /// Raw derivatives of each agreement's combined adjustments, keyed by agreement
    /// and market input. Populated by the portfolio pricer.
    pub agreement_sensitivities: Option<BTreeMap<String, BTreeMap<String, f64>>>,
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
            agreement_sensitivities: None,
        })
    }
}

/// Callback type for [`XvaModelSetup::with_model`].
///
/// Receives a thread-local `MarketModel<Recorded>` and the tracked
/// `(label, Recorded)` leaves, returns an arbitrary `Result<R>`.
pub type ModelCallback<'a, R> =
    dyn FnMut(&dyn MarketModel<Recorded>, &[(String, Recorded)]) -> Result<R> + 'a;

/// Per-thread model construction for parallel compiler captures.
///
/// Each rayon thread calls [`with_model`](Self::with_model) once. The
/// implementation creates owned `Recorded` curves, calls
/// `register_pillars`, builds a `MarketModel<Recorded>` that borrows
/// those curves, and invokes the callback with the model and its tracked
/// leaves. Everything stays on the stack of `with_model`, so no
/// self-referential struct is needed.
pub trait XvaModelSetup: Send + Sync {
    /// Number of Monte Carlo paths to generate.
    fn n_paths(&self) -> usize;

    /// Build a per-thread model and invoke `callback` with it.
    ///
    /// Must be called after `start_recording_fwd` and before
    /// `set_mark_fwd`. The callback receives:
    /// - `model` -- a `MarketModel<Recorded>` whose curves have pillars on
    ///   the current thread's capture.
    /// - `leaves` -- tracked `(label, Recorded)` pairs whose adjoints carry
    ///   curve sensitivities after the differentiate pass.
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

/// Parallel AAD evaluation.
///
/// Per rayon thread:
/// 1. `rewind_to_init_fwd` then `start_recording_fwd`.
/// 2. `model_setup.with_model()` creates per-thread model with pillar
///    leaves on capture (pre-mark).
/// 3. Inside the callback: create per-netting-set aggregators (pre-mark),
///    `set_mark_fwd`, then path loop: `rewind_to_mark` -> `generate_path`
///    -> evaluate claims -> aggregate -> `differentiate_accumulating`.
/// 4. `propagate_mark_to_start` then read pillar + aggregator leaf adjoints.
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
#[allow(clippy::too_many_lines)]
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
    evaluate_grouped_exposure(
        dates,
        trades,
        factories,
        margins,
        model_setup,
        CubeGrouping::NettingSet,
    )
}

/// Calculates portfolio adjustments and groups the raw path observations as requested.
///
/// # Errors
/// Propagates errors from model preparation, claim evaluation and aggregation.
#[allow(clippy::too_many_lines)]
pub fn evaluate_grouped_exposure<S, H1, H2, H3>(
    dates: &[Date],
    trades: &HashMap<String, &[ContingentClaim], H1>,
    factories: &HashMap<String, Vec<Box<dyn XvaAggregatorFactory>>, H2>,
    margins: &HashMap<String, VariationMarginSimulation, H3>,
    model_setup: &S,
    outputs: impl Into<ExposureOutputs>,
) -> Result<ExposureResult>
where
    S: XvaModelSetup,
    H1: BuildHasher + Sync,
    H2: BuildHasher + Sync,
    H3: BuildHasher + Sync,
{
    let n_paths = model_setup.n_paths();
    let n_dates = dates.len();
    let mut ns_ids: Vec<String> = trades.keys().cloned().collect();
    ns_ids.sort();
    let ns_ids = &ns_ids;
    let outputs = outputs.into();
    let (cube_ids, indices) = outputs.cube_layout(trades);
    let indices = &indices;

    // Per-netting-set factory slices, aligned with `ns_ids`.
    let ns_factories: Vec<&[Box<dyn XvaAggregatorFactory>]> = ns_ids
        .iter()
        .map(|id| factories.get(id).map_or(&[][..], Vec::as_slice))
        .collect();
    let ns_factories = &ns_factories;

    let active_claims_by_date: Vec<Vec<(usize, Option<usize>, &ContingentClaim)>> = dates
        .iter()
        .map(|eval_date| {
            ns_ids
                .iter()
                .enumerate()
                .flat_map(|(ns_index, ns_id)| {
                    trades[ns_id.as_str()]
                        .iter()
                        .filter(move |claim| claim.payment_date() > *eval_date)
                        .map(move |claim| {
                            (
                                ns_index,
                                outputs
                                    .cubes
                                    .map(|group| indices[group.identifier(ns_id, claim)]),
                                claim,
                            )
                        })
                })
                .collect()
        })
        .collect();
    let active_claims_by_date = &active_claims_by_date;

    // Build chunks (one per rayon thread)
    let n_threads = rayon::current_num_threads();
    let chunk_size = n_paths.div_ceil(n_threads);

    let chunks: Vec<(usize, usize)> = (0..n_threads)
        .map(|t| {
            let start = t * chunk_size;
            let end = (start + chunk_size).min(n_paths);
            (start, end)
        })
        .filter(|(s, e)| s < e)
        .collect();

    let chunk_results: Vec<ChunkResult> = chunks
        .into_par_iter()
        .map(|(start, end)| -> Result<ChunkResult> {
            let _scope = RecordingScope::new();
            if outputs.sensitivities {
                Recording::start();
            }

            model_setup.with_model(dates, &mut |model, model_leaves| {
                // Per-netting-set aggregator bundles (pre-mark leaves).
                let bundles: Vec<Vec<AggregatorBundle>> = ns_factories
                    .iter()
                    .map(|fs| {
                        fs.iter()
                            .map(|f| f.create_aggregator(dates[0], dates))
                            .collect()
                    })
                    .collect();

                Recording::checkpoint();

                let mut xva_accums: Vec<Vec<f64>> =
                    bundles.iter().map(|b| vec![0.0_f64; b.len()]).collect();
                let mut cubes: Vec<Vec<Vec<f64>>> = cube_ids
                    .iter()
                    .map(|_| Vec::with_capacity(end - start))
                    .collect();

                for i in start..end {
                    Recording::restart();

                    let scenario = model.generate_path(i)?;
                    let mut total = Recorded::zero();
                    let mut ns_npvs = vec![vec![Recorded::zero(); n_dates]; ns_ids.len()];
                    let mut cube_npvs = vec![vec![0.0_f64; n_dates]; cube_ids.len()];

                    for (date_index, active_claims) in active_claims_by_date.iter().enumerate() {
                        let date_responses = &scenario[date_index];
                        for &(ns_index, cube_index, claim) in active_claims {
                            let value =
                                claim.evaluate_recorded(dates[date_index], date_responses)?;
                            ns_npvs[ns_index][date_index] =
                                ns_npvs[ns_index][date_index].add_val(value);
                            if let Some(index) = cube_index {
                                cube_npvs[index][date_index] += value.value();
                            }
                        }
                    }

                    for (cube, path) in cubes.iter_mut().zip(cube_npvs) {
                        cube.push(path);
                    }
                    for (ns, npvs) in ns_npvs.iter().enumerate() {
                        let adjusted = margins
                            .get(&ns_ids[ns])
                            .map(|margin| margin.adjust_path(npvs, &scenario))
                            .transpose()?;
                        let exposures = adjusted.as_deref().unwrap_or(npvs);

                        // Per-netting-set aggregation with the client's own terms.
                        for (a, bundle) in bundles[ns].iter().enumerate() {
                            let c_p = bundle.aggregator.aggregate_path(exposures, dates);
                            xva_accums[ns][a] += c_p.value();
                            if outputs.sensitivities {
                                total = total.add_val(c_p);
                            }
                        }
                    }

                    if outputs.sensitivities && total.is_recorded() {
                        total.differentiate_accumulating()?;
                    }
                }

                Recording::release_checkpoint();

                let mut sensitivities = Vec::new();
                if outputs.sensitivities {
                    for (label, leaf) in model_leaves {
                        if let Ok(adj) = leaf.derivative() {
                            sensitivities.push((label.clone(), adj.value()));
                        }
                    }
                    for (ns_id, ns_bundles) in ns_ids.iter().zip(&bundles) {
                        for bundle in ns_bundles {
                            for (label, leaf) in &bundle.leaves {
                                if let Ok(adj) = leaf.derivative() {
                                    sensitivities.push((format!("{ns_id}.{label}"), adj.value()));
                                }
                            }
                        }
                    }
                }

                Ok(ChunkResult {
                    cubes,
                    xva_accums,
                    sensitivities,
                })
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let result = reduce_chunk_results(
        &chunk_results,
        ns_ids,
        ns_factories,
        dates,
        &cube_ids,
        outputs.sensitivities,
    );

    Ok(result)
}

/// Merges per-thread chunk results into a single [`ExposureResult`].
fn reduce_chunk_results(
    chunk_results: &[ChunkResult],
    ns_ids: &[String],
    ns_factories: &[&[Box<dyn XvaAggregatorFactory>]],
    dates: &[Date],
    cube_ids: &[String],
    with_sensitivities: bool,
) -> ExposureResult {
    let mut total_xva: Vec<Vec<f64>> = ns_factories
        .iter()
        .map(|fs| vec![0.0_f64; fs.len()])
        .collect();
    let mut sens_map: HashMap<String, f64> = HashMap::new();
    let mut merged_cubes: Vec<Vec<Vec<f64>>> = cube_ids.iter().map(|_| Vec::new()).collect();

    for chunk in chunk_results {
        for (totals, accums) in total_xva.iter_mut().zip(&chunk.xva_accums) {
            for (total, &value) in totals.iter_mut().zip(accums) {
                *total += value;
            }
        }
        for (label, adj) in &chunk.sensitivities {
            *sens_map.entry(label.clone()).or_insert(0.0) += adj;
        }
        for (cube, paths) in merged_cubes.iter_mut().zip(&chunk.cubes) {
            cube.extend(paths.iter().cloned());
        }
    }

    let xva_values: Vec<XvaValue> = ns_ids
        .iter()
        .enumerate()
        .flat_map(|(ns, ns_id)| {
            ns_factories[ns]
                .iter()
                .enumerate()
                .map(move |(a, f)| (ns, ns_id.clone(), a, f.name().to_string()))
        })
        .map(|(ns, netting_set, a, measure)| XvaValue {
            netting_set,
            measure,
            value: total_xva[ns][a],
        })
        .collect();

    let sensitivities: Vec<(String, f64)> = sens_map.into_iter().collect();

    let cubes = cube_ids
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
        sensitivities: with_sensitivities.then_some(sensitivities),
        agreement_sensitivities: None,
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
            collateral::SingleCurveCSADiscountPolicy, makeinstrument::MakeInstrument,
            pillars::Pillars, trade::Side,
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
            makecontigentclaim::IntoContingentClaims,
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
            let dfs: Vec<Recorded> = self
                .discount_factors
                .iter()
                .map(|&v| Recorded::scalar(v))
                .collect();

            let n_inner = self.discount_factors.len() - 1;
            let pillar_values: Vec<Recorded> = self.discount_factors[1..]
                .iter()
                .map(|&v| Recorded::scalar(v))
                .collect();
            let pillar_labels: Vec<String> =
                (0..n_inner).map(|i| format!("DF_{}", i + 1)).collect();

            let mut curve = DiscountTermStructure::<Recorded>::new(
                self.curve_dates.clone(),
                dfs,
                self.dc,
                Interpolator::LogLinear,
                true,
            )
            .unwrap()
            .with_pillar_values(pillar_values)
            .unwrap()
            .with_pillar_labels(pillar_labels)
            .unwrap();

            curve.register_pillars();

            let leaves: Vec<(String, Recorded)> = curve
                .pillars()
                .unwrap_or_default()
                .into_iter()
                .map(|(label, &val)| (label, val))
                .collect();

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
        let claims = irs_trade.into_contingent_claims("USD_IRS_5Y").unwrap();

        let discount_policy = SingleCurveCSADiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
        let mut ns = NettingSet::new(claims, Box::new(discount_policy));
        let mut inspector = PreprocessorExecutor::new();
        inspector.visit(once(&mut ns));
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

    fn build_f64_curve(
        curve_dates: &[Date],
        dfs: &[f64],
        dc: DayCounter,
        bump_index: Option<usize>,
        bump: f64,
    ) -> DiscountTermStructure<f64> {
        let mut dfs = dfs.to_vec();
        if let Some(j) = bump_index {
            dfs[j + 1] += bump;
        }
        DiscountTermStructure::<f64>::new(
            curve_dates.to_vec(),
            dfs,
            dc,
            Interpolator::LogLinear,
            true,
        )
        .unwrap()
    }

    fn compute_cva_from_cube(
        cube: &NpvCube,
        credit_spread: f64,
        recovery: f64,
        n_paths: usize,
        ref_date: Date,
        dates: &[Date],
    ) -> f64 {
        let cva_agg = CvaAggregator::<f64>::new(credit_spread, recovery, n_paths, ref_date, dates);
        cube.npvs
            .iter()
            .map(|npvs| cva_agg.aggregate_path(npvs, dates))
            .sum::<f64>()
    }

    fn compute_cva_f64(
        td: &TestData,
        bump_index: Option<usize>,
        bump: f64,
        credit_spread: f64,
        recovery: f64,
        n_paths: usize,
    ) -> f64 {
        let curve = build_f64_curve(
            &td.curve_dates,
            &td.discount_factors,
            td.dc,
            bump_index,
            bump,
        );
        let rate_model = LgmRateModel::new(0.05_f64, 0.01_f64, &curve);
        let mut model = LgmMarketModel::new(Currency::USD, MarketIndex::SOFR, td.ref_date, td.dc)
            .with_n_paths(n_paths)
            .with_seed(42);
        model.add_curve_model(MarketIndex::SOFR, rate_model);
        model.set_evaluation_dates(td.sim_dates.clone());
        model.set_requests(td.requests.clone());

        let evaluator = ExposureEvaluator::<f64>::new(td.sim_dates.clone(), &model);
        let mut trades_map = HashMap::new();
        trades_map.insert("USD_IRS_5Y".to_string(), td.claims.as_slice());
        let result = evaluator.evaluate(&trades_map).unwrap();

        compute_cva_from_cube(
            &result.cubes[0],
            credit_spread,
            recovery,
            n_paths,
            td.ref_date,
            &td.sim_dates,
        )
    }

    fn run_aad(td: &TestData, n_paths: usize, credit_spread: f64, recovery: f64) -> ExposureResult {
        let model_setup = TestModelSetup {
            curve_dates: td.curve_dates.clone(),
            discount_factors: td.discount_factors.clone(),
            lambda: 0.05,
            sigma: 0.01,
            n_paths,
            seed: 42,
            ref_date: td.ref_date,
            dc: td.dc,
            requests: td.requests.clone(),
        };
        let cva_factory = CvaFactory {
            credit_spread,
            recovery,
            n_paths,
            system_dfs: None,
        };
        let mut factories: HashMap<String, Vec<Box<dyn XvaAggregatorFactory>>> = HashMap::new();
        factories.insert("USD_IRS_5Y".to_string(), vec![Box::new(cva_factory)]);
        let mut trades: HashMap<String, &[_]> = HashMap::new();
        trades.insert("USD_IRS_5Y".to_string(), td.claims.as_slice());
        evaluate_with_xva(&td.sim_dates, &trades, &factories, &model_setup).unwrap()
    }

    #[test]
    fn cva_credit_sensitivities_vs_bump() {
        let td = setup();
        let n_paths: usize = 1_000;
        let credit_spread = 0.01;
        let recovery = 0.40;

        let result = run_aad(&td, n_paths, credit_spread, recovery);

        let aad_cva = result
            .xva_values
            .as_ref()
            .unwrap()
            .iter()
            .find(|v| v.measure == "CVA")
            .unwrap()
            .value;
        let aad_sens: HashMap<String, f64> = result
            .sensitivities
            .as_ref()
            .unwrap()
            .iter()
            .cloned()
            .collect();

        let cube = &result.cubes[0];
        let base_cva = compute_cva_from_cube(
            cube,
            credit_spread,
            recovery,
            n_paths,
            td.ref_date,
            &td.sim_dates,
        );
        let cva_err = ((base_cva - aad_cva) / aad_cva).abs();
        assert!(
            cva_err < 1e-6,
            "Base CVA mismatch: AAD={aad_cva}, Cube={base_cva}"
        );

        let h = 1e-5;
        let cva_cs_up = compute_cva_from_cube(
            cube,
            credit_spread + h,
            recovery,
            n_paths,
            td.ref_date,
            &td.sim_dates,
        );
        let cva_cs_dn = compute_cva_from_cube(
            cube,
            credit_spread - h,
            recovery,
            n_paths,
            td.ref_date,
            &td.sim_dates,
        );
        let bump_cs = (cva_cs_up - cva_cs_dn) / (2.0 * h);
        let aad_cs = *aad_sens.get("USD_IRS_5Y.CVA.credit_spread").unwrap_or(&0.0);

        let cva_rec_up = compute_cva_from_cube(
            cube,
            credit_spread,
            recovery + h,
            n_paths,
            td.ref_date,
            &td.sim_dates,
        );
        let cva_rec_dn = compute_cva_from_cube(
            cube,
            credit_spread,
            recovery - h,
            n_paths,
            td.ref_date,
            &td.sim_dates,
        );
        let bump_rec = (cva_rec_up - cva_rec_dn) / (2.0 * h);
        let aad_rec = *aad_sens.get("USD_IRS_5Y.CVA.recovery").unwrap_or(&0.0);

        for (label, aad_val, bump_val) in [
            ("CVA.credit_spread", aad_cs, bump_cs),
            ("CVA.recovery", aad_rec, bump_rec),
        ] {
            let rel_err = if aad_val.abs() > 1e-10 {
                ((bump_val - aad_val) / aad_val).abs()
            } else {
                0.0
            };
            assert!(
                rel_err < 0.02,
                "{label}: AAD={aad_val:.4}, Bump={bump_val:.4}, rel err={:.4}%",
                rel_err * 100.0
            );
        }
    }

    #[test]
    fn cva_curve_sensitivities_vs_bump() {
        let td = setup();
        let n_paths: usize = 1_000;
        let credit_spread = 0.01;
        let recovery = 0.40;

        let result = run_aad(&td, n_paths, credit_spread, recovery);

        let aad_sens: HashMap<String, f64> = result
            .sensitivities
            .as_ref()
            .unwrap()
            .iter()
            .cloned()
            .collect();

        let h = 1e-4;
        let n_pillars = td.discount_factors.len() - 1;

        let mut max_rel_err = 0.0_f64;
        for j in 0..n_pillars {
            let label = format!("DF_{}", j + 1);
            let aad_val = *aad_sens.get(&label).unwrap_or(&0.0);
            if aad_val.abs() < 1e-6 {
                continue;
            }

            let cva_up = compute_cva_f64(&td, Some(j), h, credit_spread, recovery, n_paths);
            let cva_dn = compute_cva_f64(&td, Some(j), -h, credit_spread, recovery, n_paths);
            let bump_val = (cva_up - cva_dn) / (2.0 * h);

            let rel_err = if aad_val.abs() > 1e-10 {
                ((bump_val - aad_val) / aad_val).abs()
            } else {
                0.0
            };

            max_rel_err = max_rel_err.max(rel_err);
        }

        assert!(
            max_rel_err < 0.05,
            "Max relative error {:.2}% exceeds 5% tolerance",
            max_rel_err * 100.0
        );
    }
}
