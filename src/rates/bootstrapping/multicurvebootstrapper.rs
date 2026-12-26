use crate::{
    ad::{scalar::Scalar, Recorded},
    calibration::{
        calibrationpricer::CalibrationInstrumentPricer, calibrationprocess::CalibrationProcess,
    },
    core::{
        elements::curveelement::{ADCurveElement, DiscountCurveElement},
        marketdatahandling::constructedelementstore::SharedElement,
    },
    indices::marketindex::MarketIndex,
    math::{
        interpolation::interpolator::Interpolator,
        solvers::{
            solvertraits::{ContFunc, JacobianFunc, OptimizerSolution, VectorFunc},
            vectornewton::VectorNewton,
        },
    },
    quotes::{
        calibrationinstrument::CalibrationInstrument, fixingstore::FixingStore, fxstore::FxStore,
        quote::Level, quoteselector::QuoteSelector,
    },
    rates::{
        bootstrapping::{
            bootstrapcalibrationinstrument::BootstrapStepEvaluation,
            bootstrapdiscountpolicy::BootstrapDiscountPolicy,
            bootstrappedcurve::BootstrappedCurve,
            bootstrapstep::BootstrapStep,
            bootstraputils::{
                dependency_order, require_convergence, CrossCurveDep, CALIBRATION_TOLERANCE,
            },
            curveconfiguration::CurveConfiguration,
        },
        yieldtermstructure::{
            compositetermstructure::CompositeTermStructure,
            discounttermstructure::DiscountTermStructure,
        },
    },
    time::{date::Date, daycounter::DayCounter},
    utils::errors::{QSError, Result},
};
use nalgebra::{linalg::LU, DMatrix, DVector, Dyn};
use std::{borrow::Cow, cell::RefCell, collections::HashMap, rc::Rc};

/// Multi-curve bootstrapping engine.
///
/// Accepts a set of [`CurveConfiguration`]s and a [`BootstrapDiscountPolicy`] that
/// will determine how to bootstrap each curve. It resolves dependencies between [`CurveConfiguration`].
///
/// ## Parameters
/// * `curve_specs`: curve specifications containing the market index, day count,
///   interpolation, extrapolation setting, and pillar quote identifiers.
/// * `discount_policy`: the discount policy defines how to determine the discount curve for each instrument during bootstrapping, including handling of cross-currency instruments and collateralization. See [`BootstrapDiscountPolicy`] for details.
///
/// ## Example
/// ```
/// use quantsupport::prelude::*;
///
/// let mut quotes = QuoteStore::new(Date::new(2024, 6, 3));
/// let identifiers = ["FixedRateDeposit_USD_SOFR_3M", "FixedRateDeposit_USD_SOFR_6M"];
/// for (identifier, rate) in identifiers.iter().zip([0.05, 0.051]) {
///     quotes.add_quote(Quote::new(identifier.parse()?, QuoteLevels::with_mid(rate)));
/// }
/// let spec = CurveConfiguration::new(
///     MarketIndex::SOFR,
///     DayCounter::Actual360,
///     Interpolator::LogLinear,
///     true,
///     identifiers.iter().map(|id| id.to_string()).collect(),
/// );
/// let policy = BootstrapDiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
/// let bootstrapper = MultiCurveBootstrapper::new(vec![spec], policy);
/// let curves = bootstrapper.bootstrap(&quotes, Level::Mid)?;
/// assert!(curves.contains_key(&MarketIndex::SOFR));
/// # Ok::<(), quantsupport::utils::errors::QSError>(())
/// ```
pub struct MultiCurveBootstrapper<'a> {
    curve_specs: Vec<CurveConfiguration>,
    discount_policy: BootstrapDiscountPolicy,
    fx_store: Cow<'a, FxStore>,
    fixing_store: Option<Cow<'a, FixingStore>>,
}

impl<'a> MultiCurveBootstrapper<'a> {
    /// Creates a bootstrapper from a set of curve specifications.
    #[must_use]
    pub fn new(
        curve_specs: Vec<CurveConfiguration>,
        discount_policy: BootstrapDiscountPolicy,
    ) -> Self {
        Self {
            curve_specs,
            discount_policy,
            fx_store: Cow::Owned(FxStore::new()),
            fixing_store: None,
        }
    }

    /// Registers an [`FxStore`] for FX spot rates. Required for
    /// instruments referencing multiple currencies (e.g. cross-currency swaps, FX forwards).
    #[must_use]
    pub fn with_fx_store(mut self, store: FxStore) -> Self {
        self.fx_store = Cow::Owned(store);
        self
    }

    /// Registers historical observations for seasoned or lookback OIS calibration coupons.
    #[must_use]
    pub fn with_fixing_store(mut self, store: FixingStore) -> Self {
        self.fixing_store = Some(Cow::Owned(store));
        self
    }

    /// Borrows FX rates and historical observations during construction.
    #[must_use]
    pub fn with_market_stores(mut self, fx: &'a FxStore, fixings: &'a FixingStore) -> Self {
        self.fx_store = Cow::Borrowed(fx);
        self.fixing_store = Some(Cow::Borrowed(fixings));
        self
    }

    /// Resolves quotes and constructs calibrated, directly quoted, explicit
    /// zero-rate, and composite curves in dependency order.
    ///
    /// ## Parameters
    /// * `selector`: selects the instrument or direct curve quotes referenced
    ///   by each configuration at the requested level.
    ///
    /// ## Errors
    /// Returns an error if quote resolution fails, a dependency cycle or
    /// missing curve is detected, or if the Newton solver does not converge
    /// for any curve.
    pub fn bootstrap(
        &self,
        selector: &impl QuoteSelector,
        level: Level,
    ) -> Result<HashMap<MarketIndex, DiscountCurveElement>> {
        self.bootstrap_with_snapshots(selector, level)
            .map(|(curves, _)| curves)
    }

    /// Constructs curves and returns their calibration snapshots, both keyed by index.
    ///
    /// # Errors
    /// Returns an error if quote resolution fails, configurations are duplicated,
    /// dependencies are missing or cyclic, curve inputs are invalid, or calibration
    /// fails to converge.
    pub fn bootstrap_with_snapshots(
        &self,
        selector: &impl QuoteSelector,
        level: Level,
    ) -> Result<(
        HashMap<MarketIndex, DiscountCurveElement>,
        HashMap<MarketIndex, BootstrappedCurve>,
    )> {
        // 1. Resolve all curve specs into concrete instruments.
        let mut resolved = HashMap::new();
        for spec in &self.curve_specs {
            let mut resolved_spec = (*spec).clone();
            // For cross-currency curve specs (Collateral), pass FX spot so
            // that xccy swap notionals are FX-adjusted at inception.
            let fx_spot = if let MarketIndex::Collateral(ccy, coll_ccy) = spec.market_index() {
                self.fx_store
                    .get_fx_rate(*coll_ccy, *ccy)
                    .ok()
                    .map(|r| r.value())
            } else {
                None
            };
            resolved_spec.resolve(selector, level, fx_spot)?;
            if resolved
                .insert(resolved_spec.market_index().clone(), resolved_spec)
                .is_some()
            {
                return Err(QSError::InvalidValueErr(format!(
                    "Duplicate curve configuration for {}",
                    spec.market_index()
                )));
            }
        }

        // 2. Topological sort respecting curve dependencies.
        let order = dependency_order(&resolved, &self.discount_policy)?;

        // 3. Construct every definition in the same dependency order.
        let mut solved_curves = HashMap::new();
        let mut result = HashMap::new();
        for index in &order {
            let spec = resolved.get(index).ok_or_else(|| {
                QSError::NotFoundErr(format!("Missing resolved spec for {index}"))
            })?;
            let (element, calibrated) = self.construct_curve(spec, &result, &solved_curves)?;
            solved_curves.insert(index.clone(), calibrated);
            result.insert(index.clone(), element);
        }
        Ok((result, solved_curves))
    }

