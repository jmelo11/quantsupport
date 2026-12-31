//! Reusable native exposure and XVA execution with setup-time risk linearization.

use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write,
    hash::BuildHasher,
    ops::Range,
};

use rayon::iter::{IntoParallelIterator, ParallelIterator};

use crate::{
    ad::{
        compiler::compileerror::CompileError,
        execution::compiledprogram::CompiledProgram,
        recorded::Recorded,
        recording::{Recording, RecordingScope},
    },
    models::lgm::marketpathplan::MarketPathPlan,
    time::date::Date,
    utils::errors::{QSError, Result},
    xva::{
        aggregation::{aggregationplan::AggregationPlan, aggregator::XVAAggregatorFactory},
        claims::{
            claimevaluationstrategy::ClaimEvaluationStrategy, contingentclaim::ContingentClaim,
        },
        netting::nettingset::NettingSet,
        processors::{
            exposureevaluator::{
                ExposureResult, NPVCube, VariationMarginSimulation, XVAModelSetup, XVAValue,
            },
            marketmodel::PathScenario,
        },
    },
};

/// Compiled exposure and adjustment calculations for a market and its netting sets.
///
/// Prepared state owns the model coefficients, their Jacobian and the compiled code.
/// The engine invalidates changed claim/CSA bindings and refreshes market
/// coefficients before reusing compatible native code.
pub struct XVAExecution {
    program: CompiledProgram,
    market: MarketPathPlan<f64>,
    parameters: Vec<f64>,
    jacobian: Vec<Vec<f64>>,
    labels: Vec<String>,
    dates: Vec<Date>,
    netting_sets: Vec<String>,
    measures: Vec<(usize, String)>,
    paths: usize,
}

/// One worker's unaggregated paths and partial adjustment and gradient sums.
struct Chunk {
    cubes: Vec<Vec<Vec<f64>>>,
    adjustments: Vec<f64>,
    gradient: Vec<f64>,
}

/// Market and adjustment coefficients in the compiled program's input order.
///
/// Only the leading coefficients carry sensitivities. The other coefficients
/// remain runtime inputs so a quote refresh can reuse the same program.
struct PathCoefficients {
    values: Vec<f64>,
    jacobian: Vec<Vec<f64>>,
    /// Input slot of each coefficient in the original market and adjustment plans.
    positions: Vec<usize>,
}

impl PathCoefficients {
    fn from_recording(leaves: &[Recorded], parameters: &[Recorded]) -> Result<Self> {
        let derivatives = Recorded::jacobian(leaves, parameters)?;
        let mut values = Vec::with_capacity(parameters.len());
        let mut jacobian = Vec::new();
        let mut positions = vec![0; parameters.len()];
        let mut inactive = Vec::new();

        // Preserve the original order within both groups. The gradient slots
        // must correspond exactly to the retained Jacobian rows.
        for (index, row) in derivatives.into_iter().enumerate() {
            let value = parameters[index].value();
            if !value.is_finite() || row.iter().any(|entry| !entry.is_finite()) {
                return Err(QSError::EvaluationErr(
                    "nonfinite compiled XVA setup coefficient or risk Jacobian".into(),
                ));
            }
            if row.iter().any(|derivative| *derivative != 0.0) {
                positions[index] = values.len();
                values.push(value);
                jacobian.push(row);
            } else {
                inactive.push((index, value));
            }
        }
        for (index, value) in inactive {
            positions[index] = values.len();
            values.push(value);
        }
        Ok(Self {
            values,
            jacobian,
            positions,
        })
    }
}

/// Claims, collateral terms and adjustment weights for one netting set during capture.
struct NettingSetPlan<'a> {
    claims: &'a [ContingentClaim],
    margin: Option<&'a VariationMarginSimulation>,
    adjustments: Vec<(AggregationPlan<f64>, Range<usize>)>,
}

