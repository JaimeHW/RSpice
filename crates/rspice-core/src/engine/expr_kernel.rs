//! Compiled behavioural expressions.
//!
//! Every behavioural source of a built circuit gets a compiled kernel for its
//! expression: one entry that computes what the bytecode VM computes, and one
//! that adds the derivative evaluator's value and every Newton partial in the
//! same call. The kernels answer bit for bit as the evaluators they stand in
//! for, which stay as the reference the tests hold them to.

mod bound;
mod install;
mod instance;
mod lower;

/// Compiled kernels: machine code natively, and in the browser a
/// WebAssembly module its worker installs when they compile.
#[cfg(feature = "veriloga-native")]
use rspice_veriloga::spice_kernel::NativeKernels as Kernels;
#[cfg(not(feature = "veriloga-native"))]
use rspice_veriloga::spice_kernel::WasmKernels as Kernels;

/// Whether this host compiles kernels: always natively, and in the browser
/// where its worker's WebAssembly JIT qualified. An unqualified host keeps
/// the evaluator.
fn kernels_available() -> bool {
    #[cfg(feature = "veriloga-native")]
    {
        true
    }
    #[cfg(not(feature = "veriloga-native"))]
    {
        Kernels::available()
    }
}

/// Compile `kernels`, the expressions of the owners `owners` names, in order.
fn compile_kernels(
    kernels: &[&rspice_veriloga::spice_kernel::Kernel],
    owners: impl FnOnce() -> Vec<&'static str>,
) -> Result<Kernels, rspice_veriloga::spice_kernel::JitError> {
    #[cfg(feature = "veriloga-native")]
    {
        let _ = owners;
        Kernels::compile(kernels)
    }
    #[cfg(not(feature = "veriloga-native"))]
    {
        Kernels::compile(kernels, &owners())
    }
}

#[doc(hidden)]
pub use install::{install_behavioral_source_kernels, set_behavioral_kernels};

#[cfg(test)]
mod tests;
