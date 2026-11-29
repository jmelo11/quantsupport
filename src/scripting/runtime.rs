/*
This file is part of QuantSupport's Rust rewrite and adaptation of the
derivatives scripting code written by Antoine Savine in 2018.

The original code is the strict intellectual property of Antoine Savine.

A license to use and alter the original code for personal and commercial
applications is freely granted to any person or company that purchased a copy
of the book:

Modern Computational Finance: Scripting for Derivatives and XVA
Jesper Andreasen and Antoine Savine
Wiley, 2018

This attribution and license notice must be preserved at the top of this file.
*/

//! Model-backed scripting runtime.
use std::{
    collections::HashMap,
    ops::Range,
    sync::{Mutex, PoisonError},
};

use rayon::iter::{IntoParallelIterator, ParallelIterator};

use crate::{
    ad::{CompiledProgram, Recorded, Recording, RecordingScope},
    core::marketdatahandling::discountrequest::DiscountRequest,
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    models::lgm::simulation::LgmSimulation,
    scripting::{
        data::simulationdata::{SimulationData, SimulationPath},
        nodes::{event::EventStream, traits::NodeVisitor},
        request::SimulationDataRequest,
        visitors::{
            domainprocessor::DomainProcessor,
            evaluator::{CapturedCashflow, SingleScenarioEvaluator, Value},
            fuzzyevaluator::FuzzyEvaluator,
            ifconditiontransform::IfConditionTransform,
            ifprocessor::IfProcessor,
            varindexer::VarIndexer,
        },
    },
    time::date::Date,
    utils::errors::{QSError, Result},
    xva::visitors::{
        marketmodel::{MarketModel, PathScenario, SimulationResponse},
        preprocessorexecutor::SimulationRequest,
    },
};

use super::execution::{ScriptExecution, ScriptLayout};

#[derive(Clone, Copy)]
struct ResponseRange {
    start: usize,
    len: usize,
}

#[derive(Clone, Copy)]
struct EventResponseMap {
    event_start: usize,
    discounts: ResponseRange,
    forwards: ResponseRange,
    forward_discounts: ResponseRange,
    fx: ResponseRange,
    spots: ResponseRange,
}

// Restore the caller's compiler capture mark on every exit, including pilot-path failures.
struct ScriptRecordingCheckpoint;

impl Drop for ScriptRecordingCheckpoint {
    fn drop(&mut self) {
        Recording::release_checkpoint();
    }
}

impl EventResponseMap {
    /// Rebases response ranges when the model supplies compact per-event responses.
    fn for_layout(self, compact: bool) -> Self {
        if !compact {
            return self;
        }
        let local = |range: ResponseRange| ResponseRange {
            start: range.start - self.event_start,
            len: range.len,
        };
        Self {
            event_start: 0,
            discounts: local(self.discounts),
            forwards: local(self.forwards),
            forward_discounts: local(self.forward_discounts),
            fx: local(self.fx),
            spots: local(self.spots),
        }
    }
}

/// Compiled event stream ready to run on an existing market model.
///
/// Compilation parses no market data and creates no model. It only assigns
/// variable and response indices and translates the script's requirements to
/// the request types shared by the rest of QuantSupport.
pub struct ScriptEngine {
    native_code: Mutex<Option<CompiledProgram>>,
    event_stream: EventStream,
    reference_date: Date,
    local_currency: Currency,
    local_discount_index: MarketIndex,
    requests: Vec<SimulationDataRequest>,
    model_requests: Vec<SimulationRequest>,
    model_request_dates: Vec<Option<Date>>,
    response_maps: Vec<EventResponseMap>,
    variable_indexes: HashMap<String, usize>,
    n_variables: usize,
    max_nested_ifs: usize,
}

/// Callback used by [`ScriptModelSetup`] to expose a model whose AD leaves
/// belong to the calling Rayon worker's compiler capture.
pub type ScriptModelCallback<'a, R> =
    dyn FnMut(&mut dyn MarketModel<Recorded>, &[(String, Recorded)]) -> Result<R> + 'a;

/// Factory for rebuilding a script market model on each Rayon worker.
///
/// Model inputs are registered in the caller's compiler capture. Supported
/// layouts prepare shared native path code; other layouts build independent
/// worker captures. Detached numerical market data can be retained safely.
pub trait ScriptModelSetup: Send + Sync {
    /// Returns the total number of Monte Carlo paths.
    fn n_paths(&self) -> usize;

    /// Builds one model on the current worker's compiler capture and invokes `callback`.
    ///
    /// `leaves` contains stable labels and the corresponding AD leaves. Their
    /// adjoints are reduced across workers by
    /// [`ScriptEngine::evaluate_parallel`].
    ///
    /// # Errors
    /// Returns an error if model construction or callback execution fails.
    fn with_model<R>(&self, callback: &mut ScriptModelCallback<'_, R>) -> Result<R>;
}

impl ScriptModelSetup for LgmSimulation {
    fn n_paths(&self) -> usize {
        self.n_paths()
    }
    fn with_model<R>(&self, callback: &mut ScriptModelCallback<'_, R>) -> Result<R> {
        self.with_model(&mut |model, leaves| callback(model, leaves))
    }
}

/// Values and first-order sensitivities produced by parallel script pricing.
#[derive(Debug)]
pub struct ParallelScriptEvaluation {
    /// Path-averaged numeric script variables.
    pub values: HashMap<String, f64>,
    /// First-order adjoints keyed by the labels supplied by
    /// [`ScriptModelSetup::with_model`].
    pub sensitivities: Vec<(String, f64)>,
    /// Unadjusted path-averaged payments ordered by payment date.
    ///
    /// Their discounted sum estimates total emitted payments. The selected
    /// result variable may instead use control variates, so the two estimators
    /// need not coincide at finite path counts.
    pub cashflows: Vec<ExpectedCashflow>,
}

/// Path-averaged cashflow expected on one payment date.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExpectedCashflow {
    /// Payment date.
    pub date: Date,
    /// Payment currency (the script's local currency when the payment does
    /// not name one).
    pub currency: Currency,
    /// Path-averaged undiscounted amount in the payment currency.
    pub amount: f64,
    /// Path-averaged discounted value in the program's reporting currency.
    /// An unbound program reports in its local currency.
    pub present_value: f64,
}

struct ScriptChunkResult {
    values: HashMap<String, f64>,
    sensitivities: Vec<(String, f64)>,
    cashflows: Vec<ExpectedCashflow>,
}

/// Adds one path-weighted cashflow into `sink`, merging on date and currency.
fn merge_cashflow(sink: &mut Vec<ExpectedCashflow>, cashflow: ExpectedCashflow) {
    if let Some(entry) = sink
        .iter_mut()
        .find(|entry| entry.date == cashflow.date && entry.currency == cashflow.currency)
    {
        entry.amount += cashflow.amount;
        entry.present_value += cashflow.present_value;
    } else {
        sink.push(cashflow);
    }
}

/// Accumulates evaluator-captured payments into `sink` with weight `weight`.
fn accumulate_cashflows(
    sink: &mut Vec<ExpectedCashflow>,
    captured: &[CapturedCashflow],
    local_currency: Currency,
    weight: f64,
) {
    for (date, currency, amount, present_value) in captured {
        merge_cashflow(
            sink,
            ExpectedCashflow {
                date: *date,
                currency: currency.unwrap_or(local_currency),
                amount: amount.value() * weight,
                present_value: present_value.value() * weight,
            },
        );
    }
}

