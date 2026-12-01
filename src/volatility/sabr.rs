//! SABR stochastic-volatility smile (Hagan et al., 2002).
//!
//! The SABR model describes a forward \\(F\\) and its volatility \\(\alpha\\) by
//!
//! ```text
//! dF = α F^β dW,   dα = ν α dZ,   dW·dZ = ρ dt.
//! ```
//!
//! This module evaluates the asymptotic implied volatilities of Hagan, Kumar,
//! Lesniewski and Woodward, "Managing Smile Risk" (Wilmott, 2002), for any
//! `β ∈ [0, 1]`:
//!
//! - [`VolatilityType::Black`](crate::volatility::volatilityindexing::VolatilityType::Black)
//!   returns the lognormal (Black-76) implied volatility, equation (2.17a) of
//!   the paper.
//! - [`VolatilityType::Normal`](crate::volatility::volatilityindexing::VolatilityType::Normal)
//!   returns the normal (Bachelier) implied volatility of equation (A.69a), with
//!   `ζ = ν/α·(F^{1−β} − K^{1−β})/(1 − β)` measured along the CEV backbone
//!   (`ν/α·ln(F/K)` when `β = 1`). With `β = 0` it reduces to the exact form
//!   `σ_N = α·ζ/x(ζ)·[1 + (2 − 3ρ²)ν²T/24]` with `ζ = ν(F − K)/α`.
//!
//! An optional shift `s` evaluates the shifted SABR model on `F + s` and
//! `K + s`, which admits negative rates. A shifted Black volatility must then
//! be used with the Black formula on the shifted forward and strike.
//!
//! [`SabrShape::alpha_from_atm`](crate::volatility::sabr::SabrShape::alpha_from_atm)
//! solves for the `α` that reproduces a quoted at-the-money volatility, so
//! markets can be described by an ATM volatility, `ρ` and `ν`. All functions
//! are generic over the scalar type, so the volatility keeps its derivatives
//! with respect to the ATM volatility, `ρ`, `ν` and the forward when evaluated
//! with [`Recorded`](crate::ad::Recorded).
//!
//! Units: forwards, strikes and shifts are in rate or price units, expiries in
//! years, and `ν` per square-root year. Black volatilities are annualized
//! decimals; normal volatilities are in forward units per square-root year.

use crate::{
    ad::scalar::InnerScalar,
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::VolatilityType,
};

/// Below this `|ζ|` the ratio `ζ/x(ζ)` uses its second-order Taylor series.
const ZETA_SERIES_THRESHOLD: f64 = 1e-5;
/// Below this `|a·u|` the ratio `(e^{au} − 1)/(au)` uses its Taylor series.
const EXPONENTIAL_SERIES_THRESHOLD: f64 = 1e-5;
/// Relative tolerance of the ATM `α` root search.
const ALPHA_TOLERANCE: f64 = 1e-14;
/// Maximum iterations of the ATM `α` root search.
const ALPHA_MAX_ITERATIONS: usize = 200;

/// Shape parameters of a SABR smile: `β`, `ρ`, `ν` and an optional shift.
///
/// Combined with `α`, either supplied directly ([`SabrShape::with_alpha`]) or
/// implied from an ATM volatility ([`SabrShape::alpha_from_atm`]), it
/// produces [`SabrParameters`].
#[derive(Clone, Copy, Debug)]
pub struct SabrShape<T: InnerScalar> {
    beta: f64,
    rho: T,
    nu: T,
    shift: f64,
}

impl<T: InnerScalar> SabrShape<T> {
    /// Creates an unshifted SABR shape.
    ///
    /// # Errors
    /// Returns an error unless `β ∈ [0, 1]`, `|ρ| < 1` and `ν ≥ 0`, all finite.
    pub fn new(beta: f64, rho: T, nu: T) -> Result<Self> {
        if !beta.is_finite() || !(0.0..=1.0).contains(&beta) {
            return Err(QSError::InvalidValueErr(format!(
                "SABR beta must lie in [0, 1], got {beta}"
            )));
        }
        let rho_value = rho.value();
        if !rho_value.is_finite() || rho_value.abs() >= 1.0 {
            return Err(QSError::InvalidValueErr(format!(
                "SABR rho must lie strictly between -1 and 1, got {rho_value}"
            )));
        }
        let nu_value = nu.value();
        if !nu_value.is_finite() || nu_value < 0.0 {
            return Err(QSError::InvalidValueErr(format!(
                "SABR nu must be finite and non-negative, got {nu_value}"
            )));
        }
        Ok(Self {
            beta,
            rho,
            nu,
            shift: 0.0,
        })
    }