    /// Constructs one resolved curve configuration and its calibration snapshot.
    ///
    /// `curves` and `solved` supply the already constructed dependency curves
    /// and their calibration snapshots. Resolve `spec` with the desired quote
    /// selector and level before calling this method.
    ///
    /// # Errors
    /// Returns an error if required dependencies or resolved inputs are missing,
    /// curve inputs are invalid, or calibration fails.
    pub fn construct_curve(
        &self,
        spec: &CurveConfiguration,
        curves: &HashMap<MarketIndex, DiscountCurveElement>,
        solved: &HashMap<MarketIndex, BootstrappedCurve>,
    ) -> Result<(DiscountCurveElement, BootstrappedCurve)> {
        let index = spec.market_index();
        let (curve, calibrated) = if let Some(quoted) = spec.quoted_curve() {
            quoted.construct(spec)?
        } else if let Some((base_index, spread_index)) = spec.composite_components() {
            Self::composite_term_structure(spec, base_index, spread_index, curves, solved)?
        } else {
            let calibrated = self.bootstrap_next_curve(index, spec, solved, 200)?;
            let curve = Self::calibrated_term_structure(spec, &calibrated)?;
            (Box::new(curve) as Box<dyn ADCurveElement>, calibrated)
        };
        let shared: SharedElement<dyn ADCurveElement> = Rc::new(RefCell::new(curve));
        Ok((DiscountCurveElement::new(index.clone(), shared), calibrated))
    }

    /// Builds an AD term structure from calibrated discount factors and their quote derivatives.
    fn calibrated_term_structure(
        spec: &CurveConfiguration,
        calibrated: &BootstrappedCurve,
    ) -> Result<DiscountTermStructure<Recorded>> {
        let mut dates = vec![spec.reference_date()?];
        dates.extend(spec.pillar_dates());
        let ad_dfs = calibrated.output_discount_factors().map_or_else(
            |_| {
                calibrated
                    .discount_factors()
                    .iter()
                    .map(|&df| Recorded::new(df))
                    .collect()
            },
            <[Recorded]>::to_vec,
        );
        let mut curve = DiscountTermStructure::<Recorded>::new(
            dates,
            ad_dfs,
            spec.day_counter(),
            spec.interpolator(),
            spec.enable_extrapolation(),
        )?
        .with_pillar_values(calibrated.pillar_values()?.to_vec())?
        .with_pillar_labels(
            calibrated
                .pillar_labels()
                .map_or_else(|| spec.pillar_labels(), <[String]>::to_vec),
        )?;
        if let Some(sensitivities) = calibrated.ift_sensitivities() {
            curve = curve.with_ift_sensitivities(sensitivities.clone())?;
        }
        Ok(curve)
    }

    /// Multiplies the term structures and source-risk snapshots of two component curves.
    fn composite_term_structure(
        spec: &CurveConfiguration,
        base_index: &MarketIndex,
        spread_index: &MarketIndex,
        curves: &HashMap<MarketIndex, DiscountCurveElement>,
        solved: &HashMap<MarketIndex, BootstrappedCurve>,
    ) -> Result<(Box<dyn ADCurveElement>, BootstrappedCurve)> {
        let component = |index: &MarketIndex| {
            curves
                .get(index)
                .ok_or_else(|| QSError::NotFoundErr(format!("Composite component {index}")))?
                .curve()
                .clone_curve()
        };
        let base = component(base_index)?;
        let spread = component(spread_index)?;
        if base.reference_date() != spread.reference_date()
            || base.day_counter() != spread.day_counter()
        {
            return Err(QSError::InvalidValueErr(
                "Composite curves require matching reference dates and day counters".into(),
            ));
        }
        let snapshot = BootstrappedCurve::from_components(
            spec.market_index().clone(),
            solved
                .get(base_index)
                .ok_or_else(|| QSError::NotFoundErr(format!("Composite component {base_index}")))?
                .clone(),
            solved
                .get(spread_index)
                .ok_or_else(|| QSError::NotFoundErr(format!("Composite component {spread_index}")))?
                .clone(),
        )?;
        Ok((
            Box::new(CompositeTermStructure::from_curves(spread, base)),
            snapshot,
        ))
    }

    /// Bootstraps a curve, computes its own and parent-curve sensitivities,
    /// and links the solved discount factors to their market quotes in AD.
    fn bootstrap_next_curve(
        &self,
        target_index: &MarketIndex,
        curve_config: &CurveConfiguration,
        other_curves: &HashMap<MarketIndex, BootstrappedCurve>,
        max_iterations: usize,
    ) -> Result<BootstrappedCurve> {
        let reference_date = curve_config.reference_date()?;
        let dc = curve_config.day_counter();
        let interp = curve_config.interpolator();
        let instruments = curve_config.instruments()?;
        let times: Vec<f64> = std::iter::once(0.0)
            .chain(
                instruments
                    .iter()
                    .map(|instrument| dc.year_fraction(reference_date, instrument.pillar_date())),
            )
            .collect();
        let problem = BootstrapObjectiveFunc {
            target_index: target_index.clone(),
            reference_date,
            times: times.clone(),
            day_counter: dc,
            interpolator: interp,
            instruments,
            other_curves,
            discount_policy: &self.discount_policy,
            fx_store: &self.fx_store,
            fixing_store: self.fixing_store.as_deref(),
        };

        let solution = Self::solve_discount_factors(&problem, max_iterations)
            .map_err(|error| error.context(format!("discount curve {target_index}")))?;
        let converged_x = &solution.x;
        let solved_dfs = std::iter::once(1.0)
            .chain(converged_x.iter().copied())
            .collect();
        let jacobian = solution
            .jacobian
            .ok_or_else(|| QSError::SolverErr("Newton solver did not return a Jacobian".into()))?;
        let quote_sensitivities = Self::compute_quote_sensitivities(&problem, converged_x)?;
        let n = converged_x.len();
        let jacobian_data: Vec<f64> = jacobian.iter().flatten().copied().collect();
        let lu = DMatrix::from_row_slice(n, n, &jacobian_data).lu();

        let own_sensitivities = Self::compute_own_curve_sensitivities(&lu, &quote_sensitivities);
        let cross_deps = Self::compute_cross_curve_dependencies(&problem, converged_x, &lu)?;
        let sensitivities =
            Self::compose_curve_sensitivities(curve_config, own_sensitivities, &cross_deps);
        let ad_dfs = Self::build_ad_discount_factors(converged_x, &sensitivities);

        Ok(BootstrappedCurve::new(
            target_index.clone(),
            reference_date,
            times,
            solved_dfs,
            dc,
            interp,
        )
        .with_pillar_values(sensitivities.quotes)
        .with_pillar_labels(sensitivities.labels)
        .with_output_discount_factors(ad_dfs)
        .with_ift_sensitivities(sensitivities.matrix))
    }

