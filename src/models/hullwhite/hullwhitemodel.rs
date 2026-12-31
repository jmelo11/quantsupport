use crate::{
    ad::scalar::Scalar,
    math::probability::normcdf::norm_cdf,
    models::{
        hullwhite::hullwhitecalibration::{
            HullWhiteCalibrationQuality, HullWhiteTimeDependentVolatility,
        },
        pathgeneratormodel::PathGeneratorModel,
    },
    rates::yieldtermstructure::interestratestermstructure::InterestRatesTermStructure,
    utils::errors::{QSError, Result},
};

// Width in model years used to estimate instantaneous forwards and their slope.
const FORWARD_DIFFERENCE_STEP: f64 = 1.0 / 365.0;

/// One-factor Hull–White model for bond and option prices and simulated short rates.
///
/// `alpha` is mean reversion in inverse years. Method times are year fractions
/// from the input curve's reference date; `sigma` is absolute short-rate
/// volatility in decimal-rate units per square-root year (`0.01` means 100 bp).
/// Bond prices are per unit principal and caplet/floorlet prices per unit
/// notional. Explicit `sigma` arguments select constant-volatility analytic
/// formulas independently of the stored path-generation volatility schedule.
///
/// These low-level constructors do not validate numerical domains. Use finite
/// positive `alpha`: several formulas divide by it and do not implement its
/// zero limit. Bond-option formulas also require positive option time,
/// volatility, and bond strike; zero-variance intrinsic-value limits are not
/// handled here. The separate
/// [`LGMRateModel`](crate::models::lgm::lgmcomponents::LGMRateModel) supports
/// zero mean reversion.
///
/// [`PathGeneratorModel::generate`] uses exact Gaussian transitions, including
/// the zero mean-reversion limit. The short rate is the Gaussian state plus
/// the initial forward and the covariance of the state with its time integral.
/// The forward is estimated over a 1/365-year interval on the input curve.
pub struct HullWhite<'a, T: Scalar> {
    /// Mean-reversion speed.
    alpha: T,
    curve: &'a dyn InterestRatesTermStructure<T>,
    calibration_quality: Option<HullWhiteCalibrationQuality>,
    vol_func: Option<HullWhiteTimeDependentVolatility<T>>,
}

impl<'a, T: Scalar> HullWhite<'a, T> {
    /// Borrows an initial discount curve and stores unvalidated mean reversion.
    ///
    /// No volatility schedule is installed. Calibrate the model or use
    /// [`Self::with_constant_volatility`] before generating paths.
    #[must_use]
    pub fn new(alpha: T, curve: &'a dyn InterestRatesTermStructure<T>) -> Self {
        Self {
            alpha,
            curve,
            calibration_quality: None,
            vol_func: None,
        }
    }

    /// Returns the mean-reversion speed.
    #[must_use]
    pub const fn alpha(&self) -> T {
        self.alpha
    }

    /// Returns a reference to the domestic discount curve.
    #[must_use]
    pub fn curve(&self) -> &dyn InterestRatesTermStructure<T> {
        self.curve
    }

    /// Returns the time-dependent volatility function.
    #[must_use]
    pub const fn vol_func(&self) -> Option<&HullWhiteTimeDependentVolatility<T>> {
        self.vol_func.as_ref()
    }

    /// Returns the calibration quality.
    #[must_use]
    pub fn calibration_quality(&self) -> Option<HullWhiteCalibrationQuality> {
        self.calibration_quality.clone()
    }

    /// Replaces the calibrated volatility function and its quality report together.
    pub fn set_calibration_result(
        &mut self,
        volatility: HullWhiteTimeDependentVolatility<T>,
        quality: HullWhiteCalibrationQuality,
    ) {
        self.vol_func = Some(volatility);
        self.calibration_quality = Some(quality);
    }
}