    /// Sets the displacement added to forwards and strikes.
    ///
    /// # Errors
    /// Returns an error when the shift is not finite.
    pub fn with_shift(mut self, shift: f64) -> Result<Self> {
        if !shift.is_finite() {
            return Err(QSError::InvalidValueErr(format!(
                "SABR shift must be finite, got {shift}"
            )));
        }
        self.shift = shift;
        Ok(self)
    }

    /// Returns the CEV exponent `β`.
    #[must_use]
    pub const fn beta(&self) -> f64 {
        self.beta
    }

    /// Returns the forward-volatility correlation `ρ`.
    #[must_use]
    pub const fn rho(&self) -> T {
        self.rho
    }

    /// Returns the volatility of volatility `ν`.
    #[must_use]
    pub const fn nu(&self) -> T {
        self.nu
    }

    /// Returns the displacement added to forwards and strikes.
    #[must_use]
    pub const fn shift(&self) -> f64 {
        self.shift
    }

    /// Completes the shape with an explicit `α`.
    ///
    /// # Errors
    /// Returns an error unless `α` is finite and strictly positive.
    pub fn with_alpha(self, alpha: T) -> Result<SabrParameters<T>> {
        let alpha_value = alpha.value();
        if !alpha_value.is_finite() || alpha_value <= 0.0 {
            return Err(QSError::InvalidValueErr(format!(
                "SABR alpha must be finite and positive, got {alpha_value}"
            )));
        }
        Ok(SabrParameters { alpha, shape: self })
    }

    /// Solves for the `α` whose Hagan ATM volatility equals `atm_volatility`.
    ///
    /// The ATM volatility is a cubic polynomial in `α`. The smallest positive
    /// root is returned, which is the economically relevant branch. The root
    /// is found on plain values and then reattached to the scalar inputs with
    /// one Newton step, so derivatives with respect to the ATM volatility,
    /// `ρ`, `ν` and the forward follow the implicit-function theorem.
    ///
    /// # Errors
    /// Returns an error for a non-positive ATM volatility, a negative expiry,
    /// a forward outside the model domain, or when no positive `α` matches.
    pub fn alpha_from_atm(
        &self,
        atm_volatility: T,
        forward: T,
        expiry: f64,
        volatility_type: &VolatilityType,
    ) -> Result<T> {
        let target = atm_volatility.value();
        if !target.is_finite() || target <= 0.0 {
            return Err(QSError::InvalidValueErr(format!(
                "SABR ATM volatility must be finite and positive, got {target}"
            )));
        }
        validate_expiry(expiry)?;
        let coefficients = self.atm_polynomial(forward, expiry, volatility_type)?;
        let plain = [
            coefficients[0].value(),
            coefficients[1].value(),
            coefficients[2].value(),
        ];
        let root = smallest_positive_cubic_root(plain, target)?;
        let slope = (3.0 * plain[2])
            .mul_add(root, 2.0 * plain[1])
            .mul_add(root, plain[0]);
        if slope.abs() < f64::MIN_POSITIVE {
            return Err(QSError::SolverErr(
                "SABR ATM volatility is stationary in alpha at the solution".into(),
            ));
        }
        let alpha = T::scalar(root);
        let fitted =
            ((coefficients[2] * alpha + coefficients[1]) * alpha + coefficients[0]) * alpha;
        Ok(alpha + (atm_volatility - fitted) / slope)
    }