impl XVAExecution {
    /// Captures a supported market/claim/aggregation setup and compiles a reusable path program.
    ///
    /// # Errors
    /// Rejects unsupported models, scripted claims or custom aggregators without
    /// native plans, invalid numerical coefficients, and native compilation failures.
    pub fn prepare<S, H1, H2, H3>(
        dates: &[Date],
        trades: &HashMap<String, &[ContingentClaim], H1>,
        factories: &HashMap<String, Vec<Box<dyn XVAAggregatorFactory>>, H2>,
        margins: &HashMap<String, VariationMarginSimulation, H3>,
        setup: &S,
        previous: Option<&Self>,
    ) -> Result<Self>
    where
        S: XVAModelSetup,
        H1: BuildHasher,
        H2: BuildHasher,
        H3: BuildHasher,
    {
        if dates.is_empty() || setup.n_paths() == 0 {
            return Err(QSError::InvalidValueErr(
                "compiled XVA requires dates and positive path count".into(),
            ));
        }
        let _scope = RecordingScope::new();
        Recording::start();
        setup.with_model(dates, &mut |model, model_leaves| {
            let market = model.compiled_path_plan()?.ok_or_else(|| {
                QSError::NotImplementedErr("market model has no compiled path plan".into())
            })?;
            if model.uses_compact_dated_requests() {
                return Err(QSError::NotImplementedErr(
                    "compiled XVA requires global request slots".into(),
                ));
            }
            let mut parameters = market.parameters().to_vec();
            let (mut labels, mut leaves): (Vec<_>, Vec<_>) = model_leaves.iter().cloned().unzip();
            let mut netting_sets: Vec<_> = trades.keys().cloned().collect();
            netting_sets.sort();
            let mut sets = Vec::with_capacity(netting_sets.len());
            let mut measures = Vec::new();
            for (ns, name) in netting_sets.iter().enumerate() {
                let mut plans = Vec::new();
                for factory in factories.get(name).into_iter().flatten() {
                    let bundle = factory.create_aggregator(dates[0], dates)?;
                    let plan = bundle.aggregator().compiled_plan(dates).ok_or_else(|| {
                        QSError::NotImplementedErr(format!(
                            "aggregator {} has no compiled path plan",
                            factory.name()
                        ))
                    })?;
                    let start = parameters.len();
                    parameters.extend(plan.coefficients());
                    plans.push((plan.numerical(), start..parameters.len()));
                    measures.push((ns, factory.name().to_owned()));
                    for (label, leaf) in bundle.leaves() {
                        labels.push(format!("{name}.{label}"));
                        leaves.push(*leaf);
                    }
                }
                sets.push(NettingSetPlan {
                    claims: trades[name],
                    margin: margins.get(name),
                    adjustments: plans,
                });
            }
            let PathCoefficients {
                mut values,
                positions,
                jacobian,
            } = PathCoefficients::from_recording(&leaves, &parameters)?;
            let numerical_market = market.map_parameters(|value| value.value());
            let coefficient_count = values.len();
            values.resize(coefficient_count + market.draw_count(), 0.0);
            let program = CompiledProgram::trace_reusing(
                &values,
                jacobian.len(),
                previous.map(|p| &p.program),
                |inputs| {
                    let coefficients: Vec<_> = positions.iter().map(|&slot| inputs[slot]).collect();
                    let scenario = numerical_market.replay(
                        &coefficients[..numerical_market.parameters().len()],
                        &inputs[coefficient_count..],
                    )?;
                    Self::evaluate_path(dates, &sets, &scenario, &coefficients)
                },
            )
            .map_err(|error| QSError::EvaluationErr(format!("compiled XVA capture: {error}")))?;
            values.truncate(coefficient_count);
            Ok(Self {
                program,
                market: numerical_market,
                parameters: values,
                jacobian,
                labels,
                dates: dates.to_vec(),
                netting_sets,
                measures,
                paths: setup.n_paths(),
            })
        })
    }

