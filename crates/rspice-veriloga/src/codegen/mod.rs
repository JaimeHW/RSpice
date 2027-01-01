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
pub(crate) mod math;
mod model;
pub(crate) mod state_renumbering;
pub(crate) mod state_slots;

pub use lookup_table::TableRangeError;
pub use model::{
    AnalogOperatorOrigin, AssignmentProgram, AssignmentStep, BytecodeProgram, CodeGenerator,
    ColumnAxis, CompiledBranchSource, CompiledModel, CompiledNoiseInjection, CompiledNoiseSource,
    CompiledParameter, CompiledShortingSwitch, CompiledZiFilterDefinition, CompiledZiPolynomial,
    DiscreteVariableRead, FormedFrom, Instruction, IntegrationTolerance, JacobianEntry,
    LookupTable, NestedDerivative, NoiseOperatorSite, PackedVariableRead, RateFlow, StampIndex,
    StampLocation, StampProgram, TableControl, TableDerivative, TableExtrapolation,
    TableInterpolation, VariableRead, ZiPolynomialLayout, ZiRuntimeLayout,
};
pub use state_renumbering::StateRenumberingError;

/// Traverse structured forward branches as postfix selects, sharing the
/// branch checks between native lowering and operand discovery. A synthetic
/// select visits `None` at the first instruction after its two arms. Nested
/// selects may all end at the same instruction. For real instructions the
/// third argument is the exclusive end of the current arm. A local written
/// within it cannot be read after that point without another definition.
pub(crate) fn visit_postfix(
    instructions: &[Instruction],
    mut visit: impl FnMut(usize, Option<&Instruction>, usize) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let mut branches: Vec<(usize, usize)> = Vec::new();
    for pc in 0..=instructions.len() {
        while branches.last().is_some_and(|(_, end)| *end == pc) {
            visit(pc, None, pc)?;
            branches.pop();
        }
        let Some(instruction) = instructions.get(pc) else {
            break;
        };
        match *instruction {
            Instruction::JumpIfFalse(skip) => {
                let else_start = (pc + 1)
                    .checked_add(skip)
                    .filter(|end| *end <= instructions.len() && *end > pc + 1)
                    .ok_or("invalid conditional branch target")?;
                let jump = else_start - 1;
                let Instruction::Jump(else_len) = instructions[jump] else {
                    return Err("conditional branch is missing its merge jump");
                };
                let end = else_start
                    .checked_add(else_len)
                    .filter(|end| *end <= instructions.len())
                    .ok_or("invalid conditional merge target")?;
                if let Some(&(parent_jump, parent_end)) = branches.last() {
                    let limit = if pc < parent_jump {
                        parent_jump
                    } else {
                        parent_end
                    };
                    if end > limit {
                        return Err("conditional branches cross arm boundaries");
                    }
                }
                branches.push((jump, end));
            }
            Instruction::Jump(skip) => {
                if !branches.last().is_some_and(|&(jump, end)| {
                    pc == jump && (pc + 1).checked_add(skip) == Some(end)
                }) {
                    return Err("unpaired conditional merge jump");
                }
            }
            _ => {
                let until =
                    branches.last().map_or(
                        instructions.len(),
                        |&(jump, end)| if pc < jump { jump } else { end },
                    );
                visit(pc, Some(instruction), until)?;
            }
        }
    }
    Ok(())
}
