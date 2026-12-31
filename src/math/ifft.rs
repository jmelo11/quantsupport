//! Inverse Fast Fourier Transform (with 1/N normalisation).
//!
//! The inverse transform recovers the original samples from their Fourier
//! coefficients and divides each result by the sample count. It updates the
//! [complex numbers](crate::math::fft::Complex) in place. The number of samples
//! must be a power of two. Empty and single-element slices remain unchanged.
//!
//! # Example
//! ```
//! use quantsupport::prelude::*;
//!
//! // Only the zero-frequency coefficient is nonzero, so the signal is constant.
//! let mut samples = [Complex::new(0.0, 0.0); 4];
//! samples[0] = Complex::new(8.0, 0.0);
//! ifft(&mut samples)?;
//! for sample in samples {
//!     assert!((sample.re() - 2.0_f64).abs() < 1e-12);
//!     assert!(sample.im().abs() < 1e-12);
//! }
//! # Ok::<(), quantsupport::prelude::QSError>(())
//! ```

use crate::{
    ad::scalar::Scalar,
    math::fft::{fft_core, Complex},
    utils::errors::{QSError, Result},
};

/// Computes the inverse DFT in-place (with 1/N normalisation).
///
/// Lengths greater than one must be powers of two. Empty and singleton slices are no-ops.
///
/// # Errors
/// Returns [`QSError::InvalidValueErr`] when a length greater than one is not a power of two.
#[allow(clippy::cast_precision_loss)]
pub fn ifft<T: Scalar>(data: &mut [Complex<T>]) -> Result<()> {
    let n = data.len();
    if n <= 1 {
        return Ok(());
    }
    if !n.is_power_of_two() {
        return Err(QSError::InvalidValueErr(
            "IFFT length must be a power of two".into(),
        ));
    }

    // Run the core with inverse twiddle direction.
    fft_core(data, false)?;

    // Normalise by 1/N.
    let inv_n = T::scalar(1.0 / n as f64);
    for x in data.iter_mut() {
        *x = *x * inv_n;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::ifft;
    use crate::{
        math::fft::{fft, Complex},
        utils::errors::{QSError, Result},
    };

    #[test]
    fn inverse_transform_recovers_real_and_complex_samples() -> Result<()> {
        for (length, imaginary_scale) in [(8, 0.0), (4, 0.5)] {
            let original: Vec<_> = (0..length)
                .map(f64::from)
                .map(|sample| Complex::new(sample, sample * imaginary_scale))
                .collect();
            let mut recovered = original.clone();
            fft(&mut recovered)?;
            ifft(&mut recovered)?;
            for (actual, expected) in recovered.iter().zip(&original) {
                assert!((actual.re() - expected.re()).abs() < 1e-10);
                assert!((actual.im() - expected.im()).abs() < 1e-10);
            }
        }
        Ok(())
    }

    #[test]
    fn inverse_transform_rejects_six_samples() {
        let mut data = [Complex::new(0.0, 0.0); 6];
        assert!(matches!(ifft(&mut data), Err(QSError::InvalidValueErr(_))));
    }
}