impl ScriptEngine {
    /// Indexes an event stream and compiles its market-data requests.
    ///
    /// # Errors
    /// Returns an error for an empty stream, an event before the reference
    /// date, decreasing event dates, or a financial expression that cannot
    /// be indexed. Events on the same date are permitted.
    pub fn new(
        mut event_stream: EventStream,
        reference_date: Date,
        local_currency: Currency,
        local_discount_index: MarketIndex,
    ) -> Result<Self> {
        let event_dates = event_stream.event_dates();
        if event_dates.is_empty() {
            return Err(QSError::InvalidValueErr(
                "a script must contain at least one event".to_string(),
            ));
        }
        if event_dates.iter().any(|date| *date < reference_date) {
            return Err(QSError::InvalidValueErr(
                "scripted event dates cannot precede the reference date".to_string(),
            ));
        }
        if event_dates.windows(2).any(|dates| dates[0] > dates[1]) {
            return Err(QSError::InvalidValueErr(
                "scripted events must be ordered by date".to_string(),
            ));
        }

        let indexer = VarIndexer::new()
            .with_local_currency(local_currency)
            .with_local_market_index(local_discount_index.clone());
        indexer.visit_events(&mut event_stream)?;
        let requests = indexer.get_request();
        let (model_requests, model_request_dates, response_maps) =
            flatten_requests(&requests, &event_dates, &local_discount_index);
        let n_variables = indexer.get_variables_size();

        let condition_transform = IfConditionTransform::new();
        for event in event_stream.mut_events() {
            condition_transform.visit(event.mut_expr());
        }

        let if_processor = IfProcessor::new();
        if_processor.visit_events(&mut event_stream)?;
        let max_nested_ifs = if_processor.max_nested_ifs();

        let domain_processor = DomainProcessor::new(n_variables);
        for event in event_stream.mut_events() {
            domain_processor.visit(event.mut_expr())?;
        }

        Ok(Self {
            native_code: Mutex::new(None),
            event_stream,
            reference_date,
            local_currency,
            local_discount_index,
            requests,
            model_requests,
            model_request_dates,
            response_maps,
            variable_indexes: indexer.get_variable_indexes(),
            n_variables,
            max_nested_ifs,
        })
    }

    /// Returns the indexed event stream.
    #[must_use]
    pub const fn event_stream(&self) -> &EventStream {
        &self.event_stream
    }

    /// Returns the per-event scripting requests.
    #[must_use]
    pub fn requests(&self) -> &[SimulationDataRequest] {
        &self.requests
    }

    /// Returns the flattened requests consumed by a market model.
    #[must_use]
    pub fn model_requests(&self) -> &[SimulationRequest] {
        &self.model_requests
    }

    /// Returns the default discount index named in the script terms.
    #[must_use]
    pub const fn discount_index(&self) -> &MarketIndex {
        &self.local_discount_index
    }

    /// Binds indexed event requests to payment curves and reporting-currency FX.
    /// The event program and variable slots retain their contractual meaning.
    pub fn with_payment_requests(
        &self,
        requests: Vec<SimulationDataRequest>,
        numeraire_index: MarketIndex,
    ) -> Result<Self> {
        if requests.len() != self.event_stream.events().len() {
            return Err(QSError::InvalidValueErr(
                "Payment requests must cover all script events".into(),
            ));
        }
        let (model_requests, model_request_dates, response_maps) = flatten_requests(
            &requests,
            &self.event_stream.event_dates(),
            &numeraire_index,
        );
        Ok(Self {
            native_code: Mutex::default(),
            event_stream: self.event_stream.clone(),
            reference_date: self.reference_date,
            local_currency: self.local_currency,
            local_discount_index: numeraire_index,
            requests,
            model_requests,
            model_request_dates,
            response_maps,
            variable_indexes: self.variable_indexes.clone(),
            n_variables: self.n_variables,
            max_nested_ifs: self.max_nested_ifs,
        })
    }

    /// Returns the script reference date.
    #[must_use]
    pub const fn reference_date(&self) -> Date {
        self.reference_date
    }

    /// Returns the last event or requested cashflow date.
    #[must_use]
    pub fn maturity(&self) -> Date {
        let event_dates = self.event_stream.event_dates();
        let request_dates = self.requests.iter().flat_map(|request| {
            request
                .dfs()
                .iter()
                .map(DiscountRequest::date)
                .chain(request.fwds().iter().flat_map(|forward| {
                    [
                        forward.fixing_date(),
                        forward.start_date().unwrap_or(forward.fixing_date()),
                        forward.end_date().unwrap_or(forward.fixing_date()),
                    ]
                }))
                .chain(request.fxs().iter().filter_map(|fx| fx.date()))
                .chain(request.spots().iter().map(|spot| spot.date()))
        });
        event_dates
            .into_iter()
            .chain(request_dates)
            .max()
            .unwrap_or(self.reference_date)
    }

    /// Returns whether the compiled script defines `name`.
    #[must_use]
    pub fn has_variable(&self, name: &str) -> bool {
        self.variable_indexes.contains_key(name)
    }

    /// Returns the local reporting currency.
    #[must_use]
    pub const fn local_currency(&self) -> Currency {
        self.local_currency
    }

    /// Generates and evaluates every path exposed by `model`, one path at a
    /// time, and returns the path-averaged value of every numeric script
    /// variable.
    ///
    /// The transient IR footprint is bounded by one path and the shared model
    /// prefix. Each path uses native differentiation through the full prefix;
    /// input gradients accumulate across paths before transient IR is discarded.
    /// Callers read the resulting labelled inputs without another backward pass.
    ///
    /// # Errors
    /// Returns an error when `result_variable` is not defined by the script,
    /// path generation, response extraction or evaluation fails, or derivative
    /// propagation fails, or the model supplies zero paths.
    pub fn evaluate(
        &self,
        model: &mut dyn MarketModel<Recorded>,
        result_variable: Option<&str>,
    ) -> Result<HashMap<String, f64>> {
        self.evaluate_with_cashflows(model, result_variable)
            .map(|(values, _)| values)
    }

    /// Returns variable estimates and unadjusted expected payments ordered by date.
    ///
    /// Payments are merged by date and currency. Their discounted sum is a
    /// separate estimator from a control-adjusted selected result; exact
    /// finite-sample equality is not guaranteed.
    ///
    /// # Errors
    /// Returns an error under the same conditions as
    /// [`evaluate`](Self::evaluate).
    pub fn evaluate_with_cashflows(
        &self,
        model: &mut dyn MarketModel<Recorded>,
        result_variable: Option<&str>,
    ) -> Result<(HashMap<String, f64>, Vec<ExpectedCashflow>)> {
        if let Some(name) = result_variable {
            if !self.variable_indexes.contains_key(name) {
                return Err(QSError::NotFoundErr(format!(
                    "result variable '{name}' is not defined by the script"
                )));
            }
        }
        let n_paths = model.n_paths();
        if n_paths == 0 {
            return Err(QSError::InvalidValueErr(
                "market model exposes no paths".to_string(),
            ));
        }
        model.set_evaluation_dates(self.event_stream.event_dates());
        model.set_requests(self.model_requests.clone());
        model.set_request_dates(self.model_request_dates.clone());
        let compact_responses = model.uses_compact_dated_requests();
        let numeraires = self.event_numeraires(model)?;
        let n_scenarios = n_paths as f64;

        // Estimate two martingale-control coefficients on a small pilot set:
        // discounted zero-coupon bonds and discounted forward payoffs. The
        // main pass then has the same path count and AAD behavior as before,
        // while its noisy linear rate component is anchored to curve-exact
        // expectations. Treating the fitted coefficients as constants keeps
        // the estimator stable and avoids differentiating the regression.
        let control_expectations = self.control_expectations(model)?;
        let use_controls = self.uses_controls(result_variable, n_paths);

        let mut averages: HashMap<String, f64> = HashMap::new();
        let mut cashflows: Vec<ExpectedCashflow> = Vec::new();
        Recording::checkpoint();
        let _mark = ScriptRecordingCheckpoint;
        let control_betas = if use_controls {
            let pilot_paths = n_paths.min(64);
            let mut pilot = Vec::with_capacity(pilot_paths);
            for pilot_offset in 0..pilot_paths {
                // Keep coefficient fitting disjoint from the reported path
                // set, avoiding the small in-sample control-variate bias.
                let path_index = n_paths + pilot_offset;
                Recording::restart();
                let path = model.generate_path(path_index).map_err(|error| {
                    error.context(format!("generating script pilot path {path_index}"))
                })?;
                let scenario = self.scenario_from_path(&path, &numeraires, compact_responses)?;
                let values = self.evaluate_path(&scenario)?;
                let result = result_variable
                    .and_then(|name| values.get(name))
                    .and_then(|value| match value {
                        Value::Number(number) => Some(number.value()),
                        _ => None,
                    })
                    .ok_or_else(|| {
                        QSError::EvaluationErr(
                            "result variable did not produce a numeric pilot value".to_string(),
                        )
                    })?;
                let controls = self.path_controls(&path, &numeraires, compact_responses)?;
                pilot.push([result, controls[0].value(), controls[1].value()]);
            }
            estimate_control_betas(&pilot)
        } else {
            [0.0; 2]
        };
        let paths_result = (0..n_paths).try_for_each(|path_index| -> Result<()> {
            Recording::restart();
            let path = model
                .generate_path(path_index)
                .map_err(|error| error.context(format!("generating script path {path_index}")))?;
            let scenario = self.scenario_from_path(&path, &numeraires, compact_responses)?;
            let (values, captured) = self.evaluate_path_collecting(&scenario)?;
            accumulate_cashflows(
                &mut cashflows,
                &captured,
                self.local_currency,
                1.0 / n_scenarios,
            );
            let adjusted_result: Option<Recorded> = if use_controls {
                let controls = self.path_controls(&path, &numeraires, compact_responses)?;
                result_variable
                    .and_then(|name| values.get(name))
                    .and_then(|value| {
                        if let Value::Number(number) = value {
                            Some(
                                *number
                                    - (controls[0] - control_expectations[0]) * control_betas[0]
                                    - (controls[1] - control_expectations[1]) * control_betas[1],
                            )
                        } else {
                            None
                        }
                    })
            } else {
                None
            };
            for (name, value) in &values {
                if let Value::Number(number) = value {
                    let path_value = if result_variable == Some(name.as_str()) {
                        adjusted_result.unwrap_or(*number)
                    } else {
                        *number
                    };
                    *averages.entry(name.clone()).or_insert(0.0) +=
                        path_value.value() / n_scenarios;
                }
            }
            if let Some(number) = adjusted_result.or_else(|| {
                result_variable
                    .and_then(|name| values.get(name))
                    .and_then(|value| match value {
                        Value::Number(number) => Some(*number),
                        _ => None,
                    })
            }) {
                let contribution: Recorded = number / n_scenarios;
                if contribution.is_recorded() {
                    contribution.differentiate_accumulating()?;
                }
            }
            Ok(())
        });
        // Propagate whatever was accumulated and restore the mark even when a
        // path failed, so the caller's compiler capture stays usable.
        Recording::release_checkpoint();
        paths_result?;
        cashflows.sort_by_key(|cashflow| cashflow.date);
        Ok((averages, cashflows))
    }