    /// Solves instrument residuals from a slightly discounted initial guess.
    fn solve_discount_factors(
        problem: &BootstrapObjectiveFunc,
        max_iterations: usize,
    ) -> Result<OptimizerSolution<Vec<f64>>> {
        let initial_guess = vec![0.99; problem.instruments.len()];
        let solution = VectorNewton::new(CALIBRATION_TOLERANCE, max_iterations)
            .solve(problem, &initial_guess)?;
        require_convergence(&solution)?;
        Ok(solution)
    }

    /// Applies the implicit function theorem: dx/dq = -J⁻¹ G.
    ///
    /// G is diagonal because each quote enters only its own instrument residual.
    fn compute_own_curve_sensitivities(
        lu: &FactorizedJacobian,
        quote_sensitivities: &[f64],
    ) -> Vec<Vec<f64>> {
        let n = quote_sensitivities.len();
        let mut sensitivities = vec![vec![0.0; n]; n];
        for (quote_index, &quote_sensitivity) in quote_sensitivities.iter().enumerate() {
            let mut rhs = DVector::zeros(n);
            rhs[quote_index] = quote_sensitivity;
            if let Some(column) = lu.solve(&rhs) {
                for (row, &value) in sensitivities.iter_mut().zip(column.iter()) {
                    row[quote_index] = -value;
                }
            }
        }
        sensitivities
    }

    /// Collects nonzero dependencies on parent curves in their source coordinates.
    ///
    /// Explicit parents use their source pillars directly; calibrated parents
    /// link their discount factors back to quotes through their own IFT matrix.
    fn compute_cross_curve_dependencies(
        problem: &BootstrapObjectiveFunc,
        converged_x: &[f64],
        lu: &FactorizedJacobian,
    ) -> Result<Vec<CrossCurveDep>> {
        let _base_residual = problem.call(converged_x)?;
        let mut cross_deps = Vec::new();
        for (parent_index, parent_curve) in problem.other_curves {
            let explicit = parent_curve.has_explicit_source();
            let parent_inputs: Vec<f64> = if explicit {
                parent_curve
                    .pillar_values()?
                    .iter()
                    .map(Scalar::value)
                    .collect()
            } else {
                parent_curve.discount_factors()[1..].to_vec()
            };
            let parent_n = parent_inputs.len();
            let parent_ift = if explicit {
                (0..parent_n)
                    .map(|row| {
                        (0..parent_n)
                            .map(|column| f64::from(row == column))
                            .collect()
                    })
                    .collect()
            } else {
                match parent_curve.ift_sensitivities() {
                    Some(ift) => ift.clone(),
                    None => continue,
                }
            };
            let parent_labels = parent_curve.pillar_labels().map_or_else(
                || {
                    parent_curve.pillar_values().map_or_else(
                        |_| Vec::new(),
                        |values| values.iter().map(|_| String::new()).collect(),
                    )
                },
                <[String]>::to_vec,
            );
            if let Some(cross_df_sens) = Self::compute_parent_sensitivities(
                problem,
                converged_x,
                lu,
                parent_index,
                parent_curve,
                &parent_inputs,
            )? {
                let parent_quote_values = parent_curve.pillar_values().map_or_else(
                    |_| Vec::new(),
                    |values| values.iter().map(Scalar::value).collect(),
                );
                cross_deps.push(CrossCurveDep {
                    cross_df_sens,
                    parent_ift_sens: parent_ift,
                    parent_quote_values,
                    parent_pillar_labels: parent_labels,
                });
            }
        }
        Ok(cross_deps)
    }

    /// Computes dx/dz = -J⁻¹ (∂F/∂z) for one parent's source pillars.
    ///
    /// Residual derivatives use central differences with the actual applied
    /// bumps, including the positive-DF clamp on calibrated parent curves.
    fn compute_parent_sensitivities(
        problem: &BootstrapObjectiveFunc,
        converged_x: &[f64],
        lu: &FactorizedJacobian,
        parent_index: &MarketIndex,
        parent_curve: &BootstrappedCurve,
        parent_inputs: &[f64],
    ) -> Result<Option<Vec<Vec<f64>>>> {
        let n = converged_x.len();
        let parent_n = parent_inputs.len();
        let explicit = parent_curve.has_explicit_source();
        let mut residual_sensitivities = vec![vec![0.0; parent_n]; n];
        for (pillar_index, &input) in parent_inputs.iter().enumerate() {
            let coordinate = if explicit {
                pillar_index
            } else {
                pillar_index + 1
            };
            let bump = (input.abs() * 1e-6).max(1e-10);
            let (up_res, up_bump) = bumped_residual(
                problem,
                parent_index,
                parent_curve,
                coordinate,
                bump,
                converged_x,
            )?;
            let (dn_res, dn_bump) = bumped_residual(
                problem,
                parent_index,
                parent_curve,
                coordinate,
                -bump,
                converged_x,
            )?;
            let denominator = up_bump - dn_bump;
            for ((row, up), down) in residual_sensitivities.iter_mut().zip(up_res).zip(dn_res) {
                row[pillar_index] = (up - down) / denominator;
            }
        }

        let mut cross_df_sens = vec![vec![0.0; parent_n]; n];
        let mut has_nonzero = false;
        for pillar_index in 0..parent_n {
            let rhs = DVector::from_iterator(
                n,
                residual_sensitivities.iter().map(|row| row[pillar_index]),
            );
            if let Some(column) = lu.solve(&rhs) {
                for (row, &value) in cross_df_sens.iter_mut().zip(column.iter()) {
                    let sensitivity = -value;
                    if sensitivity.abs() > 1e-16 {
                        row[pillar_index] = sensitivity;
                        has_nonzero = true;
                    }
                }
            }
        }
        Ok(has_nonzero.then_some(cross_df_sens))
    }

