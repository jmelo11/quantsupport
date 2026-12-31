//! Compiles numerical graphs into native code and owns its executable memory.

/// Reports failures in capture, graph validation, native compilation and execution.
pub mod compileerror;
/// Divides large derivative graphs into bounded native compilation units.
pub mod gradientkernel;
/// Lowers the numerical instructions and derivative calculations to Cranelift machine code.
pub mod jit;
/// Owns executable memory and checks the buffers passed to a native function.
pub mod nativekernel;