    /// Evaluates Monte Carlo paths in parallel with compiled model/path arithmetic or one compiler capture per
    /// Rayon worker.
    ///
    /// The setup rebuilds the model on every worker so no [`Recorded`] node is
    /// shared across compiler captures. Paths are divided into contiguous,
    /// deterministic ranges, and worker values and adjoints are summed after
    /// all ranges complete. The normalization always uses the total path
    /// count, so results do not depend on the number of Rayon workers.
    ///
    /// # Errors
    /// Returns an error when the result variable is absent, setup/model path
    /// counts disagree, model construction fails, a path cannot be evaluated,
    /// or derivative propagation fails.
    pub fn evaluate_parallel<S: ScriptModelSetup>(
        &self,
        setup: &S,
        result_variable: Option<&str>,
    ) -> Result<ParallelScriptEvaluation> {
        self.evaluate_parallel_output(setup, result_variable, None, self.reference_date)
    }

    /// Evaluates dated payments and optionally differentiates the PV of payments
    /// strictly after the supplied valuation date.
    ///
    /// # Errors
    /// Propagates unsupported historical events, model or script errors.
    pub fn evaluate_payments<S: ScriptModelSetup>(
        &self,
        setup: &S,
        date: Date,
        risk: bool,
    ) -> Result<ParallelScriptEvaluation> {
        self.validate_market_date(date)?;
        self.evaluate_parallel_output(setup, None, risk.then_some(date), date)
    }

    /// Checks whether a fresh simulation can evaluate this program from the market date.
    ///
    /// # Errors
    /// An earlier event or market observation requires realized script state.
    pub fn validate_market_date(&self, date: Date) -> Result<()> {
        let past_event = self
            .event_stream
            .events()
            .first()
            .is_some_and(|event| event.event_date() < date);
        let past_observation = self.requests.iter().any(|request| {
            request.fwds().iter().any(|rate| rate.fixing_date() < date)
                || request.spots().iter().any(|spot| spot.date() < date)
                || request
                    .fxs()
                    .iter()
                    .any(|fx| fx.date().is_some_and(|observation| observation < date))
        });
        if past_event || past_observation {
            return Err(QSError::NotImplementedErr(format!(
                "Script events or observations before {date} require realized state"
            )));
        }
        Ok(())
    }

    fn evaluate_parallel_output<S: ScriptModelSetup>(
        &self,
        setup: &S,
        result_variable: Option<&str>,
        payment_risk_after: Option<Date>,
        date: Date,
    ) -> Result<ParallelScriptEvaluation> {
        if let Some(name) = result_variable {
            if !self.variable_indexes.contains_key(name) {
                return Err(QSError::NotFoundErr(format!(
                    "result variable '{name}' is not defined by the script"
                )));
            }
        }
        let n_paths = setup.n_paths();
        if n_paths == 0 {
            return Err(QSError::InvalidValueErr(
                "market model exposes no paths".to_string(),
            ));
        }
        let use_controls = self.uses_controls(result_variable, n_paths);
        let control_betas = if use_controls {
            self.fit_parallel_control_betas(setup, result_variable, n_paths)?
        } else {
            [0.0; 2]
        };

        if let Some(execution) = self.prepare_native(
            setup,
            result_variable,
            payment_risk_after,
            date,
            use_controls,
            control_betas,
        )? {
            return execution.run();
        }

        let n_workers = rayon::current_num_threads().min(n_paths);
        let chunk_size = n_paths.div_ceil(n_workers);
        let chunks: Vec<Range<usize>> = (0..n_workers)
            .map(|worker| {
                let start = worker * chunk_size;
                start..(start + chunk_size).min(n_paths)
            })
            .filter(|range| !range.is_empty())
            .collect();

        let chunk_results: Vec<ScriptChunkResult> = chunks
            .into_par_iter()
            .map(|range| -> Result<ScriptChunkResult> {
                let _scope = RecordingScope::new();
                Recording::start();
                let result = setup.with_model(&mut |model, leaves| {
                    self.configure_model(model, n_paths)?;
                    let numeraires = self.event_numeraires_on(model, date)?;
                    let control_expectations = if use_controls {
                        self.control_expectations(model)?
                    } else {
                        [Recorded::zero(); 2]
                    };
                    Recording::checkpoint();
                    let (values, cashflows) = self.evaluate_path_range(
                        model,
                        result_variable,
                        payment_risk_after,
                        range.clone(),
                        n_paths,
                        &numeraires,
                        use_controls,
                        control_expectations,
                        control_betas,
                    )?;
                    let sensitivities = if result_variable.is_some() || payment_risk_after.is_some()
                    {
                        leaves
                            .iter()
                            .map(|(label, leaf)| Ok((label.clone(), leaf.derivative()?.value())))
                            .collect::<Result<_>>()?
                    } else {
                        Vec::new()
                    };
                    Ok(ScriptChunkResult {
                        values,
                        sensitivities,
                        cashflows,
                    })
                });
                Recording::stop();
                result
            })
            .collect::<Result<Vec<_>>>()?;

        let mut values = HashMap::new();
        let mut sensitivity_map = HashMap::new();
        let mut cashflows: Vec<ExpectedCashflow> = Vec::new();
        for chunk in chunk_results {
            for (name, value) in chunk.values {
                *values.entry(name).or_insert(0.0) += value;
            }
            for (label, sensitivity) in chunk.sensitivities {
                *sensitivity_map.entry(label).or_insert(0.0) += sensitivity;
            }
            for cashflow in chunk.cashflows {
                merge_cashflow(&mut cashflows, cashflow);
            }
        }
        cashflows.sort_by_key(|cashflow| cashflow.date);
        let mut sensitivities: Vec<_> = sensitivity_map.into_iter().collect();
        sensitivities.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(ParallelScriptEvaluation {
            values,
            sensitivities,
            cashflows,
        })
    }