    /// Records netting-set NPVs before collateral, followed by the adjustments
    /// on collateralized exposures. Only the adjustment sum drives the gradient.
    fn evaluate_path(
        dates: &[Date],
        sets: &[NettingSetPlan<'_>],
        scenario: &PathScenario<Recorded>,
        coefficients: &[Recorded],
    ) -> Result<(Recorded, Vec<Recorded>)> {
        let mut observations = Vec::with_capacity(sets.len() * dates.len());
        let mut contributions = Vec::new();
        let mut total = Recorded::from(0.0);
        for set in sets {
            let mut npvs = vec![Recorded::from(0.0); dates.len()];
            for (date, &evaluation_date) in dates.iter().enumerate() {
                for claim in set
                    .claims
                    .iter()
                    .filter(|claim| claim.payment_date() > evaluation_date)
                {
                    let index = claim.idx().ok_or_else(|| {
                        QSError::EvaluationErr("unindexed compiled XVA claim".into())
                    })?;
                    let response = scenario
                        .get(date)
                        .and_then(|row| row.get(index))
                        .ok_or_else(|| {
                            QSError::EvaluationErr("missing compiled claim response".into())
                        })?;
                    npvs[date] += claim.evaluate(response)?;
                }
            }
            observations.extend_from_slice(&npvs);
            let exposures = match set.margin {
                Some(margin) => margin.adjust_path(&npvs, scenario)?,
                None => npvs,
            };
            for (plan, range) in &set.adjustments {
                let contribution = plan.evaluate_with(&exposures, &coefficients[range.clone()]);
                contributions.push(contribution);
                total += contribution;
            }
        }
        observations.extend(contributions);
        Ok((total, observations))
    }

    /// Whether the executable code is shared with a preceding market binding.
    #[must_use]
    pub fn shares_code_with(&self, previous: &Self) -> bool {
        self.program.shares_code_with(&previous.program)
    }

    /// Executes the native path kernel in parallel and returns cubes, adjustments and first derivatives.
    ///
    /// Each worker owns fixed input/output buffers. Random draws match the capture
    /// model's Sobol dimensions and antithetic pairing. Path normalization is
    /// already part of the aggregation plan and is not applied a second time.
    ///
    /// # Errors
    /// Rejects invalid random layouts, buffer mismatches and nonfinite native outputs.
    pub fn evaluate(&self) -> Result<ExposureResult> {
        let threads = rayon::current_num_threads().max(1);
        let size = self.paths.div_ceil(threads);
        let chunks: Vec<_> = (0..self.paths)
            .step_by(size)
            .map(|start| (start, (start + size).min(self.paths)))
            .collect();
        let chunks: Vec<Chunk> = chunks
            .into_par_iter()
            .map(|(start, end)| self.run_chunk(start, end))
            .collect::<Result<_>>()?;
        let mut cubes: Vec<Vec<Vec<f64>>> = self
            .netting_sets
            .iter()
            .map(|_| Vec::with_capacity(self.paths))
            .collect();
        let mut adjustments = vec![0.0; self.measures.len()];
        let mut gradient = vec![0.0; self.program.gradient_count()];
        for chunk in chunks {
            for (target, source) in cubes.iter_mut().zip(chunk.cubes) {
                target.extend(source);
            }
            for (target, source) in adjustments.iter_mut().zip(chunk.adjustments) {
                *target += source;
            }
            for (target, source) in gradient.iter_mut().zip(chunk.gradient) {
                *target += source;
            }
        }
        let mut sensitivities = BTreeMap::new();
        for (column, label) in self.labels.iter().enumerate() {
            let derivative = gradient
                .iter()
                .zip(&self.jacobian)
                .map(|(gradient, row)| gradient * row[column])
                .sum::<f64>();
            *sensitivities.entry(label.clone()).or_insert(0.0) += derivative;
        }
        let values = self
            .measures
            .iter()
            .zip(adjustments)
            .map(|((ns, measure), value)| {
                XVAValue::new(self.netting_sets[*ns].clone(), measure.clone(), value)
            })
            .collect();
        let cubes = self
            .netting_sets
            .iter()
            .cloned()
            .zip(cubes)
            .map(|(trade_id, npvs)| NPVCube::new(trade_id, self.dates.clone(), npvs))
            .collect();
        Ok(ExposureResult::new(
            cubes,
            Some(values),
            Some(sensitivities.into_iter().collect()),
        ))
    }

    /// Evaluates a deterministic range of paths into private cube and gradient buffers.
    fn run_chunk(&self, start: usize, end: usize) -> Result<Chunk> {
        let coefficients = self.parameters.len();
        let active = self.program.gradient_count();
        let mut inputs = vec![0.0; self.program.input_count()];
        inputs[..coefficients].copy_from_slice(&self.parameters);
        let mut output = vec![0.0; self.program.output_count()];
        let mut gradient = vec![0.0; active];
        let mut scratch = vec![0.0; self.market.factor_count()];
        let mut chunk = Chunk {
            cubes: self
                .netting_sets
                .iter()
                .map(|_| Vec::with_capacity(end - start))
                .collect(),
            adjustments: vec![0.0; self.measures.len()],
            gradient: vec![0.0; active],
        };
        for path in start..end {
            self.market
                .fill_draws(path, &mut inputs[coefficients..], &mut scratch)?;
            self.program
                .evaluate(&inputs, &mut output, &mut gradient)
                .map_err(|error| match error {
                    CompileError::ComparisonChanged => QSError::InvalidValueErr(
                        "simulation input changed a recorded validation comparison".into(),
                    ),
                    other => QSError::EvaluationErr(format!("compiled XVA execution: {other}")),
                })?;
            if output
                .iter()
                .chain(&gradient)
                .any(|value| !value.is_finite())
            {
                return Err(QSError::EvaluationErr(format!(
                    "nonfinite compiled XVA path {path}"
                )));
            }
            let date_count = self.dates.len();
            for (ns, cube) in chunk.cubes.iter_mut().enumerate() {
                cube.push(output[ns * date_count..(ns + 1) * date_count].to_vec());
            }
            for (target, &value) in chunk
                .adjustments
                .iter_mut()
                .zip(&output[self.netting_sets.len() * date_count..])
            {
                *target += value;
            }
            for (target, &value) in chunk.gradient.iter_mut().zip(&gradient) {
                *target += value;
            }
        }
        Ok(chunk)
    }

    /// Exact current claim/CSA binding identity for supported built-in strategies.
    /// Unsupported strategies use the existing engine path instead of a stale cache.
    #[must_use]
    pub fn binding_key<S: BuildHasher>(sets: &HashMap<String, NettingSet, S>) -> Option<String> {
        let mut ordered = sets.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|(id, _)| *id);
        let mut result = String::new();
        for (id, set) in ordered {
            let _ = write!(result, "{id:?}:{:?}:", set.csa_terms());
            for claim in set.claims() {
                result.push_str(&claim_key(claim)?);
            }
        }
        Some(result)
    }
}

