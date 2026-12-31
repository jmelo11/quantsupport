//! Represents numerical operations, their dependencies and recorded comparisons.

/// Checks that a reused program still follows the Rust comparisons observed during capture.
pub mod comparisonguard;
/// Stores validated numerical instructions and generates derivative expressions from them.
pub mod graph;
/// Stores instruction dependencies inline while numerical programs are constructed.
pub mod operands;
/// Defines the numerical instructions accepted by the AD graph.
pub mod operation;