impl HullWhite<'_, f64> {
    /// Sets a flat absolute short-rate volatility for path generation.
    ///
    /// `sigma` is in decimal-rate units per square-root year, not a Black
    /// relative volatility. This setter does not validate its value.
    #[must_use]
    pub fn with_constant_volatility(mut self, sigma: f64) -> Self {
        self.vol_func = Some(HullWhiteTimeDependentVolatility::new(vec![(0.0, sigma)]));
        self
    }

    /// Computes `B(t,T) = (1 - exp(-alpha*(T-t))) / alpha`.
    #[allow(non_snake_case)]
    #[must_use]
    pub fn B(&self, t: f64, T: f64) -> f64 {
        (1.0 - (-self.alpha * (T - t)).exp()) / self.alpha
    }

    /// Computes `A(t,T)` for the affine ZCB price `P(t,T|r_t) = A(t,T) * exp(-B(t,T)*r_t)`.
    ///
    /// # Errors
    /// Returns an error if discount factor lookup fails.
    #[allow(non_snake_case)]
    pub fn A(
        &self,
        t: f64,
        T: f64,
        sigma: f64,
        curve: &dyn InterestRatesTermStructure<f64>,
    ) -> Result<f64> {
        let b = self.B(t, T);
        let p_0_t = curve.discount_factor_from_time(t)?;
        let p_0_T = curve.discount_factor_from_time(T)?;

        let h = FORWARD_DIFFERENCE_STEP;
        let p_0_t_h = curve.discount_factor_from_time(t + h)?;
        let f_0_t = -(p_0_t_h / p_0_t).ln() / h;

        let ln_a = (sigma * sigma / (4.0 * self.alpha) * (1.0 - (-2.0 * self.alpha * t).exp()) * b)
            .mul_add(-b, b.mul_add(f_0_t, (p_0_T / p_0_t).ln()));
        Ok(ln_a.exp())
    }

    /// Returns the price of a zero-coupon bond at time `t` maturing at `T`
    /// given the short rate `r_t`, using the provided discount curve.
    ///
    /// # Errors
    /// Returns an error if discount factor lookup fails.
    #[allow(non_snake_case)]
    pub fn zcb_price(
        &self,
        r_t: f64,
        t: f64,
        T: f64,
        sigma: f64,
        curve: &dyn InterestRatesTermStructure<f64>,
    ) -> Result<f64> {
        let a = self.A(t, T, sigma, curve)?;
        Ok(a * (-self.B(t, T) * r_t).exp())
    }

    /// ZCB price volatility used in the Jamshidian caplet / swaption formula.
    #[allow(non_snake_case)]
    #[must_use]
    pub fn zcb_price_volatility(&self, sigma: f64, t: f64, T: f64) -> f64 {
        let b = self.B(t, T);
        sigma * b * ((1.0 - (-2.0 * self.alpha * t).exp()) / (2.0 * self.alpha)).sqrt()
    }

    /// Approximates the drift function theta(t) from the initial curve.
    ///
    /// Uses a fixed `1/365`-year finite-difference increment. Curve coverage is
    /// required through `t + 1/365`, and through `t + 2/365` near the origin.
    ///
    /// # Errors
    /// Returns an error if discount factor lookup fails.
    #[allow(clippy::similar_names)]
    pub fn theta(
        &self,
        t: f64,
        sigma: f64,
        curve: &dyn InterestRatesTermStructure<f64>,
    ) -> Result<f64> {
        let alpha = self.alpha;
        let h = FORWARD_DIFFERENCE_STEP;

        let df_t = curve.discount_factor_from_time(t)?;
        let df_plus = curve.discount_factor_from_time(t + h)?;
        let f_fwd = -(df_plus / df_t).ln() / h;

        let f_deriv = if t > h {
            let df_minus = curve.discount_factor_from_time(t - h)?;
            let f_bwd = -(df_t / df_minus).ln() / h;
            (f_fwd - f_bwd) / h
        } else {
            // Forward difference for small t.
            let df_plus2 = curve.discount_factor_from_time(2.0f64.mul_add(h, t))?;
            let f_fwd2 = -(df_plus2 / df_plus).ln() / h;
            (f_fwd2 - f_fwd) / h
        };

        Ok((sigma * sigma / (2.0 * alpha)).mul_add(
            1.0 - (-2.0 * alpha * t).exp(),
            alpha.mul_add(f_fwd, f_deriv),
        ))
    }

    /// Conditional variance of the short rate: `Var_t(r_T)` = σ²(1 − e^{−2α(T−t)}) / (2α).
    #[allow(non_snake_case)]
    #[must_use]
    pub fn short_rate_variance(&self, t: f64, T: f64, sigma: f64) -> f64 {
        sigma * sigma * (1.0 - (-2.0 * self.alpha * (T - t)).exp()) / (2.0 * self.alpha)
    }

    /// Price of a zero-coupon bond put at time 0:
    ///   Put(0; `T_opt`, `T_bond`, X) = `X·P(0,T_opt)·Φ(−d₂)` − `P(0,T_bond)·Φ(−d₁)`
    /// where `σ_P` = `σ·B(T_opt,T_bond)·√((1−e^{−2αT_opt})/(2α))`.
    ///
    /// # Errors
    /// Returns an error if discount factor lookup fails.
    #[allow(non_snake_case)]
    pub fn bond_put_price(
        &self,
        t_option: f64,
        t_bond: f64,
        strike_bond: f64,
        sigma: f64,
        curve: &dyn InterestRatesTermStructure<f64>,
    ) -> Result<f64> {
        let p_0_t = curve.discount_factor_from_time(t_option)?;
        let p_0_s = curve.discount_factor_from_time(t_bond)?;
        let sigma_p = self.zcb_price_volatility(sigma, t_option, t_bond);
        let d1 = (0.5 * sigma_p).mul_add(sigma_p, (p_0_s / (strike_bond * p_0_t)).ln()) / sigma_p;
        let d2 = d1 - sigma_p;
        Ok((strike_bond * p_0_t).mul_add(norm_cdf(-d2), -(p_0_s * norm_cdf(-d1))))
    }

    /// Price of a zero-coupon bond call at time 0:
    ///   Call(0; `T_opt`, `T_bond`, X) = `P(0,T_bond)·Φ(d₁)` − `X·P(0,T_opt)·Φ(d₂)`
    ///
    /// # Errors
    /// Returns an error if discount factor lookup fails.
    #[allow(non_snake_case)]
    pub fn bond_call_price(
        &self,
        t_option: f64,
        t_bond: f64,
        strike_bond: f64,
        sigma: f64,
        curve: &dyn InterestRatesTermStructure<f64>,
    ) -> Result<f64> {
        let p_0_t = curve.discount_factor_from_time(t_option)?;
        let p_0_s = curve.discount_factor_from_time(t_bond)?;
        let sigma_p = self.zcb_price_volatility(sigma, t_option, t_bond);
        let d1 = (0.5 * sigma_p).mul_add(sigma_p, (p_0_s / (strike_bond * p_0_t)).ln()) / sigma_p;
        let d2 = d1 - sigma_p;
        Ok(p_0_s.mul_add(norm_cdf(d1), -(strike_bond * p_0_t * norm_cdf(d2))))
    }

    /// Caplet price under the Hull-White model at time 0.
    ///
    /// Uses the bond-option representation:
    ///   Caplet(0) = (1 + δK) · BondPut(0; T, S, X)
    /// where T = reset date (option expiry), S = T + δ (payment date),
    /// δ = S − T (accrual period), K = strike rate, X = 1/(1+δK).
    ///
    /// # Errors
    /// Returns an error if the underlying bond put pricing fails.
    #[allow(non_snake_case)]
    pub fn caplet_price(
        &self,
        strike: f64,
        t: f64,
        S: f64,
        sigma: f64,
        curve: &dyn InterestRatesTermStructure<f64>,
    ) -> Result<f64> {
        let tau = S - t;
        let x = 1.0 / tau.mul_add(strike, 1.0);
        let put = self.bond_put_price(t, S, x, sigma, curve)?;
        Ok(tau.mul_add(strike, 1.0) * put)
    }

    /// Floorlet price under the Hull-White model at time 0.
    ///
    /// Uses the bond-option representation:
    ///   Floorlet(0) = (1 + δK) · BondCall(0; T, S, X)
    /// where X = 1/(1+δK).
    ///
    /// # Errors
    /// Returns an error if the underlying bond call pricing fails.
    #[allow(non_snake_case)]
    pub fn floorlet_price(
        &self,
        strike: f64,
        t: f64,
        S: f64,
        sigma: f64,
        curve: &dyn InterestRatesTermStructure<f64>,
    ) -> Result<f64> {
        let tau = S - t;
        let x = 1.0 / tau.mul_add(strike, 1.0);
        let call = self.bond_call_price(t, S, x, sigma, curve)?;
        Ok(tau.mul_add(strike, 1.0) * call)
    }

    /// Swaption price via Jamshidian decomposition.
    ///
    /// For a payer swaption on a swap with fixed rate K, payment dates
    /// `swap_schedule[0..n]`, and accrual fractions `tau_i`, the price
    /// is decomposed into a portfolio of zero-coupon bond options:
    ///   Swaption(0) = Σ `c_i` · BondPut(0; `T_opt`, `T_i`, `X_i`)
    /// where `X_i` = `P(T_opt`, `T_i` | r*) via the critical short rate r*
    /// that makes the swap value zero.
    ///
    /// # Errors
    /// Returns an error when a discount-factor lookup in the final bond-option
    /// valuation fails. The critical-rate search expands a bracket and takes
    /// 200 bisection steps without reporting a convergence status; failed curve
    /// lookups inside its objective are replaced by zero. Callers must ensure
    /// admissible cashflows and complete curve coverage. An empty schedule
    /// returns zero.
    #[allow(non_snake_case)]
    pub fn swaption_price(
        &self,
        strike: f64,
        t_option: f64,
        swap_schedule: &[(f64, f64)],
        sigma: f64,
        curve: &dyn InterestRatesTermStructure<f64>,
    ) -> Result<f64> {
        // swap_schedule: Vec of (payment_time, accrual_fraction)
        // Step 1: find r* such that sum_i c_i P(t_opt, T_i | r*) = 1
        //   where c_i = tau_i * K for i < n, c_n = 1 + tau_n * K
        let n = swap_schedule.len();
        if n == 0 {
            return Ok(0.0);
        }

        let mut cashflows = Vec::with_capacity(n);
        for (i, &(t_i, tau_i)) in swap_schedule.iter().enumerate() {
            let c = if i == n - 1 {
                tau_i.mul_add(strike, 1.0)
            } else {
                tau_i * strike
            };
            cashflows.push((t_i, c));
        }

        // Bisection to find r* such that sum c_i A(t,T_i) exp(-B(t,T_i) r*) = 1.
        // The objective is monotone decreasing in r, so first expand the
        // bracket until it contains the root (extreme trial sigmas during
        // calibration can push r* far outside a fixed interval).
        let eval = |r: f64| -> f64 {
            cashflows
                .iter()
                .map(|&(t_i, c_i)| {
                    let a = self.A(t_option, t_i, sigma, curve).unwrap_or(0.0);
                    c_i * a * (-self.B(t_option, t_i) * r).exp()
                })
                .sum()
        };
        let mut lo = -0.5_f64;
        let mut hi = 0.5_f64;
        for _ in 0..60 {
            if eval(lo) >= 1.0 {
                break;
            }
            lo *= 2.0;
        }
        for _ in 0..60 {
            if eval(hi) <= 1.0 {
                break;
            }
            hi *= 2.0;
        }
        for _ in 0..200 {
            let mid = f64::midpoint(lo, hi);
            if eval(mid) > 1.0 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let r_star = f64::midpoint(lo, hi);

        // Step 2: compute bond option strikes X_i = P(t_opt, T_i | r*)
        // and sum up the bond puts
        let mut total = 0.0;
        for &(t_i, c_i) in &cashflows {
            let x_i =
                self.A(t_option, t_i, sigma, curve)? * (-self.B(t_option, t_i) * r_star).exp();
            total = f64::mul_add(
                c_i,
                self.bond_put_price(t_option, t_i, x_i, sigma, curve)?,
                total,
            );
        }
        Ok(total)
    }

    /// Computes the instantaneous forward rate f(0,t) from the discount curve
    /// via finite differences.
    fn forward_rate_from_curve(&self, t: f64) -> Result<f64> {
        let h = FORWARD_DIFFERENCE_STEP;
        let df_t = self.curve.discount_factor_from_time(t)?;
        let df_plus = self.curve.discount_factor_from_time(t + h)?;
        Ok(-(df_plus / df_t).ln() / h)
    }

    fn path_schedule(
        &self,
        times: &[f64],
        draws: &[f64],
    ) -> Result<&HullWhiteTimeDependentVolatility<f64>> {
        if !self.alpha.is_finite() || self.alpha < 0.0 {
            return Err(QSError::InvalidValueErr(
                "Hull-White path generation requires finite, nonnegative mean reversion".into(),
            ));
        }
        if times.iter().any(|time| !time.is_finite() || *time < 0.0)
            || !times.is_sorted()
            || draws.iter().any(|draw| !draw.is_finite())
        {
            return Err(QSError::InvalidValueErr(
                "Hull-White paths require finite draws and finite, nonnegative, ordered times"
                    .into(),
            ));
        }
        let schedule = self.vol_func().ok_or_else(|| {
            QSError::InvalidValueErr("Hull-White volatility schedule is missing".into())
        })?;
        if !schedule.iter().is_sorted_by(|left, right| left.0 < right.0)
            || schedule.iter().any(|&(time, vol)| {
                !time.is_finite() || time < 0.0 || !vol.is_finite() || vol < 0.0
            })
        {
            return Err(QSError::InvalidValueErr(
                "Hull-White volatility times must increase, and times and volatilities must be finite and nonnegative".into(),
            ));
        }

        Ok(schedule)
    }
}