    /// Returns `[c₁, c₂, c₃]` with `σ_ATM(α) = c₁α + c₂α² + c₃α³`.
    fn atm_polynomial(
        &self,
        forward: T,
        expiry: f64,
        volatility_type: &VolatilityType,
    ) -> Result<[T; 3]> {
        let beta = self.beta;
        let one_minus_beta = 1.0 - beta;
        let shifted_forward = forward + self.shift;
        let needs_positive = beta > 0.0 || *volatility_type == VolatilityType::Black;
        if needs_positive && shifted_forward.value() <= 0.0 {
            return Err(QSError::InvalidValueErr(format!(
                "SABR requires a positive shifted forward, got {}",
                shifted_forward.value()
            )));
        }
        let nu_term = (self.rho * self.rho * -3.0 + 2.0) * self.nu * self.nu / 24.0;
        let (level, quadratic) = if beta > 0.0 {
            let forward_power = shifted_forward.powf(one_minus_beta);
            let rho_term = self.rho * self.nu * beta / (forward_power * 4.0);
            let alpha_squared_term = match volatility_type {
                VolatilityType::Black => one_minus_beta * one_minus_beta,
                VolatilityType::Normal => -beta * (2.0 - beta),
            } / 24.0;
            let level = match volatility_type {
                VolatilityType::Black => T::one() / forward_power,
                VolatilityType::Normal => shifted_forward.powf(beta),
            };
            (
                level,
                [
                    rho_term,
                    T::scalar(alpha_squared_term) / (forward_power * forward_power),
                ],
            )
        } else {
            let level = match volatility_type {
                VolatilityType::Black => T::one() / shifted_forward,
                VolatilityType::Normal => T::one(),
            };
            let alpha_squared_term = match volatility_type {
                VolatilityType::Black => T::one() / (shifted_forward * shifted_forward * 24.0),
                VolatilityType::Normal => T::zero(),
            };
            (level, [T::zero(), alpha_squared_term])
        };
        let linear = level * (nu_term * expiry + 1.0);
        if linear.value() <= 0.0 {
            return Err(QSError::InvalidValueErr(
                "SABR expiry correction makes the ATM volatility non-positive".into(),
            ));
        }
        Ok([
            linear,
            level * quadratic[0] * expiry,
            level * quadratic[1] * expiry,
        ])
    }
}

/// Complete SABR parameters: `α`, `β`, `ρ`, `ν` and an optional shift.
#[derive(Clone, Copy, Debug)]
pub struct SabrParameters<T: InnerScalar> {
    alpha: T,
    shape: SabrShape<T>,
}

impl<T: InnerScalar> SabrParameters<T> {
    /// Creates validated unshifted SABR parameters.
    ///
    /// # Errors
    /// Returns an error unless `α > 0`, `β ∈ [0, 1]`, `|ρ| < 1` and `ν ≥ 0`.
    pub fn new(alpha: T, beta: f64, rho: T, nu: T) -> Result<Self> {
        SabrShape::new(beta, rho, nu)?.with_alpha(alpha)
    }

    /// Sets the displacement added to forwards and strikes.
    ///
    /// # Errors
    /// Returns an error when the shift is not finite.
    pub fn with_shift(mut self, shift: f64) -> Result<Self> {
        self.shape = self.shape.with_shift(shift)?;
        Ok(self)
    }

    /// Returns the initial volatility level `α`.
    #[must_use]
    pub const fn alpha(&self) -> T {
        self.alpha
    }

    /// Returns the shape parameters `β`, `ρ`, `ν` and the shift.
    #[must_use]
    pub const fn shape(&self) -> &SabrShape<T> {
        &self.shape
    }

    /// Returns the Hagan implied volatility at `strike` for an option
    /// expiring in `expiry` years on `forward`.
    ///
    /// # Errors
    /// Returns an error for a negative or non-finite expiry, or when the
    /// shifted forward or strike is not positive and the formula needs
    /// logarithms (any Black volatility, or a normal volatility with `β > 0`).
    pub fn implied_volatility(
        &self,
        forward: T,
        strike: f64,
        expiry: f64,
        volatility_type: &VolatilityType,
    ) -> Result<T> {
        validate_expiry(expiry)?;
        if !strike.is_finite() || !forward.value().is_finite() {
            return Err(QSError::InvalidValueErr(format!(
                "SABR forward and strike must be finite, got {} and {strike}",
                forward.value()
            )));
        }
        let shifted_forward = forward + self.shape.shift;
        let shifted_strike = T::scalar(strike + self.shape.shift);
        let needs_positive = self.shape.beta > 0.0 || *volatility_type == VolatilityType::Black;
        if needs_positive && (shifted_forward.value() <= 0.0 || shifted_strike.value() <= 0.0) {
            return Err(QSError::InvalidValueErr(format!(
                "SABR with beta {} and {volatility_type:?} volatility requires a positive shifted forward and strike, got {} and {}",
                self.shape.beta,
                shifted_forward.value(),
                shifted_strike.value()
            )));
        }
        match volatility_type {
            VolatilityType::Black => {
                Ok(self.lognormal_volatility(shifted_forward, shifted_strike, expiry))
            }
            VolatilityType::Normal => {
                Ok(self.normal_volatility(shifted_forward, shifted_strike, expiry))
            }
        }
    }