    /// Records shared model and script arithmetic behind the existing parallel API.
    #[allow(clippy::too_many_lines)] // Keep native inputs, outputs and risk coordinates together.
    fn prepare_native<S: ScriptModelSetup>(
        &self,
        setup: &S,
        result_variable: Option<&str>,
        payment_risk_after: Option<Date>,
        date: Date,
        use_controls: bool,
        control_betas: [f64; 2],
    ) -> Result<Option<ScriptExecution>> {
        if self.max_nested_ifs != 0 {
            return Ok(None);
        }
        let _scope = RecordingScope::new();
        Recording::start();
        setup.with_model(&mut |model, leaves| {
            self.configure_model(model, setup.n_paths())?;
            let Some(market) = model.compiled_path_plan()? else {
                return Ok(None);
            };
            let market_count = market.parameters().len();
            let mut coefficients = market.parameters().to_vec();
            let numeraires = self.event_numeraires_on(model, date)?;
            coefficients.extend_from_slice(&numeraires);
            let numeraire_end = coefficients.len();
            if use_controls {
                coefficients.extend(self.control_expectations(model)?);
            }
            let risk_inputs: Vec<_> = leaves.iter().map(|(_, value)| *value).collect();
            let jacobian = if result_variable.is_some() || payment_risk_after.is_some() {
                Recorded::jacobian(&risk_inputs, &coefficients)?
            } else {
                Vec::new()
            };
            let values: Vec<_> = coefficients.iter().map(Recorded::value).collect();
            let numerical_market = market.map_parameters(|value| value.value());
            let mut samples = values.clone();
            samples.resize(values.len() + market.draw_count(), 0.0);
            numerical_market.fill_draws(
                0,
                &mut samples[values.len()..],
                &mut vec![0.0; numerical_market.factor_count()],
            )?;
            let mut variables = Vec::new();
            let mut flows = Vec::new();
            let previous = self
                .native_code
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let program = CompiledProgram::trace_reusing(
                &samples,
                if result_variable.is_some() || payment_risk_after.is_some() {
                    values.len()
                } else {
                    0
                },
                previous.as_ref(),
                |inputs| -> Result<_> {
                    let path = numerical_market
                        .replay(&inputs[..market_count], &inputs[values.len()..])?;
                    let numeraires = &inputs[market_count..numeraire_end];
                    let scenario = self.scenario_from_path(
                        &path,
                        numeraires,
                        model.uses_compact_dated_requests(),
                    )?;
                    let evaluator = SingleScenarioEvaluator::new()
                        .with_variables(self.n_variables)
                        .with_simulation_path(&scenario)
                        .with_cashflow_capture();
                    let mut numeric: Vec<_> = evaluator
                        .visit_events(&self.event_stream, &self.variable_indexes)?
                        .into_iter()
                        .filter_map(|(name, value)| match value {
                            Value::Number(value) => Some((name, value)),
                            _ => None,
                        })
                        .collect();
                    numeric.sort_by(|a, b| a.0.cmp(&b.0));
                    if use_controls {
                        let controls = self.path_controls(
                            &path,
                            numeraires,
                            model.uses_compact_dated_requests(),
                        )?;
                        for (name, value) in &mut numeric {
                            if result_variable == Some(name.as_str()) {
                                *value = *value
                                    - (controls[0] - inputs[numeraire_end]) * control_betas[0]
                                    - (controls[1] - inputs[numeraire_end + 1]) * control_betas[1];
                            }
                        }
                    }
                    let mut root = result_variable
                        .and_then(|name| {
                            numeric
                                .iter()
                                .find(|(variable, _)| variable == name)
                                .map(|(_, value)| *value)
                        })
                        .unwrap_or_else(Recorded::zero);
                    variables = numeric.iter().map(|(name, _)| name.clone()).collect();
                    let mut outputs: Vec<_> = numeric.into_iter().map(|(_, value)| value).collect();
                    for (date, currency, amount, present_value) in evaluator.captured_cashflows() {
                        if payment_risk_after.is_some_and(|cutoff| date > cutoff) {
                            root += present_value;
                        }
                        flows.push((date, currency.unwrap_or(self.local_currency)));
                        outputs.extend([amount, present_value]);
                    }
                    Ok((root, outputs))
                },
            );
            let program = match program {
                Ok(program) => program,
                Err(QSError::DynamicControlFlow) => return Ok(None),
                Err(error) => return Err(error.context("native script capture")),
            };
            *self
                .native_code
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(program.clone());
            let layout = ScriptLayout::new(
                leaves.iter().map(|(label, _)| label.clone()).collect(),
                variables,
                flows,
                setup.n_paths(),
            );
            Ok(Some(ScriptExecution::new(
                program,
                numerical_market,
                values,
                jacobian,
                layout,
            )))
        })
    }

    /// Checks whether the requested output and path count support control-variate estimation.
    fn uses_controls(&self, result_variable: Option<&str>, n_paths: usize) -> bool {
        result_variable.is_some()
            && n_paths >= 16
            && self
                .response_maps
                .iter()
                .any(|mapping| mapping.discounts.len + mapping.forwards.len > 0)
    }

    /// Checks the declared path count and installs the script event dates and market requests.
    fn configure_model(&self, model: &mut dyn MarketModel<Recorded>, n_paths: usize) -> Result<()> {
        if model.n_paths() != n_paths {
            return Err(QSError::InvalidValueErr(format!(
                "model exposes {} paths but setup declares {n_paths}",
                model.n_paths()
            )));
        }
        model.set_evaluation_dates(self.event_stream.event_dates());
        model.set_requests(self.model_requests.clone());
        model.set_request_dates(self.model_request_dates.clone());
        Ok(())
    }

    /// Fits control-variate weights from the parallel simulation paths.
    fn fit_parallel_control_betas<S: ScriptModelSetup>(
        &self,
        setup: &S,
        result_variable: Option<&str>,
        n_paths: usize,
    ) -> Result<[f64; 2]> {
        Recording::clear();
        Recording::start();
        let result = setup.with_model(&mut |model, _| {
            self.configure_model(model, n_paths)?;
            let numeraires = self.event_numeraires(model)?;
            let compact_responses = model.uses_compact_dated_requests();
            Recording::checkpoint();
            let pilot_paths = n_paths.min(64);
            let mut pilot = Vec::with_capacity(pilot_paths);
            for pilot_offset in 0..pilot_paths {
                let path_index = n_paths + pilot_offset;
                Recording::restart();
                let path = model.generate_path(path_index).map_err(|error| {
                    error.context(format!("generating script pilot path {path_index}"))
                })?;
                let scenario = self.scenario_from_path(&path, &numeraires, compact_responses)?;
                let values = self.evaluate_path(&scenario)?;
                let result = result_variable
                    .and_then(|name| values.get(name))
                    .and_then(|value| match value {
                        Value::Number(number) => Some(number.value()),
                        _ => None,
                    })
                    .ok_or_else(|| {
                        QSError::EvaluationErr(
                            "result variable did not produce a numeric pilot value".to_string(),
                        )
                    })?;
                let controls = self.path_controls(&path, &numeraires, compact_responses)?;
                pilot.push([result, controls[0].value(), controls[1].value()]);
            }
            Ok(estimate_control_betas(&pilot))
        });
        Recording::release_checkpoint();
        Recording::stop();
        result
    }

    /// Evaluates a range of paths and accumulates averaged variables and expected payments.
    #[allow(clippy::too_many_arguments)]
    fn evaluate_path_range(
        &self,
        model: &dyn MarketModel<Recorded>,
        result_variable: Option<&str>,
        payment_risk_after: Option<Date>,
        path_range: Range<usize>,
        n_paths: usize,
        numeraires: &[Recorded],
        use_controls: bool,
        control_expectations: [Recorded; 2],
        control_betas: [f64; 2],
    ) -> Result<(HashMap<String, f64>, Vec<ExpectedCashflow>)> {
        let compact_responses = model.uses_compact_dated_requests();
        let n_scenarios = n_paths as f64;
        let mut averages = HashMap::new();
        let mut cashflows: Vec<ExpectedCashflow> = Vec::new();
        let paths_result = path_range
            .into_iter()
            .try_for_each(|path_index| -> Result<()> {
                Recording::restart();
                let path = model.generate_path(path_index).map_err(|error| {
                    error.context(format!("generating script path {path_index}"))
                })?;
                let scenario = self.scenario_from_path(&path, numeraires, compact_responses)?;
                let (values, captured) = self.evaluate_path_collecting(&scenario)?;
                accumulate_cashflows(
                    &mut cashflows,
                    &captured,
                    self.local_currency,
                    1.0 / n_scenarios,
                );
                let payment_pv = payment_risk_after.map(|date| {
                    captured
                        .iter()
                        .filter(|payment| payment.0 > date)
                        .fold(Recorded::zero(), |pv, payment| pv + payment.3)
                });
                let adjusted_result = if use_controls {
                    let controls = self.path_controls(&path, numeraires, compact_responses)?;
                    result_variable
                        .and_then(|name| values.get(name))
                        .and_then(|value| {
                            if let Value::Number(number) = value {
                                Some(
                                    *number
                                        - (controls[0] - control_expectations[0])
                                            * control_betas[0]
                                        - (controls[1] - control_expectations[1])
                                            * control_betas[1],
                                )
                            } else {
                                None
                            }
                        })
                } else {
                    None
                };
                for (name, value) in &values {
                    if let Value::Number(number) = value {
                        let path_value = if result_variable == Some(name.as_str()) {
                            adjusted_result.unwrap_or(*number)
                        } else {
                            *number
                        };
                        *averages.entry(name.clone()).or_insert(0.0) +=
                            path_value.value() / n_scenarios;
                    }
                }
                if let Some(number) = payment_pv.or(adjusted_result).or_else(|| {
                    result_variable.and_then(|name| values.get(name)).and_then(
                        |value| match value {
                            Value::Number(number) => Some(*number),
                            _ => None,
                        },
                    )
                }) {
                    let contribution: Recorded = number / n_scenarios;
                    if contribution.is_recorded() {
                        contribution.differentiate_accumulating()?;
                    }
                }
                Ok(())
            });
        Recording::release_checkpoint();
        Recording::release_checkpoint();
        paths_result?;
        Ok((averages, cashflows))
    }