    /// Composes parent-DF sensitivities with parent IFT matrices, then appends
    /// parent quotes and labels in the same order as the added matrix columns.
    fn compose_curve_sensitivities(
        curve_config: &CurveConfiguration,
        own_sensitivities: Vec<Vec<f64>>,
        cross_deps: &[CrossCurveDep],
    ) -> CurveSensitivities {
        let mut sensitivities = CurveSensitivities {
            matrix: own_sensitivities,
            quotes: curve_config
                .quote_values()
                .into_iter()
                .map(Recorded::new)
                .collect(),
            labels: curve_config.pillar_labels(),
        };
        for dep in cross_deps {
            let parent_n_quotes = dep.parent_quote_values.len();
            for (row, cross_row) in sensitivities.matrix.iter_mut().zip(&dep.cross_df_sens) {
                let mut row_ext = Vec::with_capacity(parent_n_quotes);
                for quote_index in 0..parent_n_quotes {
                    let mut combined = 0.0_f64;
                    for (parent_row, &cross_sensitivity) in
                        dep.parent_ift_sens.iter().zip(cross_row)
                    {
                        combined = cross_sensitivity.mul_add(parent_row[quote_index], combined);
                    }
                    row_ext.push(combined);
                }
                row.extend(row_ext);
            }
            sensitivities
                .quotes
                .extend(dep.parent_quote_values.iter().copied().map(Recorded::new));
            sensitivities
                .labels
                .extend(dep.parent_pillar_labels.iter().cloned());
        }
        sensitivities
    }

    /// Records `DF = solved_value + Σ S_j (q_j - q_j_value)` on the AD capture.
    ///
    /// Each quote delta has zero value, preserving the solved discount factors
    /// while propagating derivatives to both own and parent quotes.
    fn build_ad_discount_factors(
        converged_x: &[f64],
        sensitivities: &CurveSensitivities,
    ) -> Vec<Recorded> {
        let mut ad_dfs = Vec::with_capacity(converged_x.len() + 1);
        ad_dfs.push(Recorded::new(1.0));
        for (&value, row) in converged_x.iter().zip(&sensitivities.matrix) {
            let mut df_ad = Recorded::new(value);
            for (&sensitivity, &quote) in row.iter().zip(&sensitivities.quotes) {
                if sensitivity.abs() > 1e-16 {
                    let delta = quote - Recorded::new(quote.value());
                    df_ad += Recorded::new(sensitivity) * delta;
                }
            }
            ad_dfs.push(df_ad);
        }
        ad_dfs
    }

    /// Computes the diagonal of the G = ∂F/∂q matrix analytically.
    ///
    /// Each quote only enters its own residual, so only the diagonal is
    /// non-zero.  The per-instrument `quote_sensitivity` returns `∂F_j/∂q_j`
    /// directly.
    fn compute_quote_sensitivities(
        problem: &BootstrapObjectiveFunc,
        x: &[f64],
    ) -> Result<Vec<f64>> {
        let trial = problem.create_trial_curve(x);
        let step = BootstrapStep::new(
            &trial,
            problem.other_curves,
            problem.discount_policy,
            problem.fx_store,
        )
        .with_fixing_store(problem.fixing_store);
        let evaluator = BootstrapStepEvaluation::new(&step);
        problem
            .instruments
            .iter()
            .map(|inst| evaluator.sensitivity(inst))
            .collect()
    }
}

/// LU factorization shared by own-quote and parent-curve sensitivity solves.
type FactorizedJacobian = LU<f64, Dyn, Dyn>;

/// Quote coordinates and their aligned discount-factor sensitivity matrix.
struct CurveSensitivities {
    matrix: Vec<Vec<f64>>,
    quotes: Vec<Recorded>,
    labels: Vec<String>,
}

/// Evaluates a calibration residual after bumping one parent-curve pillar.
fn bumped_residual(
    problem: &BootstrapObjectiveFunc,
    parent_idx: &MarketIndex,
    parent_curve: &BootstrappedCurve,
    parent_df_idx: usize,
    bump: f64,
    x: &[f64],
) -> Result<(Vec<f64>, f64)> {
    let mut bumped_parent = parent_curve.clone();
    let applied_bump = if parent_curve.has_explicit_source() {
        bumped_parent.bump_pillar(parent_df_idx, bump)?;
        bump
    } else {
        let original = parent_curve.discount_factors()[parent_df_idx];
        let bumped = (original + bump).max(1e-10);
        bumped_parent.discount_factors_mut()[parent_df_idx] = bumped;
        bumped - original
    };

    let mut bumped_others = problem.other_curves.clone();
    bumped_others.insert(parent_idx.clone(), bumped_parent);

    let bumped_problem = BootstrapObjectiveFunc {
        target_index: problem.target_index.clone(),
        reference_date: problem.reference_date,
        times: problem.times.clone(),
        day_counter: problem.day_counter,
        interpolator: problem.interpolator,
        instruments: problem.instruments,
        other_curves: &bumped_others,
        discount_policy: problem.discount_policy,
        fx_store: problem.fx_store,
        fixing_store: problem.fixing_store,
    };

    Ok((bumped_problem.call(x)?, applied_bump))
}

/// Maps a trial vector of discount factors into the residual vector used by
/// the Newton solver.
///
/// For each instrument the residual is:
/// * **Deposits / Swaps / Basis-swaps / XCcy-swaps** → NPV (should be ≈ 0)
/// * **Rate futures** → `implied_forward - market_rate`
/// * **FX forwards** → `implied_FX - market_FX`
struct BootstrapObjectiveFunc<'a> {
    pub target_index: MarketIndex,
    pub reference_date: Date,
    pub times: Vec<f64>,
    pub day_counter: DayCounter,
    pub interpolator: Interpolator,
    pub instruments: &'a [CalibrationInstrument],
    pub other_curves: &'a HashMap<MarketIndex, BootstrappedCurve>,
    pub discount_policy: &'a BootstrapDiscountPolicy,
    pub fx_store: &'a FxStore,
    pub fixing_store: Option<&'a FixingStore>,
}

impl BootstrapObjectiveFunc<'_> {
    /// Builds a trial discount curve from the solver discount factors, anchored at one today.
    fn create_trial_curve(&self, x: &[f64]) -> BootstrappedCurve {
        let mut dfs = Vec::with_capacity(self.times.len());
        dfs.push(1.0_f64); // DF(0) = 1
        dfs.extend_from_slice(x);
        BootstrappedCurve::new(
            self.target_index.clone(),
            self.reference_date,
            self.times.clone(),
            dfs,
            self.day_counter,
            self.interpolator,
        )
    }
}

impl ContFunc<[f64], Vec<f64>> for BootstrapObjectiveFunc<'_> {
    fn call(&self, x: &[f64]) -> Result<Vec<f64>> {
        let trial = self.create_trial_curve(x);
        let step = BootstrapStep::new(
            &trial,
            self.other_curves,
            self.discount_policy,
            self.fx_store,
        )
        .with_fixing_store(self.fixing_store);
        let evaluator = BootstrapStepEvaluation::new(&step);
        let residuals = evaluator.residual(self.instruments)?;
        // The vector norm uses f64::max, which can discard an isolated NaN.
        if let Some(pillar) = residuals.iter().position(|residual| !residual.is_finite()) {
            return Err(QSError::SolverErr(format!(
                "non-finite calibration residual at pillar {pillar} of {}",
                self.target_index
            )));
        }
        Ok(residuals)
    }
}