    /// Hagan's lognormal implied volatility on positive shifted inputs.
    fn lognormal_volatility(&self, forward: T, strike: T, expiry: f64) -> T {
        let SabrShape { beta, rho, nu, .. } = self.shape;
        let alpha = self.alpha;
        let one_minus_beta = 1.0 - beta;
        let log_moneyness = (forward / strike).ln();
        let log_moneyness_squared = log_moneyness * log_moneyness;
        let geometric_power = (forward * strike).powf(0.5 * one_minus_beta);
        let omb_squared = one_minus_beta * one_minus_beta;
        let denominator = geometric_power
            * (log_moneyness_squared
                * (log_moneyness_squared * (omb_squared * omb_squared / 1920.0)
                    + omb_squared / 24.0)
                + 1.0);
        let zeta = nu / alpha * geometric_power * log_moneyness;
        let correction = (alpha * alpha * omb_squared / (geometric_power * geometric_power * 24.0)
            + rho * nu * alpha * beta / (geometric_power * 4.0)
            + (rho * rho * -3.0 + 2.0) * nu * nu / 24.0)
            * expiry
            + 1.0;
        alpha / denominator * zeta_over_x(zeta, rho) * correction
    }

    /// Hagan's normal implied volatility on shifted inputs.
    fn normal_volatility(&self, forward: T, strike: T, expiry: f64) -> T {
        let SabrShape { beta, rho, nu, .. } = self.shape;
        let alpha = self.alpha;
        let nu_term = (rho * rho * -3.0 + 2.0) * nu * nu / 24.0;
        if beta == 0.0 {
            let zeta = nu * (forward - strike) / alpha;
            return alpha * zeta_over_x(zeta, rho) * (nu_term * expiry + 1.0);
        }
        let one_minus_beta = 1.0 - beta;
        let log_moneyness = (forward / strike).ln();
        let geometric_mean = (forward * strike).sqrt();
        // (1−β)(F−K)/(F^{1−β} − K^{1−β}) written as K^β·r(1,u)/r(1−β,u) with
        // u = ln(F/K) and r(a,u) = (e^{au} − 1)/(au), stable at F = K and β = 1.
        let backbone = strike.powf(beta) * relative_exponential_growth(log_moneyness, 1.0)
            / relative_exponential_growth(log_moneyness, one_minus_beta);
        let geometric_power = geometric_mean.powf(one_minus_beta);
        // ζ = ν/α·∫_K^F x^{-β} dx = ν/α·K^{1−β}·u·r(1−β,u).
        let zeta = nu / alpha
            * strike.powf(one_minus_beta)
            * log_moneyness
            * relative_exponential_growth(log_moneyness, one_minus_beta);
        let correction = (alpha * alpha * (-beta * (2.0 - beta))
            / (geometric_power * geometric_power * 24.0)
            + rho * nu * alpha * beta / (geometric_power * 4.0)
            + nu_term)
            * expiry
            + 1.0;
        alpha * backbone * zeta_over_x(zeta, rho) * correction
    }
}

/// Evaluates `ζ/x(ζ)` with `x(ζ) = ln[(√(1 − 2ρζ + ζ²) + ζ − ρ)/(1 − ρ)]`.
///
/// Near the money the direct quotient is `0/0`, so its Taylor series
/// `1 − ρζ/2 + (2 − 3ρ²)ζ²/12` is used for `|ζ| <` [`ZETA_SERIES_THRESHOLD`].
fn zeta_over_x<T: InnerScalar>(zeta: T, rho: T) -> T {
    if zeta.abs() < ZETA_SERIES_THRESHOLD {
        return T::one() - rho * zeta * 0.5 + (rho * rho * -3.0 + 2.0) * zeta * zeta / 12.0;
    }
    let root = (zeta * zeta - rho * zeta * 2.0 + 1.0).sqrt();
    let x = ((root + zeta - rho) / (T::one() - rho)).ln();
    zeta / x
}