    /// Executes the script with the evaluator suited to its conditional nesting depth.
    fn evaluate_path(&self, scenario: &SimulationPath) -> Result<HashMap<String, Value>> {
        if self.max_nested_ifs == 0 {
            SingleScenarioEvaluator::new()
                .with_variables(self.n_variables)
                .with_simulation_path(scenario)
                .visit_events(&self.event_stream, &self.variable_indexes)
        } else {
            FuzzyEvaluator::new(self.n_variables, self.max_nested_ifs)
                .with_simulation_path(scenario)
                .visit_events(&self.event_stream, &self.variable_indexes)
        }
    }

    /// Returns script variables and recorded payments from a single path.
    fn evaluate_path_collecting(
        &self,
        scenario: &SimulationPath,
    ) -> Result<(HashMap<String, Value>, Vec<CapturedCashflow>)> {
        if self.max_nested_ifs == 0 {
            let evaluator = SingleScenarioEvaluator::new()
                .with_variables(self.n_variables)
                .with_simulation_path(scenario)
                .with_cashflow_capture();
            let values = evaluator.visit_events(&self.event_stream, &self.variable_indexes)?;
            Ok((values, evaluator.captured_cashflows()))
        } else {
            let evaluator = FuzzyEvaluator::new(self.n_variables, self.max_nested_ifs)
                .with_simulation_path(scenario)
                .with_cashflow_capture();
            let values = evaluator.visit_events(&self.event_stream, &self.variable_indexes)?;
            Ok((values, evaluator.captured_cashflows()))
        }
    }

    /// Computes the model expectations of discount and forward control variables.
    fn control_expectations(&self, model: &dyn MarketModel<Recorded>) -> Result<[Recorded; 2]> {
        let mut bonds = Recorded::zero();
        let mut forwards = Recorded::zero();
        for request in &self.requests {
            for discount in request.dfs() {
                bonds += model.resolve_discount_request(self.reference_date, discount)?;
            }
            for forward in request.fwds() {
                let forward_value =
                    model.resolve_forward_rate_request(self.reference_date, forward)?;
                let payment_date = forward.end_date().unwrap_or_else(|| forward.fixing_date());
                let discount = model.resolve_discount_request(
                    self.reference_date,
                    &DiscountRequest::new(self.local_discount_index.clone(), payment_date),
                )?;
                forwards += forward_value * discount;
            }
        }
        Ok([bonds, forwards])
    }

    /// Extracts discount and forward control variables from one simulated path.
    fn path_controls(
        &self,
        path: &PathScenario<Recorded>,
        numeraires: &[Recorded],
        compact_responses: bool,
    ) -> Result<[Recorded; 2]> {
        let mut bonds = Recorded::zero();
        let mut forwards = Recorded::zero();
        for (event_index, ((responses, mapping), fallback_numeraire)) in path
            .iter()
            .zip(&self.response_maps)
            .zip(numeraires)
            .enumerate()
        {
            let mapping = mapping.for_layout(compact_responses);
            let numeraire = responses
                .iter()
                .find_map(|response| response.numeraire)
                .unwrap_or(*fallback_numeraire);
            for response_index in
                mapping.discounts.start..mapping.discounts.start + mapping.discounts.len
            {
                let discount = responses
                    .get(response_index)
                    .and_then(|response| response.discounts)
                    .ok_or_else(|| {
                        QSError::NotFoundErr(format!(
                            "missing bond control response {response_index} for event {event_index}"
                        ))
                    })?;
                bonds += discount / numeraire;
            }
            for offset in 0..mapping.forwards.len {
                let forward_index = mapping.forwards.start + offset;
                let discount_index = mapping.forward_discounts.start + offset;
                let forward = responses
                    .get(forward_index)
                    .and_then(|response| response.forward_rates)
                    .ok_or_else(|| {
                        QSError::NotFoundErr(format!(
                            "missing forward control response {forward_index} for event {event_index}"
                        ))
                    })?;
                let discount = responses
                    .get(discount_index)
                    .and_then(|response| response.discounts)
                    .ok_or_else(|| {
                        QSError::NotFoundErr(format!(
                            "missing forward discount response {discount_index} for event {event_index}"
                        ))
                    })?;
                forwards += forward * discount / numeraire;
            }
        }
        Ok([bonds, forwards])
    }

    /// Generates scripting scenarios without evaluating the event stream.
    ///
    /// # Errors
    /// Returns an error if the model cannot produce a path or a requested
    /// response is absent.
    pub fn generate_scenarios(
        &self,
        model: &mut dyn MarketModel<Recorded>,
    ) -> Result<Vec<SimulationPath>> {
        if model.n_paths() == 0 {
            return Err(QSError::InvalidValueErr(
                "market model exposes no paths".to_string(),
            ));
        }
        model.set_evaluation_dates(self.event_stream.event_dates());
        model.set_requests(self.model_requests.clone());
        model.set_request_dates(self.model_request_dates.clone());
        let compact_responses = model.uses_compact_dated_requests();

        let numeraires = self.event_numeraires(model)?;
        (0..model.n_paths())
            .map(|path_index| {
                let path = model.generate_path(path_index).map_err(|error| {
                    error.context(format!("generating script path {path_index}"))
                })?;
                self.scenario_from_path(&path, &numeraires, compact_responses)
            })
            .collect()
    }

    /// Evaluates one indexed payment from a contingent claim's response block.
    pub fn evaluate_payment(
        &self,
        payment_id: usize,
        valuation_date: Date,
        responses: &[SimulationResponse<Recorded>],
    ) -> Result<Recorded> {
        let scenario = self.scenario_from_responses(responses)?;
        if self.max_nested_ifs == 0 {
            let evaluator = SingleScenarioEvaluator::new()
                .with_variables(self.n_variables)
                .with_simulation_path(&scenario)
                .with_valuation_date(valuation_date)
                .with_payment_capture(payment_id);
            evaluator.visit_events(&self.event_stream, &self.variable_indexes)?;
            Ok(evaluator
                .captured_payment_value()
                .unwrap_or_else(Recorded::zero))
        } else {
            let evaluator = FuzzyEvaluator::new(self.n_variables, self.max_nested_ifs)
                .with_simulation_path(&scenario)
                .with_valuation_date(valuation_date)
                .with_payment_capture(payment_id);
            evaluator.visit_events(&self.event_stream, &self.variable_indexes)?;
            Ok(evaluator
                .captured_payment_value()
                .unwrap_or_else(Recorded::zero))
        }
    }

    /// Resolves event numeraires, using one where a numeraire is not required.
    fn event_numeraires(&self, model: &dyn MarketModel<Recorded>) -> Result<Vec<Recorded>> {
        self.event_numeraires_on(model, self.reference_date)
    }

    fn event_numeraires_on(
        &self,
        model: &dyn MarketModel<Recorded>,
        date: Date,
    ) -> Result<Vec<Recorded>> {
        self.event_stream
            .event_dates()
            .into_iter()
            .zip(&self.requests)
            .map(|(event_date, request)| {
                if !request.requires_numeraire() || event_date <= date {
                    return Ok(Recorded::one());
                }
                let request = DiscountRequest::new(self.local_discount_index.clone(), event_date);
                let discount = model
                    .resolve_discount_request(date, &request)
                    .map_err(|error| {
                        error.context(format!(
                            "resolving numeraire for script event dated {event_date}"
                        ))
                    })?;
                Ok(Recorded::one() / discount)
            })
            .collect()
    }