impl JacobianFunc<f64, f64, f64> for BootstrapObjectiveFunc<'_> {
    fn jacobian(&self, x: &[f64]) -> Result<Vec<Vec<f64>>> {
        let n = x.len();
        let mut jacobian = vec![vec![0.0; n]; n];

        for col in 0..n {
            let base_bump = (x[col].abs().max(1.0) * 1e-6).max(1e-8);
            let bump = base_bump.min((x[col] * 0.25).max(1e-8));

            let mut up = x.to_vec();
            let mut dn = x.to_vec();
            up[col] += bump;
            dn[col] = (dn[col] - bump).max(1e-8);

            let up_res = self.call(&up)?;
            let dn_res = self.call(&dn)?;
            let denom = up[col] - dn[col];

            for row in 0..n {
                jacobian[row][col] = (up_res[row] - dn_res[row]) / denom;
            }
        }

        Ok(jacobian)
    }
}

impl VectorFunc<f64, f64> for BootstrapObjectiveFunc<'_> {}

#[cfg(test)]
mod tests {
    use crate::{
        ad::Recorded,
        core::makeinstrument::MakeInstrument,
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        math::interpolation::interpolator::Interpolator,
        quotes::{
            fxstore::FxStore,
            quote::{Level, Quote, QuoteDetails, QuoteLevels},
            quoteselector::QuoteSelector,
        },
        rates::bootstrapping::{
            bootstrapdiscountpolicy::BootstrapDiscountPolicy,
            curveconfiguration::CurveConfiguration, multicurvebootstrapper::MultiCurveBootstrapper,
        },
        time::{date::Date, daycounter::DayCounter},
        utils::errors::Result,
    };
    use std::collections::HashMap;

    struct MapSelector {
        reference_date: Date,
        quotes: HashMap<String, f64>,
    }

    impl MapSelector {
        fn new(reference_date: Date) -> Self {
            Self {
                reference_date,
                quotes: HashMap::new(),
            }
        }
        fn add(&mut self, id: &str, rate: f64) {
            self.quotes.insert(id.to_string(), rate);
        }
    }

    impl QuoteSelector for MapSelector {
        fn select(&self, identifier: &str) -> Option<Quote> {
            let rate = self.quotes.get(identifier)?;
            let det: QuoteDetails = identifier.parse().ok()?;
            let q = Quote::new(det, QuoteLevels::with_mid(*rate));
            if matches!(
                q.details().instrument(),
                crate::quotes::quote::QuoteInstrument::ZeroRate
                    | crate::quotes::quote::QuoteInstrument::DiscountFactor
            ) || q
                .build_instrument(self.reference_date, Level::Mid, None)
                .is_ok()
            {
                Some(q)
            } else {
                None
            }
        }
        fn reference_date(&self) -> Date {
            self.reference_date
        }
    }

    fn rd() -> Date {
        Date::new(2024, 6, 1)
    }

    fn default_policy() -> BootstrapDiscountPolicy {
        BootstrapDiscountPolicy::new(MarketIndex::SOFR, Currency::USD)
    }

