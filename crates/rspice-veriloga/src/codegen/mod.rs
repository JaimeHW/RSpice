//! Code Generator for Verilog-A
//!
//! Generates simulator-ready device models from IR.
//! Produces bytecode programs for efficient simulation.

use crate::ast::BinaryOp;
use crate::error::{CodeGenError, CodeGenErrorKind, CompileError, CompileResult};
use crate::ir::{BranchEquation, DerivativeWrt, DeviceIR, IrFunction};
use crate::laplace::StateSpaceFilter;
use crate::semantic::{AnalyzedFile, AnalyzedModule};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

pub(crate) mod assignment_liveness;
pub(crate) mod cfg_bytecode;
mod generator;
pub(crate) mod grid;
mod lookup_table;
mod model;
pub(crate) mod state_renumbering;
pub(crate) mod state_slots;

pub use lookup_table::TableRangeError;
pub use model::{
    AnalogOperatorOrigin, AssignmentProgram, AssignmentStep, BytecodeProgram, CodeGenerator,
    ColumnAxis, CompiledBranchSource, CompiledModel, CompiledNoiseInjection, CompiledNoiseSource,
    CompiledParameter, CompiledShortingSwitch, CompiledZiFilterDefinition, CompiledZiPolynomial,
    FormedFrom, Instruction, JacobianEntry, LookupTable, NestedDerivative, NoiseOperatorSite,
    RateFlow, StampIndex, StampLocation, StampProgram, TableControl, TableDerivative,
    TableExtrapolation, TableInterpolation, ZiPolynomialLayout, ZiRuntimeLayout,
};
pub use state_renumbering::StateRenumberingError;