/// Encodes a supported claim's structure for prepared-program binding invalidation.
fn claim_key(claim: &ContingentClaim) -> Option<String> {
    let strategy = match claim.evaluation_strategy() {
        ClaimEvaluationStrategy::Deterministic { amount } => format!("det:{:x}", amount.to_bits()),
        ClaimEvaluationStrategy::LinearRate {
            spread,
            day_counter,
        } => format!("linear:{:x}:{day_counter:?}", spread.to_bits()),
        ClaimEvaluationStrategy::NonLinearRate {
            spread,
            day_counter,
            strike,
            payoff_ops,
        } => format!(
            "nonlinear:{:x}:{day_counter:?}:{:x}:{payoff_ops:?}",
            spread.to_bits(),
            strike.to_bits()
        ),
        ClaimEvaluationStrategy::SpotPayoff {
            observation_date,
            strike,
            payoff_ops,
        } => format!(
            "spot:{observation_date:?}:{:x}:{payoff_ops:?}",
            strike.to_bits()
        ),
        ClaimEvaluationStrategy::ExerciseContingent {
            exercise_date,
            exercise_group,
            inner,
        } => format!(
            "exercise:{exercise_date:?}:{exercise_group}:{}",
            claim_key(inner)?
        ),
        ClaimEvaluationStrategy::PathDependent { .. }
        | ClaimEvaluationStrategy::Scripted { .. } => return None,
    };
    Some(format!(
        "{:?}:{:?}:{:?}:{:?}:{strategy};",
        (
            claim.trade_id(),
            claim.leg_id(),
            claim.idx(),
            claim.payment_date(),
            claim.fixing_date()
        ),
        (
            claim.accrual_start(),
            claim.accrual_end(),
            claim.currency(),
            claim.foreign_currency()
        ),
        (
            claim.notional().to_bits(),
            claim.side(),
            claim.index(),
            claim.realized_fixing().map(f64::to_bits)
        ),
        claim.partial_fixing().map(|partial| (
            partial.realized_accrual_factor().to_bits(),
            partial.original_accrual_start(),
            claim.forecast_start()
        ))
    ))
}
