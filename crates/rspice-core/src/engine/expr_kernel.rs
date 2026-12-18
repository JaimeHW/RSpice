//! Compiled behavioural expressions.
//!
//! Every behavioural source of a built circuit gets a compiled kernel for its
//! expression: one entry that computes what the bytecode VM computes, and one
//! that adds the derivative evaluator's value and every Newton partial in the
//! same call. The kernels answer bit for bit as the evaluators they stand in
//! for, which stay as the reference the tests hold them to.

mod install;
mod instance;
mod lower;

pub(crate) use install::install_behavioral_kernels;
#[doc(hidden)]
pub use install::set_behavioral_kernels;

#[cfg(test)]
mod tests;