/// Evaluates `(e^{a·u} − 1)/(a·u)`, which tends to one as `a·u → 0`.
fn relative_exponential_growth<T: InnerScalar>(log_moneyness: T, exponent: f64) -> T {
    let scaled = log_moneyness * exponent;
    if scaled.abs() < EXPONENTIAL_SERIES_THRESHOLD {
        return T::one() + scaled * (scaled * (scaled / 24.0 + 1.0 / 6.0) + 0.5);
    }
    (scaled.exp() - 1.0) / scaled
}

/// Rejects negative or non-finite option expiries.
fn validate_expiry(expiry: f64) -> Result<()> {
    if !expiry.is_finite() || expiry < 0.0 {
        return Err(QSError::InvalidValueErr(format!(
            "SABR expiry must be finite and non-negative, got {expiry}"
        )));
    }
    Ok(())
}

/// Finds the smallest positive root of `c₁α + c₂α² + c₃α³ = target`.
///
/// With `c₁ > 0` the polynomial rises from `−target` at zero. Its positive
/// critical points split `(0, ∞)` into monotone intervals; the first interval
/// whose right end reaches the target holds the root, which a bracketed
/// Newton iteration then refines.
fn smallest_positive_cubic_root(coefficients: [f64; 3], target: f64) -> Result<f64> {
    let [linear, quadratic, cubic] = coefficients;
    let residual = |alpha: f64| {
        cubic
            .mul_add(alpha, quadratic)
            .mul_add(alpha, linear)
            .mul_add(alpha, -target)
    };
    let slope = |alpha: f64| {
        (3.0 * cubic)
            .mul_add(alpha, 2.0 * quadratic)
            .mul_add(alpha, linear)
    };

    let mut lower = 0.0;
    let mut upper = None;
    for critical in positive_quadratic_roots(3.0 * cubic, 2.0 * quadratic, linear) {
        if residual(critical) >= 0.0 {
            upper = Some(critical);
            break;
        }
        lower = critical;
    }
    let mut upper = if let Some(upper) = upper {
        upper
    } else {
        // Beyond the last critical point the polynomial is monotone; it
        // reaches the target only if it keeps increasing.
        let mut candidate = (2.0 * target / linear)
            .max(2.0 * lower)
            .max(f64::MIN_POSITIVE);
        let mut found = None;
        for _ in 0..ALPHA_MAX_ITERATIONS {
            if residual(candidate) >= 0.0 {
                found = Some(candidate);
                break;
            }
            candidate *= 2.0;
        }
        found.ok_or_else(|| {
            QSError::SolverErr(format!(
                "No positive SABR alpha reproduces the ATM volatility {target}"
            ))
        })?
    };

    let mut alpha = f64::midpoint(lower, upper);
    for _ in 0..ALPHA_MAX_ITERATIONS {
        let value = residual(alpha);
        if value.abs() <= ALPHA_TOLERANCE * target {
            return Ok(alpha);
        }
        if value > 0.0 {
            upper = alpha;
        } else {
            lower = alpha;
        }
        let derivative = slope(alpha);
        let newton = alpha - value / derivative;
        alpha = if derivative > 0.0 && newton > lower && newton < upper {
            newton
        } else {
            f64::midpoint(lower, upper)
        };
        if upper - lower <= ALPHA_TOLERANCE * upper {
            return Ok(alpha);
        }
    }
    Err(QSError::SolverErr(format!(
        "SABR alpha search did not converge for ATM volatility {target}"
    )))
}

/// Returns the positive real roots of `a·x² + b·x + c` in increasing order.
fn positive_quadratic_roots(a: f64, b: f64, c: f64) -> Vec<f64> {
    let mut roots = Vec::new();
    if a == 0.0 {
        if b != 0.0 {
            roots.push(-c / b);
        }
    } else {
        let discriminant = b.mul_add(b, -4.0 * a * c);
        if discriminant >= 0.0 {
            // Numerically stable form avoiding cancellation for tiny `a`.
            let q = -0.5 * b.signum().mul_add(discriminant.sqrt(), b);
            if q == 0.0 {
                roots.push(0.0);
            } else {
                roots.push(q / a);
                roots.push(c / q);
            }
        }
    }
    roots.retain(|root| root.is_finite() && *root > 0.0);
    roots.sort_by(f64::total_cmp);
    roots
}

