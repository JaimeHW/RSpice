//! Expression evaluation for behavioral sources
//!
//! This module provides a fast bytecode-based expression evaluator for B-sources.
//! The design avoids string parsing in the hot loop by compiling expressions
//! to bytecode during the "link" phase.
//!
//! Example: B1 1 0 V=V(2)*I(L1) compiles to bytecode that efficiently
//! evaluates the expression using node voltages and branch currents.

mod ast;
#[doc(hidden)]
pub mod behavioral_derivative;
mod compiler;
#[cfg(test)]
mod differential_tests;
mod file_table;
mod kernel;
mod parser;
mod time_derivatives;
mod time_enclosure;
mod vm;

pub use ast::{
    BinaryOp, Expr, Function, LookupInterpolation, LookupTable, SmoothedLaw, SmoothedPwl, UnaryOp,
};
pub use compiler::compile;
#[doc(hidden)]
pub use compiler::compile_shared;
#[doc(hidden)]
pub use compiler::{
    compile_time_expression, constant_over_time, constant_value, function_uses_implicit_time,
    integral_slot,
};
pub use file_table::resolve_file_lookup_functions_with_limits;
#[doc(hidden)]
pub use file_table::{file_lookup_dependency, is_file_lookup_function};
#[doc(hidden)]
pub use kernel::{
    ExprKernelRef, ExpressionKernel, KernelDecline, Linearized, Partials, kernel_declines,
    record_kernel_decline,
};
#[doc(hidden)]
pub use kernel::{ValueKernelInstaller, register_value_kernel_installer};
pub use parser::{ParseError, parse_expression, parse_expression_strict};
#[doc(hidden)]
pub use parser::{ParseExpressionWithAbortError, parse_expression_strict_with_abort};
#[doc(hidden)]
pub use rspice_veriloga_runtime::spice_expr::{
    Derivative, EXPR_ZERO_TOLERANCE, LOGARITHM_MIN_ARGUMENT, LogarithmDomain, XYCE_ATANH_EPSILON,
    XYCE_TANH_SATURATION_THRESHOLD, normalize_expression_boundary, ordered_limit, ordered_sign,
    spice_exp_parameters, spice_waveform_parameters,
};
pub(crate) use rspice_veriloga_runtime::spice_expr::{
    derivative_pair, lookup_table_interpolate_with_derivative, real_function_pwr,
    real_function_pwr_with_derivative, real_function_pwrs, real_function_pwrs_with_derivative,
    real_pow, real_pow_with_derivative,
};
#[doc(hidden)]
pub use time_derivatives::{TimeDerivativeError, TimeDerivatives};
#[doc(hidden)]
pub use time_enclosure::{TimeBounds, TimeEnclosure, TimeInterval};
pub(crate) use vm::spice_waveform_value_and_time_derivative;
#[doc(hidden)]
pub use vm::{
    AcceptedSdtState, PhaseIntegral, SdtState, fold_program, fold_value, seeded_random,
    spice_waveform_is_periodic, spice_waveform_max_tone_cycles, spice_waveform_minimum_interval,
    wrap,
};
pub use vm::{CompiledExpr, Context, Instruction, Vm};