/// Unconditional moments of the Gaussian state x and its time integral.
/// The covariance is the deterministic adjustment to the initial forward.
#[derive(Default)]
struct PathMoments {
    state_variance: f64,
    integral_covariance: f64,
}

impl PathMoments {
    /// Advance over one constant-volatility segment. The innovation variance
    /// starts at zero at each observation, while the two path moments persist.
    fn advance(&mut self, alpha: f64, duration: f64, sigma: f64, innovation_variance: f64) -> f64 {
        let exponent = -alpha * duration;
        let decay = exponent.exp();
        let loading = if alpha == 0.0 {
            duration
        } else {
            -exponent.exp_m1() / alpha
        };
        // Integral of exp(-2 a u) from zero to duration, including the a=0 limit.
        let noise_variance = sigma * sigma * loading * 0.5 * (1.0 + decay);
        let squared_decay = decay * decay;

        // The old state contributes B times itself to the integrated rate.
        // The covariance of the two new noises is sigma² B² / 2.
        let carried = loading.mul_add(self.state_variance, self.integral_covariance);
        self.integral_covariance = decay.mul_add(carried, 0.5 * (sigma * loading).powi(2));
        self.state_variance = squared_decay.mul_add(self.state_variance, noise_variance);
        squared_decay.mul_add(innovation_variance, noise_variance)
    }
}