    /// Maps a dated model path to the script event response layout.
    fn scenario_from_path(
        &self,
        path: &PathScenario<Recorded>,
        numeraires: &[Recorded],
        compact_responses: bool,
    ) -> Result<SimulationPath> {
        if path.len() != self.response_maps.len() {
            return Err(QSError::EvaluationErr(format!(
                "model returned {} dates for {} scripted events",
                path.len(),
                self.response_maps.len()
            )));
        }

        path.iter()
            .zip(self.response_maps.iter())
            .zip(numeraires.iter())
            .enumerate()
            .map(|(event_index, ((responses, mapping), numeraire))| {
                let mapping = mapping.for_layout(compact_responses);
                let path_numeraire = responses
                    .iter()
                    .find_map(|response| response.numeraire)
                    .unwrap_or(*numeraire);
                SimulationData::new(
                    path_numeraire,
                    collect_responses(
                        responses,
                        mapping.discounts,
                        event_index,
                        "discount",
                        |response| response.discounts,
                    )?,
                    collect_responses(
                        responses,
                        mapping.forwards,
                        event_index,
                        "forward",
                        |response| response.forward_rates,
                    )?,
                    collect_responses(responses, mapping.fx, event_index, "FX", |response| {
                        response.fx_rates
                    })?,
                    collect_responses(responses, mapping.spots, event_index, "spot", |response| {
                        response.spots
                    })?,
                )
                .with_reporting_fx(self.requests[event_index].reporting_fx_index())
            })
            .collect()
    }

    /// Maps flat model responses into the market data required by each script event.
    fn scenario_from_responses(
        &self,
        responses: &[SimulationResponse<Recorded>],
    ) -> Result<SimulationPath> {
        self.response_maps
            .iter()
            .enumerate()
            .map(|(event_index, mapping)| {
                Ok(SimulationData::new(
                    Recorded::one(),
                    collect_responses(
                        responses,
                        mapping.discounts,
                        event_index,
                        "discount",
                        |response| response.discounts,
                    )?,
                    collect_responses(
                        responses,
                        mapping.forwards,
                        event_index,
                        "forward",
                        |response| response.forward_rates,
                    )?,
                    collect_responses(responses, mapping.fx, event_index, "FX", |response| {
                        response.fx_rates
                    })?,
                    collect_responses(responses, mapping.spots, event_index, "spot", |response| {
                        response.spots
                    })?,
                ))
            })
            .collect()
    }
}

/// Flattens event requests while recording the response ranges needed to reconstruct events.
fn flatten_requests(
    requests: &[SimulationDataRequest],
    event_dates: &[Date],
    local_discount_index: &MarketIndex,
) -> (
    Vec<SimulationRequest>,
    Vec<Option<Date>>,
    Vec<EventResponseMap>,
) {
    let mut flattened = Vec::new();
    let mut request_dates = Vec::new();
    let mut maps = Vec::with_capacity(requests.len());

    for (request, event_date) in requests.iter().zip(event_dates) {
        let event_start = flattened.len();
        let discount_start = flattened.len();
        flattened.extend(
            request
                .dfs()
                .iter()
                .cloned()
                .map(|discount_request| SimulationRequest {
                    discount_request: Some(discount_request),
                    ..SimulationRequest::default()
                }),
        );

        let forward_start = flattened.len();
        flattened.extend(request.fwds().iter().cloned().map(|forward_rate_request| {
            SimulationRequest {
                forward_rate_request: Some(forward_rate_request),
                ..SimulationRequest::default()
            }
        }));

        // Hidden discount responses turn each simulated forward into a
        // discounted forward payoff. Its expectation is known from today's
        // curve, making it an effective martingale control variate for
        // scripted rate products without changing their public syntax.
        let forward_discount_start = flattened.len();
        flattened.extend(request.fwds().iter().map(|forward| SimulationRequest {
            discount_request: Some(DiscountRequest::new(
                local_discount_index.clone(),
                forward.end_date().unwrap_or_else(|| forward.fixing_date()),
            )),
            ..SimulationRequest::default()
        }));

        let fx_start = flattened.len();
        flattened.extend(
            request
                .fxs()
                .iter()
                .cloned()
                .map(|fx_request| SimulationRequest {
                    fx_request: Some(fx_request),
                    ..SimulationRequest::default()
                }),
        );

        let spot_start = flattened.len();
        flattened.extend(
            request
                .spots()
                .iter()
                .cloned()
                .map(|spot_request| SimulationRequest {
                    spot_request: Some(spot_request),
                    ..SimulationRequest::default()
                }),
        );

        maps.push(EventResponseMap {
            event_start,
            discounts: ResponseRange {
                start: discount_start,
                len: request.dfs().len(),
            },
            forwards: ResponseRange {
                start: forward_start,
                len: request.fwds().len(),
            },
            forward_discounts: ResponseRange {
                start: forward_discount_start,
                len: request.fwds().len(),
            },
            fx: ResponseRange {
                start: fx_start,
                len: request.fxs().len(),
            },
            spots: ResponseRange {
                start: spot_start,
                len: request.spots().len(),
            },
        });
        request_dates.resize(flattened.len(), Some(*event_date));
    }

    (flattened, request_dates, maps)
}

/// Extracts a required response range and reports any missing market response.
fn collect_responses(
    responses: &[SimulationResponse<Recorded>],
    range: ResponseRange,
    event_index: usize,
    kind: &str,
    select: impl Fn(&SimulationResponse<Recorded>) -> Option<Recorded>,
) -> Result<Vec<Recorded>> {
    (range.start..range.start + range.len)
        .map(|response_index| {
            responses
                .get(response_index)
                .and_then(&select)
                .ok_or_else(|| {
                    QSError::NotFoundErr(format!(
                        "missing {kind} response {response_index} for event {event_index}"
                    ))
                })
        })
        .collect()
}