    #[test]
    fn exhausted_newton_rejects_curve_even_with_a_jacobian() -> Result<()> {
        let mut selector = MapSelector::new(rd());
        let deposit = "FixedRateDeposit_USD_SOFR_1Y";
        selector.add(deposit, 0.04);
        let mut spec = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![deposit.into()],
        );
        spec.resolve(&selector, Level::Mid, None)?;
        let bootstrapper = MultiCurveBootstrapper::new(Vec::new(), default_policy());
        let Err(error) =
            bootstrapper.bootstrap_next_curve(spec.market_index(), &spec, &HashMap::new(), 1)
        else {
            panic!("a one-iteration budget must not publish the candidate or its quote risk");
        };
        assert!(matches!(
            error.root_cause(),
            crate::utils::errors::QSError::SolverErr(_)
        ));
        let message = error.to_string();
        for detail in ["SOFR", "NotConverged", "residual", "tolerance"] {
            assert!(message.contains(detail), "{message}");
        }
        Ok(())
    }

    #[test]
    fn configured_zero_rates_and_nested_composites_share_curve_construction() -> Result<()> {
        let mut selector = MapSelector::new(rd());
        selector.add("FixedRateDeposit_USD_SOFR_1Y", 0.05);
        let spread_index = MarketIndex::Other("SPREAD".into());
        let funding_index = MarketIndex::Other("FUNDING".into());
        let nested_index = MarketIndex::Other("NESTED".into());
        let benchmark = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec!["FixedRateDeposit_USD_SOFR_1Y".into()],
        );
        selector.add("ZeroRate_USD_OTHER:SPREAD_0D", 0.005);
        selector.add("ZeroRate_USD_OTHER:SPREAD_2Y", 0.01);
        let spread = CurveConfiguration::new(
            spread_index.clone(),
            DayCounter::Actual360,
            Interpolator::Linear,
            true,
            vec![
                "ZeroRate_USD_OTHER:SPREAD_0D".into(),
                "ZeroRate_USD_OTHER:SPREAD_2Y".into(),
            ],
        );
        let funding =
            CurveConfiguration::composite(funding_index.clone(), MarketIndex::SOFR, spread_index);
        let nested = CurveConfiguration::composite(
            nested_index.clone(),
            funding_index.clone(),
            funding_index.clone(),
        );
        let curves =
            MultiCurveBootstrapper::new(vec![nested, funding, spread, benchmark], default_policy())
                .bootstrap(&selector, Level::Mid)?;
        let date = Date::new(2025, 6, 1);
        let time = DayCounter::Actual360.year_fraction(rd(), date);
        let expected = (-0.0075 * time).exp() / (1.0 + 0.05 * time);
        assert!(
            (curves[&funding_index]
                .curve()
                .discount_factor(date)?
                .value()
                - expected)
                .abs()
                < 1e-12
        );
        assert!(
            (curves[&nested_index].curve().discount_factor(date)?.value() - expected.powi(2)).abs()
                < 1e-12
        );
        Ok(())
    }

    #[test]
    fn bootstrap_single_deposit() -> Result<()> {
        let mut selector = MapSelector::new(rd());
        selector.add("FixedRateDeposit_USD_SOFR_6M", 0.05);

        let spec = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec!["FixedRateDeposit_USD_SOFR_6M".into()],
        );

        let bootstrapper = MultiCurveBootstrapper::new(vec![spec], default_policy());
        let result = bootstrapper.bootstrap(&selector, Level::Mid)?;

        assert!(result.contains_key(&MarketIndex::SOFR));
        let curve = result[&MarketIndex::SOFR].curve();
        let df = curve.discount_factor(Date::new(2024, 12, 1))?;
        assert!(
            df.value() > 0.0 && df.value() < 1.0,
            "DF should be in (0,1)"
        );
        Ok(())
    }

    #[test]
    fn bootstrap_regular_swaps_alongside_ois() -> Result<()> {
        use crate::quotes::quote::CalibrationInstrumentType;

        let reference = Date::new(2026, 2, 24);
        let mut selector = MapSelector::new(reference);
        for (identifier, rate) in [
            ("FixedRateDeposit_USD_SOFR_1D", 0.04),
            ("OIS_USD_SOFR_1Y", 0.04),
            ("OIS_USD_SOFR_2Y", 0.039),
            ("Swap_USD_TermSOFR3m_1Y", 0.045),
            ("Swap_USD_TermSOFR3m_2Y", 0.046),
        ] {
            selector.add(identifier, rate);
        }
        let overnight = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![
                "FixedRateDeposit_USD_SOFR_1D".into(),
                "OIS_USD_SOFR_1Y".into(),
                "OIS_USD_SOFR_2Y".into(),
            ],
        );
        let mut term = CurveConfiguration::new(
            MarketIndex::TermSOFR3m,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![
                "Swap_USD_TermSOFR3m_1Y".into(),
                "Swap_USD_TermSOFR3m_2Y".into(),
            ],
        );
        term.resolve(&selector, Level::Mid, None)?;
        assert!(term
            .instruments()?
            .iter()
            .all(|instrument| matches!(instrument.built(), CalibrationInstrumentType::Swap(_))));
        let curves = MultiCurveBootstrapper::new(vec![term, overnight], default_policy())
            .bootstrap(&selector, Level::Mid)?;
        assert_eq!(curves.len(), 2);
        let maturity = Date::new(2028, 2, 24);
        let overnight_discount = curves[&MarketIndex::SOFR]
            .curve()
            .discount_factor(maturity)?
            .value();
        let term_discount = curves[&MarketIndex::TermSOFR3m]
            .curve()
            .discount_factor(maturity)?
            .value();
        assert!(term_discount > 0.0 && term_discount < overnight_discount);
        Ok(())
    }

    #[test]
    fn euribor_fixed_day_counts_match_independent_multicurve_cashflows() -> Result<()> {
        let reference = Date::new(2026, 10, 2);
        let dates = [
            Date::new(2027, 1, 4),
            Date::new(2027, 4, 2),
            Date::new(2027, 7, 2),
            Date::new(2027, 10, 4),
        ];
        let rates = [0.02598, 0.02781542, 0.029203, 0.0302858];
        let overnight_rates = [0.02499, 0.02620, 0.02741, 0.02839];
        for (suffix, fixed_day_counter) in [
            ("", DayCounter::Thirty360),
            ("_Thirty360", DayCounter::Thirty360),
            ("_Actual360", DayCounter::Actual360),
            ("_Actual365", DayCounter::Actual365),
        ] {
            let mut selector = MapSelector::new(reference);
            let mut overnight_ids = Vec::new();
            let mut term_ids = Vec::new();
            for ((tenor, rate), overnight_rate) in ["3M", "6M", "9M", "1Y"]
                .into_iter()
                .zip(rates)
                .zip(overnight_rates)
            {
                let overnight_id = format!("OIS_EUR_ESTR_{tenor}___0_0");
                let term_id = format!("Swap_EUR_EURIBOR3m_{tenor}___0{suffix}");
                selector.add(&overnight_id, overnight_rate);
                selector.add(&term_id, rate);
                overnight_ids.push(overnight_id);
                term_ids.push(term_id);
            }
            let config = |index, ids| {
                CurveConfiguration::new(
                    index,
                    DayCounter::Actual365,
                    Interpolator::LogLinear,
                    true,
                    ids,
                )
            };
            let curves = MultiCurveBootstrapper::new(
                vec![
                    config(MarketIndex::EURIBOR3m, term_ids),
                    config(MarketIndex::ESTR, overnight_ids),
                ],
                BootstrapDiscountPolicy::new(MarketIndex::ESTR, Currency::EUR),
            )
            .bootstrap(&selector, Level::Mid)?;
            let curve = curves[&MarketIndex::EURIBOR3m].curve();
            let mut previous = 1.0;
            let mut floating_pv = 0.0;
            for ((date, rate), overnight_rate) in dates.into_iter().zip(rates).zip(overnight_rates)
            {
                // One fixed payment vs quarterly floating coupons. All dates
                // are market pillars, so this recursion has no interpolation.
                let overnight_accrual = DayCounter::Actual360.year_fraction(reference, date);
                let discount = 1.0 / (1.0 + overnight_rate * overnight_accrual);
                let fixed_accrual = fixed_day_counter.year_fraction(reference, date);
                let expected = previous / (1.0 + rate * fixed_accrual - floating_pv / discount);
                assert!(
                    (curve.discount_factor(date)?.value() - expected).abs() < 1e-11,
                    "{suffix} fixed convention at {date}"
                );
                floating_pv += (previous / expected - 1.0) * discount;
                previous = expected;
            }
        }
        Ok(())
    }

    #[test]
    fn ois_bootstrap_recovers_discount_growth_with_different_day_counts() {
        use crate::prelude::{CashflowType, MakeOvernightIndexSwap, Period};

        let reference = Date::new(2026, 10, 8);
        let discount = |date| (-0.04 * DayCounter::Actual365.year_fraction(reference, date)).exp();
        let mut selector = MapSelector::new(reference);
        let mut identifiers = Vec::new();
        for tenor in ["1M", "1Y", "2Y", "5Y"] {
            let identifier = format!("OIS_USD_SOFR_{tenor}");
            let swap = MakeOvernightIndexSwap::<f64>::new(
                MarketIndex::SOFR,
                reference,
                Period::from_str(tenor).unwrap(),
                0.0,
            )
            .build()
            .unwrap();
            let annuity: f64 = swap
                .fixed_leg()
                .cashflows()
                .iter()
                .map(|cashflow| {
                    let CashflowType::FixedRateCoupon(coupon) = cashflow else {
                        panic!("expected fixed coupon")
                    };
                    coupon
                        .rate()
                        .day_counter()
                        .year_fraction(coupon.accrual_start_date(), coupon.accrual_end_date())
                        * discount(coupon.payment_date())
                })
                .sum();
            let floating_pv: f64 = swap
                .floating_leg()
                .cashflows()
                .iter()
                .map(|cashflow| {
                    let CashflowType::FloatingRateCoupon(coupon) = cashflow else {
                        panic!("expected overnight coupon")
                    };
                    (discount(coupon.accrual_start_date()) / discount(coupon.accrual_end_date())
                        - 1.0)
                        * discount(coupon.payment_date())
                })
                .sum();
            selector.add(&identifier, floating_pv / annuity);
            identifiers.push(identifier);
        }
        let mut config = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual365,
            Interpolator::LogLinear,
            true,
            identifiers,
        );
        config.resolve(&selector, Level::Mid, None).unwrap();
        let dates = config.pillar_dates();
        let curves = MultiCurveBootstrapper::new(vec![config], default_policy())
            .bootstrap(&selector, Level::Mid)
            .unwrap();
        let curve = curves[&MarketIndex::SOFR].curve();
        for date in dates {
            assert!((curve.discount_factor(date).unwrap().value() - discount(date)).abs() < 1e-10);
        }
    }

    #[test]
    fn bootstrap_price_anchored_bond() -> Result<()> {
        let corporate = MarketIndex::Other("CORP".into());
        let quote_id = "FixedRateBond_USD_OTHER:CORP_2Y_Semiannual_0.04_AnchorPrice";
        let mut selector = MapSelector::new(rd());
        selector.add(quote_id, 99.0);

        let spec = CurveConfiguration::new(
            corporate.clone(),
            DayCounter::ActualActual,
            Interpolator::LogLinear,
            true,
            vec![quote_id.into()],
        );

        let result = MultiCurveBootstrapper::new(vec![spec], default_policy())
            .bootstrap(&selector, Level::Mid)?;
        let curve = result[&corporate].curve();
        let df = curve.discount_factor(Date::new(2026, 6, 1))?.value();
        assert!(df > 0.0 && df < 1.0);
        Ok(())
    }

    #[test]
    fn bootstrap_yield_anchored_bond() -> Result<()> {
        let corporate = MarketIndex::Other("CORP".into());
        let quote_id = "FixedRateBond_USD_OTHER:CORP_2Y_Semiannual_0.04_AnchorYield";
        let mut selector = MapSelector::new(rd());
        selector.add(quote_id, 0.05);

        let spec = CurveConfiguration::new(
            corporate.clone(),
            DayCounter::ActualActual,
            Interpolator::LogLinear,
            true,
            vec![quote_id.into()],
        );

        let result = MultiCurveBootstrapper::new(vec![spec], default_policy())
            .bootstrap(&selector, Level::Mid)?;
        let df = result[&corporate]
            .curve()
            .discount_factor(Date::new(2026, 6, 1))?
            .value();
        assert!(df > 0.0 && df < 1.0);
        Ok(())
    }

    #[test]
    fn bootstrap_deposits_and_swaps() -> Result<()> {
        let mut selector = MapSelector::new(rd());
        selector.add("FixedRateDeposit_USD_SOFR_3M", 0.05);
        selector.add("FixedRateDeposit_USD_SOFR_6M", 0.051);
        selector.add("OIS_USD_SOFR_1Y", 0.048);
        selector.add("OIS_USD_SOFR_2Y", 0.045);

        let spec = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![
                "FixedRateDeposit_USD_SOFR_3M".into(),
                "FixedRateDeposit_USD_SOFR_6M".into(),
                "OIS_USD_SOFR_1Y".into(),
                "OIS_USD_SOFR_2Y".into(),
            ],
        );

        let bootstrapper = MultiCurveBootstrapper::new(vec![spec], default_policy());
        let result = bootstrapper.bootstrap(&selector, Level::Mid)?;

        let curve = result[&MarketIndex::SOFR].curve();

        // DFs should be monotonically decreasing for positive rates.
        let dates = [
            Date::new(2024, 9, 1),
            Date::new(2024, 12, 1),
            Date::new(2025, 6, 1),
            Date::new(2026, 6, 1),
        ];
        let mut prev_df = 1.0;
        for d in &dates {
            let df = curve.discount_factor(*d)?.value();
            assert!(df < prev_df, "DF at {d} should be < previous DF");
            assert!(df > 0.0, "DF should be positive");
            prev_df = df;
        }
        Ok(())
    }

    #[test]
    fn bootstrap_result_has_ift_sensitivities() -> Result<()> {
        let mut selector = MapSelector::new(rd());
        selector.add("FixedRateDeposit_USD_SOFR_3M", 0.05);
        selector.add("OIS_USD_SOFR_1Y", 0.048);

        let spec = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![
                "FixedRateDeposit_USD_SOFR_3M".into(),
                "OIS_USD_SOFR_1Y".into(),
            ],
        );

        let bootstrapper = MultiCurveBootstrapper::new(vec![spec], default_policy());
        let result = bootstrapper.bootstrap(&selector, Level::Mid)?;

        let elem = &result[&MarketIndex::SOFR];
        let curve = elem.curve();
        let ift = curve.ift_sensitivities();
        assert!(ift.is_some(), "IFT sensitivities should be present");

        let sens = ift.unwrap();
        assert_eq!(sens.len(), 2, "Should have 2 pillar rows");
        assert_eq!(sens[0].len(), 2, "Should have 2 quote columns");
        Ok(())
    }

    #[test]
    fn bootstrap_missing_quote_errors() {
        let selector = MapSelector::new(rd());
        // Not adding any quotes to the selector.

        let spec = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec!["OIS_USD_SOFR_1Y".into()],
        );

        let bootstrapper = MultiCurveBootstrapper::new(vec![spec], default_policy());
        let result = bootstrapper.bootstrap(&selector, Level::Mid);
        assert!(result.is_err());
    }

    #[test]
    fn bootstrap_basis_swap_two_curves() -> Result<()> {
        let mut selector = MapSelector::new(rd());
        // SOFR curve pillars
        selector.add("FixedRateDeposit_USD_SOFR_6M", 0.05);
        selector.add("OIS_USD_SOFR_1Y", 0.048);
        // TermSOFR3m curve via basis swap
        selector.add("BasisSwap_USD_SOFR_TermSOFR3m_1Y", 0.001);

        let sofr_spec = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![
                "FixedRateDeposit_USD_SOFR_6M".into(),
                "OIS_USD_SOFR_1Y".into(),
            ],
        );
        let term_spec = CurveConfiguration::new(
            MarketIndex::TermSOFR3m,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec!["BasisSwap_USD_SOFR_TermSOFR3m_1Y".into()],
        );

        let bootstrapper =
            MultiCurveBootstrapper::new(vec![sofr_spec, term_spec], default_policy());
        let result = bootstrapper.bootstrap(&selector, Level::Mid)?;

        assert!(result.contains_key(&MarketIndex::SOFR));
        assert!(result.contains_key(&MarketIndex::TermSOFR3m));

        // TermSOFR3m curve should produce valid DFs.
        let term_curve = result[&MarketIndex::TermSOFR3m].curve();
        let df = term_curve.discount_factor(Date::new(2025, 6, 1))?.value();
        assert!(df > 0.0 && df < 1.0);
        Ok(())
    }

    #[test]
    fn bootstrap_fx_forward_cross_currency_missing_fx() -> Result<()> {
        let mut selector = MapSelector::new(rd());
        // USD SOFR curve
        selector.add("FixedRateDeposit_USD_SOFR_6M", 0.05);
        selector.add("OIS_USD_SOFR_1Y", 0.048);
        // EUR collateral curve via FX forward points
        selector.add("FxForward_EURUSD_6M_AnchorForwardPoints", 0.005);
        selector.add("FxForward_EURUSD_1Y_AnchorForwardPoints", 0.008);

        let sofr_spec = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![
                "FixedRateDeposit_USD_SOFR_6M".into(),
                "OIS_USD_SOFR_1Y".into(),
            ],
        );
        let collateral_spec = CurveConfiguration::new(
            MarketIndex::Collateral(Currency::EUR, Currency::USD),
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![
                "FxForward_EURUSD_6M_AnchorForwardPoints".into(),
                "FxForward_EURUSD_1Y_AnchorForwardPoints".into(),
            ],
        );

        let bootstrapper =
            MultiCurveBootstrapper::new(vec![sofr_spec, collateral_spec], default_policy());
        assert!(bootstrapper.bootstrap(&selector, Level::Mid).is_err());
        Ok(())
    }

    #[test]
    fn bootstrap_fx_forward_cross_currency() -> Result<()> {
        let mut selector = MapSelector::new(rd());
        // USD SOFR curve
        selector.add("FixedRateDeposit_USD_SOFR_6M", 0.05);
        selector.add("OIS_USD_SOFR_1Y", 0.048);
        // EUR collateral curve via FX forward points
        selector.add("FxForward_EURUSD_6M_AnchorForwardPoints", 0.005);
        selector.add("FxForward_EURUSD_1Y_AnchorForwardPoints", 0.008);

        let sofr_spec = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![
                "FixedRateDeposit_USD_SOFR_6M".into(),
                "OIS_USD_SOFR_1Y".into(),
            ],
        );
        let collateral_spec = CurveConfiguration::new(
            MarketIndex::Collateral(Currency::EUR, Currency::USD),
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![
                "FxForward_EURUSD_6M_AnchorForwardPoints".into(),
                "FxForward_EURUSD_1Y_AnchorForwardPoints".into(),
            ],
        );

        let mut fx_store = FxStore::new();
        fx_store.add_fx_rate(Currency::USD, Currency::EUR, Recorded::new(1.08));

        let bootstrapper =
            MultiCurveBootstrapper::new(vec![sofr_spec, collateral_spec], default_policy())
                .with_fx_store(fx_store);
        let result = bootstrapper.bootstrap(&selector, Level::Mid)?;

        assert!(result.contains_key(&MarketIndex::SOFR));
        assert!(result.contains_key(&MarketIndex::Collateral(Currency::EUR, Currency::USD)));

        let coll_curve = result[&MarketIndex::Collateral(Currency::EUR, Currency::USD)].curve();
        let df = coll_curve.discount_factor(Date::new(2025, 6, 1))?.value();
        assert!(df > 0.0 && df < 1.5, "Collateral DF should be reasonable");
        Ok(())
    }

    #[test]
    fn bootstrap_fx_forward_cross_currency_inverse_parity() -> Result<()> {
        let mut selector = MapSelector::new(rd());
        // USD SOFR curve
        selector.add("FixedRateDeposit_USD_SOFR_6M", 0.05);
        selector.add("OIS_USD_SOFR_1Y", 0.048);
        // EUR collateral curve via FX forward points
        selector.add("FxForward_EURUSD_6M_AnchorForwardPoints", 0.005);
        selector.add("FxForward_EURUSD_1Y_AnchorForwardPoints", 0.008);

        let sofr_spec = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![
                "FixedRateDeposit_USD_SOFR_6M".into(),
                "OIS_USD_SOFR_1Y".into(),
            ],
        );
        let collateral_spec = CurveConfiguration::new(
            MarketIndex::Collateral(Currency::EUR, Currency::USD),
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec![
                "FxForward_EURUSD_6M_AnchorForwardPoints".into(),
                "FxForward_EURUSD_1Y_AnchorForwardPoints".into(),
            ],
        );

        let mut fx_store = FxStore::new();
        fx_store.add_fx_rate(Currency::EUR, Currency::USD, Recorded::new(1.0 / 1.08));
        fx_store.add_fx_rate(Currency::CLP, Currency::USD, Recorded::new(900.0));

        let bootstrapper =
            MultiCurveBootstrapper::new(vec![sofr_spec, collateral_spec], default_policy())
                .with_fx_store(fx_store);
        let result = bootstrapper.bootstrap(&selector, Level::Mid)?;

        assert!(result.contains_key(&MarketIndex::SOFR));
        assert!(result.contains_key(&MarketIndex::Collateral(Currency::EUR, Currency::USD)));

        let coll_curve = result[&MarketIndex::Collateral(Currency::EUR, Currency::USD)].curve();
        let df = coll_curve.discount_factor(Date::new(2025, 6, 1))?.value();
        assert!(df > 0.0 && df < 1.5, "Collateral DF should be reasonable");
        Ok(())
    }

    #[test]
    fn bootstrap_rate_futures() -> Result<()> {
        let mut selector = MapSelector::new(rd());
        selector.add("Future_USD_SOFR_U4", 95.0);
        selector.add("Future_USD_SOFR_Z4", 95.5);

        let spec = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            vec!["Future_USD_SOFR_U4".into(), "Future_USD_SOFR_Z4".into()],
        );

        let bootstrapper = MultiCurveBootstrapper::new(vec![spec], default_policy());
        let result = bootstrapper.bootstrap(&selector, Level::Mid)?;

        assert!(result.contains_key(&MarketIndex::SOFR));
        let curve = result[&MarketIndex::SOFR].curve();
        let df = curve.discount_factor(Date::new(2024, 12, 18))?.value();
        assert!(df > 0.0 && df < 1.0);
        Ok(())
    }

    #[test]
    fn bootstrap_reprices_inputs() -> Result<()> {
        let mut selector = MapSelector::new(rd());
        let rates = [
            ("FixedRateDeposit_USD_SOFR_3M", 0.05),
            ("FixedRateDeposit_USD_SOFR_6M", 0.051),
            ("OIS_USD_SOFR_1Y", 0.048),
        ];
        for (id, rate) in &rates {
            selector.add(id, *rate);
        }

        let spec = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
            rates.iter().map(|(id, _)| (*id).into()).collect(),
        );

        let bootstrapper = MultiCurveBootstrapper::new(vec![spec], default_policy());
        let result = bootstrapper.bootstrap(&selector, Level::Mid)?;

        // The curve should have pillar labels matching the input quotes.
        let elem = &result[&MarketIndex::SOFR];
        let curve = elem.curve();
        let nodes = curve.nodes();
        assert!(nodes.is_some(), "Nodes should be available");
        let nodes = nodes.unwrap();
        // reference_date + 3 pillars = 4 nodes
        assert_eq!(nodes.len(), 4);
        // All DFs should be in (0, 1) for positive rates.
        for (_date, df) in &nodes {
            assert!(df.value() > 0.0 && df.value() <= 1.0);
        }
        Ok(())
    }
}
