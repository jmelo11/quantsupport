//! Evaluates compiled functions and aggregates values and derivatives across paths.

/// Evaluates residual vectors and their generated Jacobians or optional Hessians.
pub mod compiledfunction;
/// Owns a reusable native scalar calculation and the requested derivative kernels.
pub mod compiledkernel;
/// Runs multiple native outputs with explicit active inputs and comparison guards.
pub mod compiledprogram;
/// Selects whether a kernel provides first derivatives or also second derivatives.
pub mod derivativeorder;
/// Stores unnormalized path values and gradient sums from parallel reductions.
pub mod pathsums;