impl PathGeneratorModel<f64> for HullWhite<'_, f64> {
    /// Simulates short rates at nondecreasing year fractions under the risk-neutral measure.
    ///
    /// Each standard-normal draw drives the exact Gaussian transition since
    /// the preceding observation. Volatility changes inside that interval
    /// contribute to its conditional variance without requiring extra draws.
    /// A draw at a repeated time has no effect. The forward rate uses the
    /// curve through one day beyond the final observation.
    ///
    /// # Errors
    /// Rejects inconsistent buffer lengths, invalid grids, nonfinite draws,
    /// negative or nonfinite mean reversion and invalid volatility schedules.
    /// Also propagates errors from the discount curve.
    fn generate(&self, times: &[f64], draws: &[f64], scenario: &mut [f64]) -> Result<()> {
        if times.len() != draws.len() || times.len() != scenario.len() {
            return Err(QSError::InvalidValueErr(
                "times, draws, and scenario must have the same length".into(),
            ));
        }
        let schedule = self.path_schedule(times, draws)?;
        let mut changes = schedule.iter().copied().peekable();
        let (_, mut sigma) = changes.next().ok_or_else(|| {
            QSError::InvalidValueErr("Hull-White volatility schedule is empty".into())
        })?;
        let mut moments = PathMoments::default();
        let mut state = 0.0;
        let mut previous = 0.0;
        for ((&time, &draw), rate) in times.iter().zip(draws).zip(scenario) {
            let mut start = previous;
            let mut variance = 0.0;
            // A knot at the observation closes the old interval. The next
            // volatility applies only to time elapsed after that knot.
            while let Some((knot, next_sigma)) = changes.next_if(|&(knot, _)| knot <= time) {
                variance = moments.advance(self.alpha, knot - start, sigma, variance);
                start = knot;
                sigma = next_sigma;
            }
            variance = moments.advance(self.alpha, time - start, sigma, variance);
            let decay = (-self.alpha * (time - previous)).exp();
            state = decay.mul_add(state, draw * variance.sqrt());
            *rate = self.forward_rate_from_curve(time)? + moments.integral_covariance + state;
            previous = time;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rand::{rngs::StdRng, SeedableRng};

    use super::HullWhite;
    use crate::{
        math::{interpolation::interpolator::Interpolator, random::fill_std_normal},
        models::{
            brownianmotion::brownianmotionmodel::BrownianMotion,
            hullwhite::hullwhitecalibration::HullWhiteTimeDependentVolatility,
            lgm::lgmcomponents::LGMRateModel, pathgeneratormodel::PathGeneratorModel,
        },
        rates::yieldtermstructure::{
            discounttermstructure::DiscountTermStructure,
            interestratestermstructure::InterestRatesTermStructure,
        },
        time::{date::Date, daycounter::DayCounter, enums::TimeUnit, period::Period},
        utils::errors::{QSError, Result},
        volatility::volatilitysource::ConstantVolatility,
    };

    const RATE: f64 = 0.03;
    const ALPHA: f64 = 0.1;
    const SIGMA: f64 = 0.01;

    /// Flat continuously-compounded curve; log-linear interpolation makes the
    /// discount factors exact at every time.
    fn flat_curve() -> Result<DiscountTermStructure<f64>> {
        let reference_date = Date::new(2025, 1, 2);
        let dc = DayCounter::Actual365;
        let dates = vec![
            reference_date,
            reference_date + Period::new(1, TimeUnit::Years),
            reference_date + Period::new(40, TimeUnit::Years),
        ];
        let dfs: Vec<f64> = dates
            .iter()
            .map(|d| (-RATE * dc.year_fraction(reference_date, *d)).exp())
            .collect();
        DiscountTermStructure::<f64>::new(dates, dfs, dc, Interpolator::LogLinear, true)
    }

    #[test]
    fn zcb_price_reproduces_curve_at_time_zero() -> Result<()> {
        // P(0,T | r_0 = f(0,0)) must reproduce the input curve for any sigma.
        let curve = flat_curve()?;
        let hw = HullWhite::new(ALPHA, &curve);
        for t_bond in [0.25, 1.0, 5.0, 20.0] {
            for sigma in [1e-6, SIGMA, 0.05] {
                let model_df = hw.zcb_price(RATE, 0.0, t_bond, sigma, &curve)?;
                let curve_df = curve.discount_factor_from_time(t_bond)?;
                assert!(
                    (model_df - curve_df).abs() < 1e-10,
                    "P(0,{t_bond}) mismatch: model {model_df} vs curve {curve_df} (sigma {sigma})"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn bond_call_put_parity() -> Result<()> {
        // Call - Put = P(0,S) - X * P(0,T) for all strikes and maturities.
        let curve = flat_curve()?;
        let hw = HullWhite::new(ALPHA, &curve);
        for (t_option, t_bond) in [(0.5, 0.75), (1.0, 2.0), (5.0, 10.0)] {
            for strike_bond in [0.5, 0.9, 0.99, 1.1] {
                let call = hw.bond_call_price(t_option, t_bond, strike_bond, SIGMA, &curve)?;
                let put = hw.bond_put_price(t_option, t_bond, strike_bond, SIGMA, &curve)?;
                let p_s = curve.discount_factor_from_time(t_bond)?;
                let p_t = curve.discount_factor_from_time(t_option)?;
                assert!(
                    (call - put - strike_bond.mul_add(-p_t, p_s)).abs() < 1e-14,
                    "parity violated at T_opt={t_option}, T_bond={t_bond}, X={strike_bond}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn caplet_floorlet_parity_matches_fra_value() -> Result<()> {
        // Caplet - Floorlet = discounted FRA payoff df(S) * tau * (fwd - K).
        let curve = flat_curve()?;
        let hw = HullWhite::new(ALPHA, &curve);
        for (t, s) in [(0.5, 0.75), (2.0, 2.5), (10.0, 11.0)] {
            let tau = s - t;
            let df_t = curve.discount_factor_from_time(t)?;
            let df_s = curve.discount_factor_from_time(s)?;
            let fwd = (df_t / df_s - 1.0) / tau;
            for strike in [0.5 * fwd, fwd, 2.0 * fwd] {
                let caplet = hw.caplet_price(strike, t, s, SIGMA, &curve)?;
                let floorlet = hw.floorlet_price(strike, t, s, SIGMA, &curve)?;
                let fra = df_s * tau * (fwd - strike);
                assert!(
                    (caplet - floorlet - fra).abs() < 1e-13,
                    "parity violated at t={t}, S={s}, K={strike}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn caplet_boundary_conditions_and_monotonicity() -> Result<()> {
        let curve = flat_curve()?;
        let hw = HullWhite::new(ALPHA, &curve);
        let (t, s) = (1.0, 1.25);
        let tau = s - t;
        let df_t = curve.discount_factor_from_time(t)?;
        let df_s = curve.discount_factor_from_time(s)?;
        let fwd = (df_t / df_s - 1.0) / tau;

        // sigma -> 0: ITM caplet converges to intrinsic, OTM to zero.
        let itm_strike = 0.5 * fwd;
        let intrinsic = df_s * tau * (fwd - itm_strike);
        let itm = hw.caplet_price(itm_strike, t, s, 1e-8, &curve)?;
        assert!(
            (itm - intrinsic).abs() < 1e-10,
            "low-vol ITM caplet {itm} should equal intrinsic {intrinsic}"
        );
        assert!(hw.caplet_price(2.0 * fwd, t, s, 1e-8, &curve)? < 1e-14);

        // Deep OTM (extreme strike): negligible price at market vols.
        assert!(hw.caplet_price(0.5, t, s, SIGMA, &curve)? < 1e-12);

        // Price is increasing in sigma.
        let mut prev = 0.0;
        for sigma in [0.001, 0.005, 0.01, 0.02, 0.05] {
            let price = hw.caplet_price(fwd, t, s, sigma, &curve)?;
            assert!(price > prev, "caplet price must increase in sigma");
            prev = price;
        }
        Ok(())
    }

    #[test]
    fn single_period_swaption_degenerates_to_caplet() -> Result<()> {
        // Jamshidian with one payment must reproduce the bond-put caplet.
        let curve = flat_curve()?;
        let hw = HullWhite::new(ALPHA, &curve);
        let (t, s) = (1.0, 2.0);
        let tau = s - t;
        for strike in [0.01, 0.03, 0.06] {
            let swaption = hw.swaption_price(strike, t, &[(s, tau)], SIGMA, &curve)?;
            let caplet = hw.caplet_price(strike, t, s, SIGMA, &curve)?;
            assert!(
                (swaption - caplet).abs() < 1e-12,
                "single-period swaption {swaption} != caplet {caplet} at K={strike}"
            );
        }
        Ok(())
    }

    #[test]
    fn swaption_boundary_conditions() -> Result<()> {
        let curve = flat_curve()?;
        let hw = HullWhite::new(ALPHA, &curve);
        let t_option = 1.0;
        let schedule: Vec<(f64, f64)> = (1..=5).map(|i| (t_option + f64::from(i), 1.0)).collect();

        // Empty schedule prices to zero.
        assert!(hw.swaption_price(0.03, t_option, &[], SIGMA, &curve)?.abs() < 1e-15);

        // sigma -> 0: payer swaption converges to the forward swap intrinsic
        // max(P(0,t_opt) - sum c_i P(0,T_i), 0).
        for strike in [0.01_f64, 0.05] {
            let mut coupon_bond = 0.0;
            let n = schedule.len();
            for (i, &(t_i, tau_i)) in schedule.iter().enumerate() {
                let c = if i == n - 1 {
                    tau_i.mul_add(strike, 1.0)
                } else {
                    tau_i * strike
                };
                coupon_bond = f64::mul_add(c, curve.discount_factor_from_time(t_i)?, coupon_bond);
            }
            let intrinsic = (curve.discount_factor_from_time(t_option)? - coupon_bond).max(0.0);
            let price = hw.swaption_price(strike, t_option, &schedule, 1e-8, &curve)?;
            assert!(
                (price - intrinsic).abs() < 1e-9,
                "low-vol swaption {price} should equal intrinsic {intrinsic} at K={strike}"
            );
        }

        // Extreme strike: deep OTM payer swaption is worthless.
        assert!(hw.swaption_price(0.20, t_option, &schedule, SIGMA, &curve)? < 1e-10);

        // Monotone increasing in sigma at the money-ish strike.
        let mut prev = 0.0;
        for sigma in [0.002, 0.005, 0.01, 0.02] {
            let price = hw.swaption_price(RATE, t_option, &schedule, sigma, &curve)?;
            assert!(price > prev, "swaption price must increase in sigma");
            prev = price;
        }
        Ok(())
    }

    #[test]
    fn drift_reflects_the_forward_slope_and_gaussian_variance() -> Result<()> {
        // Sample a linear instantaneous forward f(0,t) = RATE + slope*t
        // at the three daily points used to approximate its slope at one year.
        let today = Date::new(2025, 1, 2);
        let slope = 0.003;
        let dates = vec![today, today + 364, today + 365, today + 366];
        let discounts = dates
            .iter()
            .map(|&date| {
                let time = DayCounter::Actual365.year_fraction(today, date);
                (-f64::mul_add(0.5 * slope, time, RATE) * time).exp()
            })
            .collect();
        let curve = DiscountTermStructure::new(
            dates,
            discounts,
            DayCounter::Actual365,
            Interpolator::LogLinear,
            false,
        )?;
        let model = HullWhite::new(ALPHA, &curve);
        let expected = ALPHA.mul_add(RATE + slope, slope)
            + SIGMA.powi(2) * (1.0 - (-2.0 * ALPHA).exp()) / (2.0 * ALPHA);
        // The one-day forward averages over the next day, shifting the drift
        // by alpha*slope/(2*365). Allow for rounding in the log differences.
        let tolerance = ALPHA * slope / 730.0 + 1e-9;
        assert!((model.theta(1.0, SIGMA, &curve)? - expected).abs() < tolerance);
        Ok(())
    }

    #[test]
    fn zero_draw_shift_is_positive_and_quadratic_in_volatility() -> Result<()> {
        // At fixed maturity the deterministic adjustment scales with sigma².
        // This checks the scaling only. The level requires a separate curve-fit test.
        let curve = flat_curve()?;
        let zero_draw_rate = |volatility| -> Result<f64> {
            let model = HullWhite::new(ALPHA, &curve).with_constant_volatility(volatility);
            let mut rate = [0.0];
            model.generate(&[2.0], &[0.0], &mut rate)?;
            Ok(rate[0])
        };
        let forward = zero_draw_rate(0.0)?;
        let shift = zero_draw_rate(SIGMA)? - forward;
        let doubled = zero_draw_rate(2.0 * SIGMA)? - forward;
        assert!(shift > 0.0);
        assert!(4.0f64.mul_add(-shift, doubled).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn analytic_factor_limits() -> crate::TestResult {
        let curve = flat_curve()?;
        let hw = HullWhite::new(ALPHA, &curve);
        // B(t,t) = 0; B(t,inf) -> 1/alpha.
        assert!(hw.B(2.0, 2.0).abs() < 1e-15);
        assert!((hw.B(0.0, 1e6) - 1.0 / ALPHA).abs() < 1e-10);
        // Var(t,t) = 0; long-horizon variance -> sigma^2 / (2 alpha).
        assert!(hw.short_rate_variance(3.0, 3.0, SIGMA).abs() < 1e-18);
        let limit = SIGMA * SIGMA / (2.0 * ALPHA);
        assert!((hw.short_rate_variance(0.0, 1e6, SIGMA) - limit).abs() < 1e-15);
        // ZCB vol is zero at t=0 (no time for randomness) and for T=t.
        assert!(hw.zcb_price_volatility(SIGMA, 0.0, 5.0).abs() < 1e-15);
        assert!(hw.zcb_price_volatility(SIGMA, 2.0, 2.0).abs() < 1e-15);
        Ok(())
    }

    #[test]
    fn all_generators_reject_misaligned_buffers_before_writing() -> Result<()> {
        let curve = flat_curve()?;
        let hull_white = HullWhite::new(ALPHA, &curve).with_constant_volatility(SIGMA);
        let lgm = LGMRateModel::new(ALPHA, SIGMA, &curve);
        let brownian =
            BrownianMotion::new(100.0, 0.03, Box::new(ConstantVolatility::new(0.2)), None);
        let models: [&dyn PathGeneratorModel<f64>; 3] = [&hull_white, &lgm, &brownian];
        for model in models {
            for (draw_count, output_count) in [(1, 2), (3, 2), (2, 1), (2, 3)] {
                let mut output = vec![42.0; output_count];
                assert!(matches!(
                    model.generate(&[0.5, 1.0], &vec![0.0; draw_count], &mut output),
                    Err(QSError::InvalidValueErr(_))
                ));
                assert_eq!(output, vec![42.0; output_count]);
            }
        }
        Ok(())
    }

    #[test]
    fn generate_requires_volatility() -> crate::TestResult {
        let curve = flat_curve()?;
        let hw = HullWhite::new(ALPHA, &curve);
        let times = [1.0];
        let draws = [0.0];
        let mut scenario = [0.0];
        assert!(hw.generate(&times, &draws, &mut scenario).is_err());
        Ok(())
    }

    #[test]
    fn zero_draw_mean_fits_the_initial_curve_on_every_grid() -> Result<()> {
        let curve = flat_curve()?;
        let model = HullWhite::new(ALPHA, &curve).with_constant_volatility(SIGMA);
        let horizon = 5.0;
        let loading = (1.0 - (-ALPHA * horizon).exp()) / ALPHA;
        let expected = 0.5f64.mul_add((SIGMA * loading).powi(2), RATE);
        for steps in [1, 20, 200, 2000] {
            let times: Vec<_> = (1..=steps)
                .map(|index| horizon * f64::from(index) / f64::from(steps))
                .collect();
            let mut path = vec![0.0; times.len()];
            model.generate(&times, &vec![0.0; times.len()], &mut path)?;
            let terminal = path[path.len() - 1];
            assert!(
                (terminal - expected).abs() < 1e-12,
                "{steps} steps: {terminal} vs {expected}"
            );
        }
        Ok(())
    }

    #[test]
    fn gaussian_discount_expectation_recovers_the_five_year_bond() -> Result<()> {
        // The trapezoidal integral is affine in independent normal draws.
        // Recover each coefficient with a unit shock to remove sampling noise.
        let curve = flat_curve()?;
        let model = HullWhite::new(ALPHA, &curve).with_constant_volatility(SIGMA);
        let step = 5.0 / 200.0;
        let times: Vec<_> = (1..=200).map(|index| f64::from(index) * step).collect();
        let mut path = vec![0.0; times.len()];
        let mut integrated_rate = |draws: &[f64]| -> Result<f64> {
            model.generate(&times, draws, &mut path)?;
            let mut previous = RATE;
            let mut integral = 0.0;
            for &rate in &path {
                integral = f64::midpoint(previous, rate).mul_add(step, integral);
                previous = rate;
            }
            Ok(integral)
        };

        let mut draws = vec![0.0; times.len()];
        let mean = integrated_rate(&draws)?;
        let mut variance = 0.0;
        for index in 0..draws.len() {
            draws[index] = 1.0;
            variance += (integrated_rate(&draws)? - mean).powi(2);
            draws[index] = 0.0;
        }
        let discount = 0.5f64.mul_add(variance, -mean).exp();
        let expected = curve.discount_factor_from_time(5.0)?;
        // Allow one tenth of a dollar per million for grid integration.
        assert!(
            (discount - expected).abs() < 1e-7,
            "{discount} vs {expected}"
        );
        Ok(())
    }

    #[test]
    fn path_integrates_elapsed_volatility_at_and_across_knots() -> Result<()> {
        let curve = flat_curve()?;
        let mut model = HullWhite::new(ALPHA, &curve);
        model.vol_func = Some(HullWhiteTimeDependentVolatility::new(vec![
            (0.0, 0.01),
            (0.5, 0.02),
            (1.0, 0.015),
        ]));

        // Independent integrals of the variance and shift kernels at maturity.
        let loading = |tenor: f64| (1.0 - (-ALPHA * tenor).exp()) / ALPHA;
        let weight = |tenor: f64| (1.0 - (-2.0 * ALPHA * tenor).exp()) / (2.0 * ALPHA);
        let mut at_knot = [0.0];
        model.generate(&[0.5], &[1.0], &mut at_knot)?;
        let expected = 0.01f64.mul_add(
            weight(0.5).sqrt(),
            0.5f64.mul_add((0.01 * loading(0.5)).powi(2), RATE),
        );
        assert!((at_knot[0] - expected).abs() < 1e-12);

        // The second draw covers three volatility intervals. The first draw
        // has already entered the state and decays over the remaining year.
        let mut mean = RATE;
        let mut variance = 0.0;
        for (start, end, sigma) in [
            (0.0_f64, 0.5, 0.01_f64),
            (0.5, 1.0, 0.02),
            (1.0, 1.25, 0.015),
        ] {
            let upper = 1.25 - end;
            mean = f64::mul_add(
                0.5 * sigma.powi(2),
                loading(1.25 - start).mul_add(loading(1.25 - start), -loading(upper).powi(2)),
                mean,
            );
            variance = f64::mul_add(
                sigma.powi(2),
                weight(1.25 - start.max(0.25)) - weight(upper),
                variance,
            );
        }
        let carried = 0.01 * weight(0.25).sqrt() * (-ALPHA).exp();
        for draw in [-1.0, 1.0] {
            let mut path = [0.0; 2];
            model.generate(&[0.25, 1.25], &[1.0, draw], &mut path)?;
            let expected = f64::mul_add(draw, variance.sqrt(), mean + carried);
            assert!((path[1] - expected).abs() < 1e-12, "{path:?} vs {expected}");
        }
        Ok(())
    }

    #[test]
    fn path_handles_repeated_dates_and_zero_mean_reversion() -> Result<()> {
        let curve = flat_curve()?;
        for alpha in [0.0, 1e-15] {
            let model = HullWhite::new(alpha, &curve).with_constant_volatility(SIGMA);
            let mut rates = [0.0; 3];
            model.generate(&[0.0, 2.0, 2.0], &[3.0, 1.0, -4.0], &mut rates)?;
            let expected =
                SIGMA.mul_add(2.0_f64.sqrt(), 0.5f64.mul_add((2.0 * SIGMA).powi(2), RATE));
            assert!((rates[0] - RATE).abs() < 1e-12);
            assert!((rates[1] - expected).abs() < 1e-12);
            assert!((rates[2] - rates[1]).abs() < 1e-15);
        }
        Ok(())
    }

    #[test]
    fn invalid_time_grids_and_volatility_schedules_return_errors() -> Result<()> {
        let curve = flat_curve()?;
        let mut model = HullWhite::new(ALPHA, &curve).with_constant_volatility(SIGMA);
        for times in [[0.5, 0.25], [-0.5, 0.25], [0.0, f64::NAN]] {
            let mut path = [42.0; 2];
            assert!(model.generate(&times, &[0.0; 2], &mut path).is_err());
            assert_eq!(path, [42.0; 2]);
        }
        for schedule in [
            vec![],
            vec![(0.0, -SIGMA)],
            vec![(0.5, SIGMA), (0.25, SIGMA)],
        ] {
            model.vol_func = Some(HullWhiteTimeDependentVolatility::new(schedule));
            assert!(model.generate(&[0.5], &[0.0], &mut [0.0]).is_err());
        }
        Ok(())
    }

    #[test]
    fn generated_paths_reproduce_curve_and_moments() -> Result<()> {
        // Check the discount factor, mean and variance against the continuous
        // model. Only the time integral and Monte Carlo averages are estimates.
        let curve = flat_curve()?;
        let hw = HullWhite::new(ALPHA, &curve).with_constant_volatility(SIGMA);

        let horizon = 2.0_f64;
        let n_steps = 24_usize;
        let n_paths = 20_000_i32;
        let times: Vec<f64> = (1..=n_steps)
            .map(|i| horizon * f64::from(u32::try_from(i).unwrap_or(u32::MAX)) / 24.0)
            .collect();
        let dt = horizon / 24.0;

        let mut rng = StdRng::seed_from_u64(42);
        let mut draws = vec![0.0_f64; n_steps];
        let mut scenario = vec![0.0_f64; n_steps];

        let mut sum_df = 0.0;
        let mut sum_r = 0.0;
        let mut sum_r2 = 0.0;
        for _ in 0..n_paths {
            fill_std_normal(&mut rng, &mut draws);
            hw.generate(&times, &draws, &mut scenario)?;
            // Trapezoid integral of the short rate, starting from r(0) = f(0,0).
            let mut integral = f64::midpoint(RATE, scenario[0]) * dt;
            for w in scenario.windows(2) {
                integral = f64::mul_add(f64::midpoint(w[0], w[1]), dt, integral);
            }
            sum_df += (-integral).exp();
            let r_end = scenario[scenario.len() - 1];
            sum_r += r_end;
            sum_r2 = r_end.mul_add(r_end, sum_r2);
            assert!(scenario.iter().all(|r| r.is_finite()));
        }
        let n = f64::from(n_paths);
        let mc_df = sum_df / n;
        let mean_r = sum_r / n;
        let var_r = f64::mul_add(mean_r, -mean_r, sum_r2 / n);

        let curve_df = curve.discount_factor_from_time(horizon)?;
        assert!(
            (mc_df - curve_df).abs() / curve_df < 0.01,
            "MC discount factor {mc_df} should reproduce curve {curve_df}"
        );

        let theo_var = hw.short_rate_variance(0.0, horizon, SIGMA);
        let loading = (1.0 - (-ALPHA * horizon).exp()) / ALPHA;
        let theo_mean = 0.5f64.mul_add((SIGMA * loading).powi(2), RATE);
        assert!(
            (mean_r - theo_mean).abs() < 5e-4,
            "mean short rate {mean_r} should be near {theo_mean}"
        );
        assert!(
            (var_r - theo_var).abs() / theo_var < 0.05,
            "short-rate variance {var_r} should be near {theo_var}"
        );
        Ok(())
    }
}