/// Least-squares coefficients for two centered controls. Standardizing first
/// keeps the tiny bond/forward values numerically well conditioned next to
/// notionals that can be several orders of magnitude larger.
fn estimate_control_betas(samples: &[[f64; 3]]) -> [f64; 2] {
    if samples.len() < 2 {
        return [0.0; 2];
    }
    let count = samples.len() as f64;
    let means = samples.iter().fold([0.0; 3], |mut sums, sample| {
        for index in 0..3 {
            sums[index] += sample[index] / count;
        }
        sums
    });
    let mut moments = [0.0; 5];
    for sample in samples {
        let y = sample[0] - means[0];
        let x0 = sample[1] - means[1];
        let x1 = sample[2] - means[2];
        moments[0] += x0 * x0;
        moments[1] += x1 * x1;
        moments[2] += x0 * x1;
        moments[3] += x0 * y;
        moments[4] += x1 * y;
    }
    let sd0 = moments[0].sqrt();
    let sd1 = moments[1].sqrt();
    let active0 = sd0 > 1.0e-14;
    let active1 = sd1 > 1.0e-14;
    match (active0, active1) {
        (false, false) => [0.0; 2],
        (true, false) => [moments[3] / moments[0], 0.0],
        (false, true) => [0.0, moments[4] / moments[1]],
        (true, true) => {
            let correlation = (moments[2] / (sd0 * sd1)).clamp(-0.999_999, 0.999_999);
            let cov_y_z0 = moments[3] / sd0;
            let cov_y_z1 = moments[4] / sd1;
            // A small ridge protects scripts whose bond and forward controls
            // are almost collinear on the pilot paths.
            let determinant = 1.0 - correlation * correlation + 1.0e-6;
            let gamma0 = (cov_y_z0 - correlation * cov_y_z1) / determinant;
            let gamma1 = (cov_y_z1 - correlation * cov_y_z0) / determinant;
            [gamma0 / sd0, gamma1 / sd1]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::{
        ad::{scalar::Scalar, Recording},
        core::marketdatahandling::{
            forwardraterequest::ForwardRateRequest, fxrequest::FxRequest,
            pathdependentrequest::PathDependentRequest, spotrequest::SpotRequest,
        },
        math::interpolation::interpolator::Interpolator,
        models::lgm::{lgmcomponents::LgmRateModel, lgmmarketmodel::LgmMarketModel},
        rates::yieldtermstructure::discounttermstructure::DiscountTermStructure,
        scripting::nodes::event::CodedEvent,
        time::{daycounter::DayCounter, enums::TimeUnit},
    };

    #[test]
    fn live_payments_require_state_for_observations_before_the_market_date() -> Result<()> {
        let fixing = Date::new(2026, 1, 1);
        let event = Date::new(2026, 1, 15);
        let events = EventStream::try_from(vec![CodedEvent::new(
            event,
            r#"p = 0; p pays RateIndex("SOFR", "2026-01-01", "2026-02-01");"#.into(),
        )])?;
        let script = ScriptEngine::new(events, fixing, Currency::USD, MarketIndex::SOFR)?;
        script.validate_market_date(fixing)?;
        assert!(matches!(
            script.validate_market_date(event),
            Err(QSError::NotImplementedErr(_))
        ));
        Ok(())
    }

    struct FailingPathModel(usize);

    impl MarketModel<Recorded> for FailingPathModel {
        fn n_paths(&self) -> usize {
            self.0
        }

        /// Generates one independently indexed path with the configured market model.
        fn generate_path(&self, _index: usize) -> Result<PathScenario<Recorded>> {
            Err(QSError::SolverErr("covariance factorization failed".into()))
        }

        fn set_evaluation_dates(&mut self, _dates: Vec<Date>) {}
        fn set_requests(&mut self, _requests: Vec<SimulationRequest>) {}

        fn resolve_discount_request(
            &self,
            _date: Date,
            _request: &DiscountRequest,
        ) -> Result<Recorded> {
            Ok(Recorded::one())
        }
        fn resolve_forward_rate_request(
            &self,
            _date: Date,
            _request: &ForwardRateRequest,
        ) -> Result<Recorded> {
            Ok(Recorded::zero())
        }
        /// Resolves the requested currency observation for script evaluation.
        fn resolve_fx_request(&self, _date: Date, _request: &FxRequest) -> Result<Recorded> {
            Ok(Recorded::one())
        }
        /// Resolves the requested dated spot observation for script evaluation.
        fn resolve_spot_request(&self, _date: Date, _request: &SpotRequest) -> Result<Recorded> {
            Ok(Recorded::one())
        }
        fn resolve_path_dependent_request(
            &self,
            _date: Date,
            _request: &PathDependentRequest,
        ) -> Result<Recorded> {
            Ok(Recorded::zero())
        }
    }

    fn error_test_engine(source: &str) -> Result<ScriptEngine> {
        let date = Date::new(2025, 1, 1);
        let events = EventStream::try_from(vec![CodedEvent::new(date, source.into())])?;
        ScriptEngine::new(events, date, Currency::USD, MarketIndex::SOFR)
    }

    #[test]
    fn model_failure_retains_solver_category_and_path_context() -> Result<()> {
        let engine = error_test_engine("value = 1;")?;
        let mut model = FailingPathModel(16);
        let error = engine.generate_scenarios(&mut model).unwrap_err();
        assert!(matches!(error.root_cause(), QSError::SolverErr(_)));
        assert!(error.to_string().contains("generating script path 0"));
        assert!(error
            .to_string()
            .contains("covariance factorization failed"));
        let error = engine.evaluate(&mut model, Some("value")).unwrap_err();
        assert!(matches!(error.root_cause(), QSError::SolverErr(_)));
        assert!(error.to_string().contains("generating script path 0"));

        Recording::start();
        let _leaf = Recorded::new(1.0);
        let engine =
            error_test_engine("value = RateIndex(\"SOFR\", \"2025-01-01\", \"2026-01-01\");")?;
        let error = engine.evaluate(&mut model, Some("value")).unwrap_err();
        assert!(matches!(error.root_cause(), QSError::SolverErr(_)));
        assert!(error
            .to_string()
            .contains("generating script pilot path 16"));
        assert_eq!(Recording::state().1, 0);
        Recording::stop();
        Ok(())
    }

    #[test]
    fn missing_market_data_is_consistent_for_both_evaluators() -> Result<()> {
        for source in [
            "value = Spot(\"AAPL\");",
            "value = 1; if value > 0 { value = Spot(\"AAPL\"); }",
        ] {
            let engine = error_test_engine(source)?;
            let error = engine
                .evaluate_path(&vec![SimulationData::default()])
                .unwrap_err();
            assert!(matches!(error.root_cause(), QSError::NotFoundErr(_)));
            assert!(error.to_string().contains("spot at index 0"));
            assert!(error
                .to_string()
                .contains("evaluating script event 0 dated 2025-01-01"));
            assert!(error.to_string().contains("0 spot observations"));

            let error = engine.evaluate_path(&vec![]).unwrap_err();
            assert!(matches!(error.root_cause(), QSError::NotFoundErr(_)));
            assert!(error
                .to_string()
                .contains("simulation path contains 0 events"));
        }
        Ok(())
    }

    #[test]
    fn unknown_result_and_missing_response_use_not_found() -> Result<()> {
        let engine = error_test_engine("value = Spot(\"AAPL\");")?;
        let mut model = FailingPathModel(16);
        let error = engine.evaluate(&mut model, Some("unknown")).unwrap_err();
        assert!(matches!(error.root_cause(), QSError::NotFoundErr(_)));
        assert!(error.to_string().contains("result variable 'unknown'"));
        let error = engine
            .evaluate(&mut FailingPathModel(0), Some("value"))
            .unwrap_err();
        assert!(matches!(error.root_cause(), QSError::InvalidValueErr(_)));
        assert!(error.to_string().contains("market model exposes no paths"));
        let error = engine
            .scenario_from_path(&vec![vec![]], &[Recorded::one()], false)
            .unwrap_err();
        assert!(matches!(error.root_cause(), QSError::NotFoundErr(_)));
        assert!(error
            .to_string()
            .contains("missing spot response 0 for event 0"));
        Ok(())
    }

    /// Checks native script capture preserves the original script error.
    #[test]
    fn native_script_capture_preserves_the_original_script_error() -> Result<()> {
        let reference_date = Date::new(2025, 1, 1);
        let engine = error_test_engine("value = missing;")?;
        let setup = ParallelFlatSetup {
            reference_date,
            payment_date: Date::new(2026, 1, 1),
            discount: 0.97,
            calls: AtomicUsize::new(0),
        };
        let error = engine.evaluate_parallel(&setup, Some("value")).unwrap_err();
        assert!(
            matches!(error.root_cause(), QSError::ValueNotSetErr(_)),
            "{error}"
        );
        Ok(())
    }

    struct ParallelFlatSetup {
        reference_date: Date,
        payment_date: Date,
        discount: f64,
        calls: AtomicUsize,
    }

    impl ScriptModelSetup for ParallelFlatSetup {
        fn n_paths(&self) -> usize {
            64
        }

        fn with_model<R>(&self, callback: &mut ScriptModelCallback<'_, R>) -> Result<R> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let curve = DiscountTermStructure::<Recorded>::new(
                vec![self.reference_date, self.payment_date],
                vec![Recorded::one(), Recorded::scalar(self.discount)],
                DayCounter::Actual365,
                Interpolator::LogLinear,
                true,
            )?;
            let rate_model = LgmRateModel::new(Recorded::scalar(0.03), Recorded::zero(), &curve);
            let mut model = LgmMarketModel::new(
                Currency::USD,
                MarketIndex::SOFR,
                self.reference_date,
                DayCounter::Actual365,
            )
            .with_n_paths(self.n_paths())
            .with_seed(11);
            model.add_curve_model(MarketIndex::SOFR, rate_model);
            callback(&mut model, &[])
        }
    }

    #[test]
    fn control_regression_recovers_linear_coefficients() {
        let samples: Vec<[f64; 3]> = (0..20)
            .map(|index| {
                let x0 = f64::from(index) - 7.0;
                let x1 = f64::from((index * index + 3) % 11) - 4.0;
                [5.0 + 2.0 * x0 - 4.0 * x1, x0, x1]
            })
            .collect();
        let betas = estimate_control_betas(&samples);
        assert!((betas[0] - 2.0).abs() < 1.0e-4);
        assert!((betas[1] + 4.0).abs() < 1.0e-4);
    }

    #[test]
    fn evaluates_script_with_existing_lgm_model_and_requests() -> Result<()> {
        Recording::start();

        let reference_date = Date::new(2025, 1, 1);
        let event_date = reference_date
            .advance(1, TimeUnit::Years)
            .expect("valid date advancement");
        let final_date = reference_date
            .advance(2, TimeUnit::Years)
            .expect("valid date advancement");
        let day_counter = DayCounter::Actual365;
        let rate = 0.05_f64;
        let event_discount_value =
            (-rate * day_counter.year_fraction(reference_date, event_date)).exp();
        let final_discount_value =
            (-rate * day_counter.year_fraction(reference_date, final_date)).exp();
        let event_discount = Recorded::new(event_discount_value);
        let curve = DiscountTermStructure::<Recorded>::new(
            vec![reference_date, event_date, final_date],
            vec![
                Recorded::one(),
                event_discount,
                Recorded::new(final_discount_value),
            ],
            day_counter,
            Interpolator::LogLinear,
            true,
        )?;
        let rate_model = LgmRateModel::new(Recorded::scalar(0.05), Recorded::zero(), &curve);
        let mut model = LgmMarketModel::new(
            Currency::USD,
            MarketIndex::SOFR,
            reference_date,
            day_counter,
        )
        .with_n_paths(4)
        .with_seed(7);
        model.add_curve_model(MarketIndex::SOFR, rate_model);

        let events = EventStream::try_from(vec![CodedEvent::new(
            event_date,
            "opt = 0; opt pays 100;".to_string(),
        )])?;
        let engine = ScriptEngine::new(events, reference_date, Currency::USD, MarketIndex::SOFR)?;
        let values = engine.evaluate(&mut model, Some("opt"))?;
        let value = *values
            .get("opt")
            .ok_or_else(|| QSError::EvaluationErr("expected numeric opt result".to_string()))?;

        assert!((value - 100.0 * event_discount_value).abs() < 1.0e-10);
        assert!(
            (event_discount.derivative()?.value() - 100.0).abs() < 1.0e-8,
            "pillar adjoints must be accumulated by evaluate itself"
        );

        Recording::stop();
        Ok(())
    }

    #[test]
    fn market_dependent_ifs_smooth_payoffs_without_explicit_fif() -> Result<()> {
        Recording::start();

        let reference_date = Date::new(2025, 1, 1);
        let observation_date = reference_date
            .advance(1, TimeUnit::Years)
            .expect("valid date advancement");
        let payment_date = reference_date
            .advance(2, TimeUnit::Years)
            .expect("valid date advancement");
        let day_counter = DayCounter::Actual365;
        let rate = 0.04_f64;
        let observation_df =
            (-rate * day_counter.year_fraction(reference_date, observation_date)).exp();
        let payment_df = (-rate * day_counter.year_fraction(reference_date, payment_date)).exp();
        let curve = DiscountTermStructure::<Recorded>::new(
            vec![reference_date, observation_date, payment_date],
            vec![
                Recorded::one(),
                Recorded::new(observation_df),
                Recorded::new(payment_df),
            ],
            day_counter,
            Interpolator::LogLinear,
            true,
        )?;
        let rate_model = LgmRateModel::new(Recorded::scalar(0.03), Recorded::zero(), &curve);
        let mut model = LgmMarketModel::new(
            Currency::USD,
            MarketIndex::SOFR,
            reference_date,
            day_counter,
        )
        .with_n_paths(1)
        .with_seed(7);
        model.add_curve_model(MarketIndex::SOFR, rate_model);

        let source = format!(
            r#"
            note = 0;
            breaches = 0;
            fixing = RateIndex("SOFR", "{observation_date}", "{payment_date}");
            if fixing > 0.05 {{ breaches += 1; }}
            if breaches == 0 {{
                note pays 107 on "{payment_date}";
            }} else {{
                note pays 102 on "{payment_date}";
            }}
            "#
        );
        let events = EventStream::try_from(vec![CodedEvent::new(observation_date, source)])?;
        let engine = ScriptEngine::new(events, reference_date, Currency::USD, MarketIndex::SOFR)?;
        let values = engine.evaluate(&mut model, Some("note"))?;
        let value = *values
            .get("note")
            .ok_or_else(|| QSError::EvaluationErr("expected numeric note result".to_string()))?;

        assert!(
            (value - 107.0 * payment_df).abs() < 1.0e-8,
            "ordinary if should produce the high redemption, got {value}; values: {values:?}; events: {:?}",
            engine.event_stream()
        );

        Recording::stop();
        Ok(())
    }

    #[test]
    fn evaluates_equity_spot_script_with_lgm_equity_model() -> Result<()> {
        use crate::models::lgm::lgmcomponents::LgmEquityModel;

        Recording::start();

        let reference_date = Date::new(2025, 1, 1);
        let event_date = reference_date
            .advance(1, TimeUnit::Years)
            .expect("valid date advancement");
        let day_counter = DayCounter::Actual365;
        let rate = 0.05_f64;
        let tau = day_counter.year_fraction(reference_date, event_date);
        let event_discount_value = (-rate * tau).exp();
        let curve = DiscountTermStructure::<Recorded>::new(
            vec![reference_date, event_date],
            vec![Recorded::one(), Recorded::new(event_discount_value)],
            day_counter,
            Interpolator::LogLinear,
            true,
        )?;
        let rate_model = LgmRateModel::new(Recorded::scalar(0.05), Recorded::zero(), &curve);
        let eq_rate_model = LgmRateModel::new(Recorded::scalar(0.05), Recorded::zero(), &curve);
        let spot_0 = Recorded::new(100.0);
        // Zero vol and zero dividend yield: S_T = S_0 * exp(r * tau) exactly,
        // so the discounted payoff equals S_0 on every path.
        let equity_model = LgmEquityModel::new(
            &eq_rate_model,
            Recorded::zero(),
            spot_0,
            Recorded::zero(),
            Recorded::zero(),
        );
        let mut model = LgmMarketModel::new(
            Currency::USD,
            MarketIndex::SOFR,
            reference_date,
            day_counter,
        )
        .with_n_paths(4)
        .with_seed(7);
        model.add_curve_model(MarketIndex::SOFR, rate_model);
        model.add_equity_model("CORPORATE-A".to_string(), equity_model);

        let events = EventStream::try_from(vec![CodedEvent::new(
            event_date,
            "payoff = 0; payoff pays Spot(\"CORPORATE-A\");".to_string(),
        )])?;
        let engine = ScriptEngine::new(events, reference_date, Currency::USD, MarketIndex::SOFR)?;
        let values = engine.evaluate(&mut model, Some("payoff"))?;
        let value = *values
            .get("payoff")
            .ok_or_else(|| QSError::EvaluationErr("expected numeric payoff result".to_string()))?;

        assert!(
            (value - 100.0).abs() < 1.0e-5,
            "discounted zero-vol equity forward must equal spot, got {value}"
        );
        assert!(
            (spot_0.derivative()?.value() - 1.0).abs() < 1.0e-6,
            "d(value)/d(spot) must be 1 for a zero-vol forward"
        );

        Recording::stop();
        Ok(())
    }

    #[test]
    fn parallel_evaluation_builds_one_model_per_worker_and_preserves_paths() -> Result<()> {
        let reference_date = Date::new(2025, 1, 1);
        let payment_date = reference_date
            .advance(1, TimeUnit::Years)
            .expect("valid date advancement");
        let discount = (-0.05_f64).exp();
        let setup = ParallelFlatSetup {
            reference_date,
            payment_date,
            discount,
            calls: AtomicUsize::new(0),
        };
        let source = format!(
            "deal_value = 0; r = RateIndex(\"SOFR\", \"{reference_date}\", \"{payment_date}\"); if r < 0.10 {{ deal_value pays 100 on \"{payment_date}\"; }} else {{ deal_value pays 0 on \"{payment_date}\"; }}"
        );
        let events = EventStream::try_from(vec![CodedEvent::new(reference_date, source)])?;
        let engine = ScriptEngine::new(events, reference_date, Currency::USD, MarketIndex::SOFR)?;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .map_err(|error| QSError::EvaluationErr(error.to_string()))?;
        let result = pool.install(|| engine.evaluate_parallel(&setup, Some("deal_value")))?;
        let value =
            result.values.get("deal_value").copied().ok_or_else(|| {
                QSError::EvaluationErr("parallel result omitted deal_value".into())
            })?;

        assert!((value - 100.0 * discount).abs() < 1.0e-10);
        // One pilot model plus one model for each of the four path chunks.
        assert_eq!(setup.calls.load(Ordering::Relaxed), 5);
        Ok(())
    }
}
