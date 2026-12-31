//! Automatic differentiation compiled to native code with Cranelift.
//!
//! A calculation starts with [`Recorded`](recorded::Recorded) scalar arithmetic.
//! [`Graph`](expressions::graph::Graph) captures that arithmetic as numerical instructions,
//! and [`CompiledKernel`](execution::compiledkernel::CompiledKernel) compiles the instructions
//! and their derivatives into reusable machine code. Executing the kernel with
//! new input values reuses the code without calling the original Rust closure again.
//!
//! By default, [`DerivativeOrder::First`](execution::derivativeorder::DerivativeOrder::First)
//! generates a value and gradient. Select
//! [`DerivativeOrder::Second`](execution::derivativeorder::DerivativeOrder::Second)
//! to also calculate Hessian-vector products and dense Hessians.
//!
//! For calculations with several outputs, [`CompiledFunction`](execution::compiledfunction::CompiledFunction)
//! generates Jacobians and optional output Hessians.
//! [`ImplicitDerivatives`](implicitderivatives::ImplicitDerivatives) connects those
//! partial derivatives through a calibrated system. Library pricers manage their
//! own [`Recording`](recording::Recording) scopes and market-input registration,
//! so an application can request sensitivities through the pricing interface.
//!
//! ```
//! use quantsupport::prelude::*;
//! let graph = Graph::trace(&[2.0, 3.0], |x| x[0] * x[0] + x[0] * x[1])?;
//! let first = graph.compile()?;
//! let mut gradient = [0.0; 2];
//! assert_eq!(first.value_and_grad(&[2.0, 3.0], &mut gradient)?, 10.0);
//! assert_eq!(gradient, [7.0, 2.0]);
//! let second = graph.compile_with_order(DerivativeOrder::Second)?;
//! let mut hessian = [0.0; 4];
//! second.value_grad_hessian(&[2.0, 3.0], &mut gradient, &mut hessian)?;
//! assert_eq!(hessian, [2.0, 1.0, 1.0, 0.0]);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

/// Generates native code and reports compilation and execution errors.
pub mod compiler;
/// Evaluates compiled calculations and their requested derivatives.
pub mod execution;
/// Describes numerical graphs and the comparisons recorded during capture.
pub mod expressions;
/// Connects calibrated states to their inputs through implicit first and second derivatives.
pub mod implicitderivatives;
/// Represents persistent numerical values and arithmetic inside a compiler capture.
pub mod recorded;
/// Manages pricing captures and restores enclosing captures after isolated work.
pub mod recording;
/// Defines the numerical operations shared by plain and recorded scalar calculations.
pub mod scalar;
