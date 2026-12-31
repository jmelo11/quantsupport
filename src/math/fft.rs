//! Radix-2 Cooley–Tukey fast Fourier transform (forward DFT).
//!
//! The transform updates the real and imaginary parts of each
//! [complex sample](crate::math::fft::Complex) in place using the
//! [scalar operations](crate::ad::scalar::Scalar) of `T`. The length must be a power of two.
//! Empty and single-element slices remain unchanged.
//!
//! # Example
//! ```
//! use quantsupport::prelude::*;
//!
//! let mut data: Vec<Complex<f64>> = vec![
//!     Complex::new(1.0, 0.0),
//!     Complex::new(1.0, 0.0),
//!     Complex::new(1.0, 0.0),
//!     Complex::new(1.0, 0.0),
//! ];
//! fft(&mut data).unwrap();
//! assert!((data[0].re() - 4.0).abs() < 1e-12);
//! ```

use crate::{
    ad::scalar::Scalar,
    utils::errors::{QSError, Result},
};

/// Real and imaginary components of a Fourier sample.
///
/// Both components use the same [`Scalar`] type. Use `f64` for numerical
/// values or `Recorded` to differentiate through the transform.
#[derive(Clone, Copy, Debug)]
pub struct Complex<T> {
    /// Real part.
    re: T,
    /// Imaginary part.
    im: T,
}

impl<T: Scalar> Complex<T> {
    /// Real part.
    #[must_use]
    pub const fn re(&self) -> T {
        self.re
    }

    /// Imaginary part.
    #[must_use]
    pub const fn im(&self) -> T {
        self.im
    }
}

impl<T: Scalar> Complex<T> {
    /// Creates a new complex number.
    #[inline]
    pub const fn new(re: T, im: T) -> Self {
        Self { re, im }
    }

    /// The complex zero.
    #[inline]
    #[must_use]
    pub fn zero() -> Self {
        Self {
            re: T::zero(),
            im: T::zero(),
        }
    }
}

/// Complex addition.
impl<T: Scalar> std::ops::Add for Complex<T> {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self {
            re: self.re.add_val(rhs.re),
            im: self.im.add_val(rhs.im),
        }
    }
}

/// Complex subtraction.
impl<T: Scalar> std::ops::Sub for Complex<T> {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self {
            re: self.re.sub_val(rhs.re),
            im: self.im.sub_val(rhs.im),
        }
    }
}

/// Complex multiplication.
impl<T: Scalar> std::ops::Mul for Complex<T> {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        Self {
            re: self.re.mul_val(rhs.re).sub_val(self.im.mul_val(rhs.im)),
            im: self.re.mul_val(rhs.im).add_val(self.im.mul_val(rhs.re)),
        }
    }
}

/// Scalar multiplication (real × complex).
impl<T: Scalar> std::ops::Mul<T> for Complex<T> {
    type Output = Self;
    #[inline]
    fn mul(self, s: T) -> Self {
        Self {
            re: self.re.mul_val(s),
            im: self.im.mul_val(s),
        }
    }
}

/// Computes the forward DFT in-place using the Cooley–Tukey radix-2 algorithm.
///
/// Lengths greater than one must be powers of two. Empty and singleton slices are no-ops.
///
/// # Errors
/// Returns [`QSError::InvalidValueErr`] when a length greater than one is not a power of two.
pub fn fft<T: Scalar>(data: &mut [Complex<T>]) -> Result<()> {
    fft_core(data, true)
}