#[cfg(test)]
mod tests {
    use crate::{
        ad::{scalar::Scalar, Recorded, Recording},
        utils::errors::Result,
        volatility::volatilityindexing::VolatilityType,
    };

    use super::{
        relative_exponential_growth, zeta_over_x, SabrParameters, SabrShape,
        EXPONENTIAL_SERIES_THRESHOLD, ZETA_SERIES_THRESHOLD,
    };

    fn parameters(alpha: f64, beta: f64, rho: f64, nu: f64) -> Result<SabrParameters<f64>> {
        SabrParameters::new(alpha, beta, rho, nu)
    }

    fn close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{actual} differs from {expected} by more than {tolerance}"
        );
    }

    /// Reference values from `QuantLib` 1.41 `shiftedSabrVolatility`.
    ///
    /// The `QuantLib` lognormal formula is the same Hagan expansion, so it agrees
    /// to rounding. Its normal formula expands the backbone as a series in
    /// `ln(F/K)` (Hagan's B.70) instead of using the exact CEV distance, so the
    /// normal values agree to the order of the expansion: exactly for
    /// `β = 1` and within a few basis points of relative error otherwise.
    #[test]
    fn matches_quantlib_reference_values() -> Result<()> {
        // (strike, forward, expiry, alpha, beta, nu, rho, shift, black, normal)
        let cases = [
            (
                0.03,
                0.035,
                2.0,
                0.035,
                0.5,
                0.4,
                -0.3,
                0.0,
                0.209_797_973_453_465_46,
                0.006_783_905_676_776_36,
            ),
            (
                0.03,
                0.025,
                5.0,
                0.02,
                0.7,
                0.3,
                0.2,
                0.0,
                0.072_567_965_191_535_56,
                0.001_988_726_337_568_834,
            ),
            (
                0.01,
                0.002,
                1.0,
                0.008,
                0.5,
                0.5,
                -0.2,
                0.02,
                0.078_512_391_792_763_84,
                0.002_024_907_855_466_771,
            ),
            (
                1.10,
                1.25,
                1.0,
                0.12,
                1.0,
                0.6,
                -0.4,
                0.0,
                0.141_820_834_201_800_08,
                0.166_314_609_884_224_47,
            ),
        ];
        for (strike, forward, expiry, alpha, beta, nu, rho, shift, black, normal) in cases {
            let model = parameters(alpha, beta, rho, nu)?.with_shift(shift)?;
            close(
                model.implied_volatility(forward, strike, expiry, &VolatilityType::Black)?,
                black,
                1e-12,
            );
            close(
                model.implied_volatility(forward, strike, expiry, &VolatilityType::Normal)?,
                normal,
                1e-3 * normal,
            );
        }
        Ok(())
    }

    #[test]
    fn atm_limits_match_hagan_closed_forms() -> Result<()> {
        let (alpha, beta, rho, nu, forward, expiry) = (0.04, 0.5, -0.25, 0.45, 0.03, 3.0);
        let model = parameters(alpha, beta, rho, nu)?;
        let omb = 1.0 - beta;
        let common = rho * beta * nu * alpha / (4.0 * forward.powf(omb))
            + (3.0 * rho).mul_add(-rho, 2.0) * nu * nu / 24.0;
        let black_term = omb * omb * alpha * alpha / (24.0 * forward.powf(2.0 * omb)) + common;
        let black = alpha / forward.powf(omb) * black_term.mul_add(expiry, 1.0);
        let normal_term =
            -beta * (2.0 - beta) * alpha * alpha / (24.0 * forward.powf(2.0 * omb)) + common;
        let normal = alpha * forward.powf(beta) * normal_term.mul_add(expiry, 1.0);
        for (volatility_type, expected) in [
            (VolatilityType::Black, black),
            (VolatilityType::Normal, normal),
        ] {
            close(
                model.implied_volatility(forward, forward, expiry, &volatility_type)?,
                expected,
                1e-15,
            );
        }
        Ok(())
    }

    #[test]
    fn series_branches_join_exact_expressions_at_their_thresholds() {
        for rho in [-0.7, 0.0, 0.4] {
            let below = zeta_over_x(ZETA_SERIES_THRESHOLD * (1.0 - 1e-6), rho);
            let above = zeta_over_x(ZETA_SERIES_THRESHOLD * (1.0 + 1e-6), rho);
            close(below, above, 1e-10);
        }
        for exponent in [0.3, 1.0] {
            let threshold = EXPONENTIAL_SERIES_THRESHOLD / exponent;
            let below = relative_exponential_growth(threshold * (1.0 - 1e-6), exponent);
            let above = relative_exponential_growth(threshold * (1.0 + 1e-6), exponent);
            close(below, above, 1e-10);
        }
    }

    #[test]
    fn zero_correlation_lognormal_smile_is_symmetric_in_log_moneyness() -> Result<()> {
        let model = parameters(0.2, 1.0, 0.0, 0.5)?;
        let forward = 1.2;
        for log_moneyness in [0.05, 0.2, 0.5] {
            let up = forward * f64::exp(log_moneyness);
            let down = forward * f64::exp(-log_moneyness);
            close(
                model.implied_volatility(forward, up, 2.0, &VolatilityType::Black)?,
                model.implied_volatility(forward, down, 2.0, &VolatilityType::Black)?,
                1e-14,
            );
        }
        let normal = parameters(0.01, 0.0, 0.0, 0.4)?;
        for offset in [0.001, 0.01, 0.03] {
            close(
                normal.implied_volatility(0.02, 0.02 + offset, 2.0, &VolatilityType::Normal)?,
                normal.implied_volatility(0.02, 0.02 - offset, 2.0, &VolatilityType::Normal)?,
                1e-16,
            );
        }
        Ok(())
    }

    #[test]
    fn normal_beta_zero_depends_only_on_strike_offset_and_admits_negative_rates() -> Result<()> {
        let model = parameters(0.008, 0.0, -0.35, 0.5)?;
        for offset in [-0.02, -0.005, 0.0, 0.004, 0.015] {
            let reference =
                model.implied_volatility(0.03, 0.03 + offset, 1.5, &VolatilityType::Normal)?;
            for forward in [-0.01, 0.0, 0.05] {
                close(
                    model.implied_volatility(
                        forward,
                        forward + offset,
                        1.5,
                        &VolatilityType::Normal,
                    )?,
                    reference,
                    1e-15,
                );
            }
        }
        // Exact β = 0 form: σ_N = α·ζ/x(ζ)·[1 + (2 − 3ρ²)ν²T/24].
        let (alpha, rho, nu, expiry, offset): (f64, f64, f64, f64, f64) =
            (0.008, -0.35, 0.5, 1.5, 0.01);
        let zeta = nu * offset / alpha;
        let root = zeta.mul_add(zeta, (2.0 * rho).mul_add(-zeta, 1.0)).sqrt();
        let x = ((root + zeta - rho) / (1.0 - rho)).ln();
        let correction = (3.0 * rho).mul_add(-rho, 2.0) * nu * nu * expiry / 24.0;
        let expected = alpha * zeta / x * (1.0 + correction);
        close(
            model.implied_volatility(0.02 + offset, 0.02, expiry, &VolatilityType::Normal)?,
            expected,
            1e-15,
        );
        Ok(())
    }

    #[test]
    fn lognormal_beta_one_depends_only_on_log_moneyness() -> Result<()> {
        let model = parameters(0.15, 1.0, -0.3, 0.7)?;
        for ratio in [0.7, 0.95, 1.0, 1.1, 1.6] {
            let reference =
                model.implied_volatility(1.0, 1.0 / ratio, 2.0, &VolatilityType::Black)?;
            for forward in [0.01, 0.5, 4000.0] {
                close(
                    model.implied_volatility(
                        forward,
                        forward / ratio,
                        2.0,
                        &VolatilityType::Black,
                    )?,
                    reference,
                    1e-13,
                );
            }
        }
        Ok(())
    }

    #[test]
    fn alpha_inversion_round_trips_atm_volatility() -> Result<()> {
        let cases = [
            (0.0, 0.0081, 0.03, VolatilityType::Normal, 0.0),
            (0.0, 0.0081, -0.004, VolatilityType::Normal, 0.0),
            (0.5, 0.0081, 0.03, VolatilityType::Normal, 0.0),
            (1.0, 0.0081, 0.03, VolatilityType::Normal, 0.0),
            (0.0, 0.25, 0.03, VolatilityType::Black, 0.0),
            (0.5, 0.25, 0.03, VolatilityType::Black, 0.0),
            (1.0, 0.11, 1.25, VolatilityType::Black, 0.0),
            (0.5, 0.30, -0.002, VolatilityType::Black, 0.03),
        ];
        for (beta, atm, forward, volatility_type, shift) in cases {
            for expiry in [0.0, 0.25, 10.0] {
                let shape = SabrShape::new(beta, -0.3, 0.6)?.with_shift(shift)?;
                let alpha = shape.alpha_from_atm(atm, forward, expiry, &volatility_type)?;
                let model = shape.with_alpha(alpha)?;
                close(
                    model.implied_volatility(forward, forward, expiry, &volatility_type)?,
                    atm,
                    1e-13 * atm,
                );
            }
        }
        Ok(())
    }

    #[test]
    fn recorded_alpha_inversion_carries_implicit_derivatives() -> Result<()> {
        let (beta, rho, nu, forward, expiry, strike) = (0.5, -0.2, 0.5, 0.03, 2.0, 0.035);
        let value_for = |atm: f64, rho: f64, nu: f64| -> Result<f64> {
            let shape = SabrShape::new(beta, rho, nu)?;
            let alpha = shape.alpha_from_atm(atm, forward, expiry, &VolatilityType::Normal)?;
            shape.with_alpha(alpha)?.implied_volatility(
                forward,
                strike,
                expiry,
                &VolatilityType::Normal,
            )
        };
        Recording::start();
        let atm = Recorded::new(0.009);
        let recorded_rho = Recorded::new(rho);
        let recorded_nu = Recorded::new(nu);
        let shape = SabrShape::new(beta, recorded_rho, recorded_nu)?;
        let alpha = shape.alpha_from_atm(
            atm,
            Recorded::from(forward),
            expiry,
            &VolatilityType::Normal,
        )?;
        let volatility = shape.with_alpha(alpha)?.implied_volatility(
            Recorded::from(forward),
            strike,
            expiry,
            &VolatilityType::Normal,
        )?;
        Recording::stop();
        close(volatility.value(), value_for(0.009, rho, nu)?, 1e-16);
        volatility.differentiate_accumulating()?;
        let bump = 1e-6;
        for (input, finite_difference) in [
            (
                atm,
                (value_for(0.009 + bump, rho, nu)? - value_for(0.009 - bump, rho, nu)?)
                    / (2.0 * bump),
            ),
            (
                recorded_rho,
                (value_for(0.009, rho + bump, nu)? - value_for(0.009, rho - bump, nu)?)
                    / (2.0 * bump),
            ),
            (
                recorded_nu,
                (value_for(0.009, rho, nu + bump)? - value_for(0.009, rho, nu - bump)?)
                    / (2.0 * bump),
            ),
        ] {
            close(input.derivative()?.value(), finite_difference, 1e-7);
        }
        Ok(())
    }

    #[test]
    fn rejects_invalid_parameters_and_domains() -> Result<()> {
        assert!(parameters(0.0, 0.5, 0.0, 0.3).is_err());
        assert!(parameters(-0.1, 0.5, 0.0, 0.3).is_err());
        assert!(parameters(0.1, 1.5, 0.0, 0.3).is_err());
        assert!(parameters(0.1, -0.1, 0.0, 0.3).is_err());
        assert!(parameters(0.1, 0.5, 1.0, 0.3).is_err());
        assert!(parameters(0.1, 0.5, -1.0, 0.3).is_err());
        assert!(parameters(0.1, 0.5, 0.0, -0.3).is_err());
        assert!(parameters(f64::NAN, 0.5, 0.0, 0.3).is_err());
        let model = parameters(0.1, 0.5, 0.0, 0.3)?;
        assert!(model.with_shift(f64::INFINITY).is_err());
        assert!(model
            .implied_volatility(-0.01, 0.02, 1.0, &VolatilityType::Normal)
            .is_err());
        assert!(model
            .implied_volatility(0.02, 0.02, -1.0, &VolatilityType::Black)
            .is_err());
        let shape = SabrShape::new(0.5, 0.0, 0.3)?;
        assert!(shape
            .alpha_from_atm(0.0, 0.03, 1.0, &VolatilityType::Black)
            .is_err());
        assert!(shape
            .alpha_from_atm(0.2, -0.03, 1.0, &VolatilityType::Black)
            .is_err());
        Ok(())
    }
}
