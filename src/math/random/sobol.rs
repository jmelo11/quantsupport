//! Indexed standard-normal draws from an Owen-scrambled Sobol sequence.

use std::f64::consts::TAU;

use sobol_burley::sample as sobol_sample;

use crate::utils::errors::{QSError, Result};

const SOBOL_DIMENSIONS: usize = 256;
const SOBOL_SEQUENCE_LENGTH: usize = 1 << 16;

/// Return a standard normal draw for one path and zero-based normal dimension.
///
/// Paths `2k` and `2k + 1` use the same scrambled Sobol point with opposite
/// signs. Keeping the seed and coordinates fixed lets two valuations see
/// the same shocks. For a sampling error estimate use independent scrambles
/// of the experiment. The two members of an antithetic pair are dependent.
///
/// # Errors
/// Returns an error if the bounded Sobol sample index cannot be represented.
pub fn sobol_path_normal(path: usize, dimension: usize, seed: u64) -> Result<f64> {
    let pair = path / 2;
    let sample = u32::try_from(pair % SOBOL_SEQUENCE_LENGTH)
        .map_err(|_| QSError::UnexpectedErr("Sobol sample index overflow".into()))?;
    Ok(sobol_normal(
        sample,
        dimension,
        pair / SOBOL_SEQUENCE_LENGTH,
        seed,
        if path.is_multiple_of(2) { 1.0 } else { -1.0 },
    ))
}

/// Fold a public 64-bit simulation seed into the 32-bit scramble accepted by
/// `sobol_burley`, preserving changes in both halves.
const fn fold_seed(seed: u64) -> u32 {
    let bytes = seed.to_le_bytes();
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        ^ u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]])
}

/// One Owen-scrambled Sobol coordinate, padded beyond the native 256
/// dimensions by starting an independently scrambled dimension block.
fn sobol_uniform(sample_index: u32, raw_dimension: usize, sequence_block: usize, seed: u64) -> f64 {
    let dimension = u32::try_from(raw_dimension % SOBOL_DIMENSIONS).unwrap_or(0);
    let dimension_block = u32::try_from(raw_dimension / SOBOL_DIMENSIONS).unwrap_or(u32::MAX);
    let sequence_block = u32::try_from(sequence_block).unwrap_or(u32::MAX);
    let scramble = fold_seed(seed)
        .wrapping_add(dimension_block.wrapping_mul(0x9e37_79b9))
        .wrapping_add(sequence_block.wrapping_mul(0x85eb_ca6b));
    // Keep the inverse transform away from exactly 0 and 1. Scrambled Sobol
    // output is f32, so this clamp is well below its effective resolution.
    f64::from(sobol_sample(sample_index, dimension, scramble)).clamp(1.0e-12, 1.0 - 1.0e-12)
}

/// Standard-normal coordinate obtained from two Sobol dimensions through a
/// Box–Muller transform. The caller supplies the sign for antithetic pairing.
fn sobol_normal(
    sample_index: u32,
    normal_dimension: usize,
    sequence_block: usize,
    seed: u64,
    antithetic_sign: f64,
) -> f64 {
    let uniform_dimension = normal_dimension.saturating_mul(2);
    let u1 = sobol_uniform(sample_index, uniform_dimension, sequence_block, seed);
    let u2 = sobol_uniform(
        sample_index,
        uniform_dimension.saturating_add(1),
        sequence_block,
        seed,
    );
    antithetic_sign * (-2.0 * u1.ln()).sqrt() * (TAU * u2).cos()
}

#[cfg(test)]
mod tests {
    use crate::utils::errors::Result;

    use super::{sobol_path_normal, SOBOL_SEQUENCE_LENGTH};

    #[test]
    fn sobol_normals_are_repeatable_antithetic_pairs() -> Result<()> {
        for path in [
            0,
            34,
            2 * SOBOL_SEQUENCE_LENGTH - 2,
            2 * SOBOL_SEQUENCE_LENGTH,
        ] {
            for dimension in (0..32).chain([127, 128, 256]) {
                let positive = sobol_path_normal(path, dimension, 42)?;
                let repeated = sobol_path_normal(path, dimension, 42)?;
                let antithetic = sobol_path_normal(path + 1, dimension, 42)?;
                assert!(positive.is_finite());
                assert_eq!(positive.to_bits(), repeated.to_bits());
                assert_eq!(positive.to_bits(), (-antithetic).to_bits());
            }
        }
        Ok(())
    }
}