/// Shared core for forward / inverse FFT.
///
/// `forward = false` selects the inverse sign but does not normalize by length;
/// [`ifft`](crate::math::ifft::ifft) performs that normalization.
///
/// # Errors
/// Returns an error when a length greater than one is not a power of two.
#[allow(clippy::cast_precision_loss)]
pub fn fft_core<T: Scalar>(data: &mut [Complex<T>], forward: bool) -> Result<()> {
    let n = data.len();
    if n <= 1 {
        return Ok(());
    }
    if !n.is_power_of_two() {
        return Err(QSError::InvalidValueErr(
            "FFT length must be a power of two".into(),
        ));
    }

    let log_n = n.trailing_zeros();
    let angle_sign: f64 = if forward { -1.0 } else { 1.0 };

    // Bit-reversal permutation.
    bit_reverse_permute(data, log_n);

    // Cooley–Tukey butterfly stages.
    let mut step: usize = 2;
    while step <= n {
        let half = step / 2;
        let angle_step = angle_sign * 2.0 * std::f64::consts::PI / step as f64;

        let mut group = 0;
        while group < n {
            for j in 0..half {
                let theta = angle_step * j as f64;
                let twiddle = Complex::new(T::scalar(theta.cos()), T::scalar(theta.sin()));
                let even_idx = group + j;
                let odd_idx = even_idx + half;
                let t = twiddle * data[odd_idx];
                let u = data[even_idx];
                data[even_idx] = u + t;
                data[odd_idx] = u - t;
            }
            group += step;
        }
        step *= 2;
    }

    Ok(())
}

/// In-place bit-reversal permutation.
fn bit_reverse_permute<T: Copy>(data: &mut [Complex<T>], log_n: u32) {
    let n = data.len();
    for i in 0..n {
        let rev = i.reverse_bits() >> (usize::BITS - log_n);
        if i < rev {
            data.swap(i, rev);
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::{fft, Complex};
    use crate::ad::{recorded::Recorded, recording::Recording, scalar::Scalar};

    const EPS: f64 = 1e-10;

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < EPS
    }

    // FFT of all ones (DC signal) → [N, 0, 0, …, 0].
    #[test]
    fn dc_signal() -> crate::TestResult {
        let n = 4;
        let mut data: Vec<Complex<f64>> = vec![Complex::new(1.0, 0.0); n];
        fft(&mut data)?;
        assert!(approx(data[0].re, 4.0));
        for item in data.iter().skip(1) {
            assert!(approx(item.re, 0.0));
            assert!(approx(item.im, 0.0));
        }
        Ok(())
    }

    // FFT of delta: [1, 0, 0, …] → all ones.
    #[test]
    fn delta_function() -> crate::TestResult {
        let n = 8;
        let mut data: Vec<Complex<f64>> = vec![Complex::new(0.0, 0.0); n];
        data[0] = Complex::new(1.0, 0.0);
        fft(&mut data)?;
        for item in &data {
            assert!(approx(item.re, 1.0));
            assert!(approx(item.im, 0.0));
        }
        Ok(())
    }

    // Non-power-of-two should error.
    #[test]
    fn non_power_of_two() {
        let mut data: Vec<Complex<f64>> = vec![Complex::new(0.0, 0.0); 6];
        assert!(fft(&mut data).is_err());
    }

    // Parseval's theorem: sum |X[k]|² = N * sum |x[n]|².
    #[test]
    fn parseval() -> crate::TestResult {
        let original: Vec<Complex<f64>> = vec![
            Complex::new(1.0, 0.0),
            Complex::new(2.0, 0.0),
            Complex::new(3.0, 0.0),
            Complex::new(4.0, 0.0),
        ];
        let energy_time: f64 = original
            .iter()
            .map(|z| f64::mul_add(z.im, z.im, z.re * z.re))
            .sum();
        let mut data = original;
        fft(&mut data)?;
        let energy_freq: f64 = data
            .iter()
            .map(|z| f64::mul_add(z.im, z.im, z.re * z.re))
            .sum();
        assert!(approx(energy_freq, 4.0 * energy_time));
        Ok(())
    }

    // FFT with Recorded scalars.
    #[test]
    fn adreal_fft_derivative() -> crate::TestResult {
        Recording::start();
        let n = 4;
        let x0 = Recorded::new(1.0);
        let c = Recorded::scalar(1.0);
        let z = Recorded::scalar(0.0);
        let mut data: Vec<Complex<Recorded>> = vec![
            Complex::new(x0, z),
            Complex::new(c, z),
            Complex::new(c, z),
            Complex::new(c, z),
        ];
        fft(&mut data)?;
        // X[0] = sum of all inputs = x0 + 1 + 1 + 1 = x0 + 3
        assert!(approx(data[0].re.value(), f64::from(n)));
        Recording::stop();
        Ok(())
    }
}
