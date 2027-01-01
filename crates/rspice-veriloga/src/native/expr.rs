//! Architecture-independent lowering from canonical IR to native ops.
//!
//! The front half of the JIT: canonical IR becomes a [`NativeProgram`], a flat
//! list of register-machine operations that an architecture backend can encode
//! without knowing anything about Verilog-A. Stateful operators are resolved
//! to concrete slot assignments here, and branch unknowns to runtime column
//! mappings, so the encoder never has to reason about solver structure.
//!
//! Keeping this stage architecture-neutral is what makes a second backend a
//! matter of writing an encoder rather than a second compiler.

use super::{JitError, JitResult};
use crate::array_index::checked_array_slot;
use crate::ast::AccessKind;
use crate::canonical_ir::FROZEN_DERIVATIVE_UNARY;
use crate::canonical_ir::hir::conditional_chain;
use crate::canonical_ir::state::CanonicalStateOperator;
use crate::canonical_ir::{
    EquationId, ExprId, HirAnalogOperator, HirExprKind, HirLimiterArgument, MirEquationKind,
    MirModel, NodeId,
};
pub(crate) use crate::codegen::math::{
    BinaryMathOp, UnaryMathOp, constant_binary_math, constant_unary_math,
};
use crate::codegen::math::{binary_math_op, unary_math_op};
use crate::codegen::{
    BytecodeProgram, CompiledModel, Instruction, LookupTable, TableDerivative, ZiRuntimeLayout,
};
use crate::derivative_rules::{
    Arithmetic, Condition, Flat, Guard, GuardExpr, Member, Relation, SHADOW_MARKER, Selection,
    guard_snapshot,
};
use crate::integer_runtime::{
    IntegerArithmeticOperation, IntegerBinaryOperation as RuntimeIntegerBinaryOperation,
    integer_binary, real_to_integer, shift_count,
};
use crate::vm::{CURRENT_PAIR_GROUND, terminal_pair_current_index};
use rspice_veriloga_runtime::{LIMEXP_MAX, LIMEXP_THRESHOLD, LIMITED_EXP_THRESHOLD};
use smol_str::SmolStr;
use std::collections::HashMap;

#[path = "expr/higher_derivatives.rs"]
mod higher_derivatives;

/// Lift the VM's structured forward branches back to expression selects. The
/// executable SSA lowering restores branches around operations that can fail.
fn postfix_bytecode(
    instructions: &[Instruction],
) -> Result<std::borrow::Cow<'_, [Instruction]>, &'static str> {
    if !instructions.iter().any(|op| {
        matches!(
            op,
            Instruction::JumpIfFalse(_)
                | Instruction::Jump(_)
                | Instruction::StoreLocal(_)
                | Instruction::LoadLocal(_)
        )
    }) {
        return Ok(std::borrow::Cow::Borrowed(instructions));
    }
    let mut output = Vec::with_capacity(instructions.len());
    // For each definition retain its first operand and the end of its
    // containing arm. Check each saved subtree only once.
    let mut locals: Vec<(usize, usize)> = Vec::new();
    crate::codegen::visit_postfix(instructions, |pc, instruction, until| {
        match instruction {
            // A local names an already computed value. SaveTop keeps the
            // first use on the stack. Recall aliases that SSA result, so
            // a saved operator never runs a second time or moves branches.
            Some(&Instruction::StoreLocal(slot)) => {
                if slot != locals.len()
                    || pc + 1 >= until
                    || !matches!(instructions.get(pc + 1), Some(Instruction::LoadLocal(i)) if *i == slot)
                {
                    return Err("unstructured assignment local");
                }
                let mut start = output.len();
                let mut needed = 1usize;
                while needed != 0 {
                    start = start.checked_sub(1).ok_or("incomplete saved assignment")?;
                    let arity = match &output[start] {
                        Instruction::StoreLocal(previous) => {
                            start = locals[*previous].0;
                            0
                        }
                        Instruction::LoadLocal(_)
                        | Instruction::PushVariable(_)
                        | Instruction::PushVoltage(..)
                        | Instruction::PushCurrent(..)
                        | Instruction::PushBranchCurrent(_)
                        | Instruction::PushSimParamValue(_)
                        | Instruction::PushSimParamPresent(_)
                        | Instruction::PushPortConnected(_)
                        | Instruction::Analysis(_)
                        | Instruction::PushTemperature
                        | Instruction::PushTime
                        | Instruction::PushVt
                        | Instruction::PushVtPerKelvin
                        | Instruction::PushMfactor => 0,
                        Instruction::TangentProduct(op) => op.operands(),
                        Instruction::SumProductsDiv(n) => n.saturating_mul(2).saturating_add(1),
                        Instruction::TableGrid { dimensions, .. } => usize::from(*dimensions),
                        Instruction::ZiState(layout) | Instruction::ZiStateDerivative(layout) => {
                            layout.operand_count()
                        }
                        Instruction::Limexp
                        | Instruction::LimitedExp
                        | Instruction::TableLookup(_)
                        | Instruction::NamedLimiterPrevious(_)
                        | Instruction::DdtState(_)
                        | Instruction::RowIntegratedDdt
                        | Instruction::IdtJacobian
                        | Instruction::LaplaceState(_)
                        | Instruction::LaplaceStateDerivative(_)
                        | Instruction::ArrayIndex { .. }
                        | Instruction::PushVariableDyn(_)
                        | Instruction::PushDiscreteVariableDyn(_) => 1,
                        Instruction::CheckedValue
                        | Instruction::DiscreteValue
                        | Instruction::PushPackedVariableDyn(_)
                        | Instruction::IntegerArithmetic(_)
                        | Instruction::Shl
                        | Instruction::Shr
                        | Instruction::BitAnd
                        | Instruction::BitOr
                        | Instruction::BitXor
                        | Instruction::TableDerivativeApply(_)
                        | Instruction::TableHigherDerivativeApply(..)
                        | Instruction::LimitState(_)
                        | Instruction::NamedLimiterStore(_)
                        | Instruction::DdtDerivativeState(_)
                        | Instruction::RowIntegratedDdtDerivative
                        | Instruction::IdtState(_)
                        | Instruction::AbsDelayState(_) => 2,
                        Instruction::IdtDerivativeState(_)
                        | Instruction::SlewState(_)
                        | Instruction::AbsDelayStateMax(_) => 3,
                        Instruction::IdtModState(_)
                        | Instruction::TransitionState(_)
                        | Instruction::AbsDelayStateDerivative(_)
                        | Instruction::AbsDelayStateMixedDerivative(_) => 4,
                        Instruction::TransitionStateDerivative(_)
                        | Instruction::AbsDelayStateDerivativeMax(_)
                        | Instruction::AbsDelayStateMixedDerivativeMax(_) => 5,
                        Instruction::IdtModDerivativeState(_)
                        | Instruction::SlewStateDerivative(_) => 6,
                        other => crate::device::pure_parameter_arity(other)
                            .ok_or("unsupported saved assignment")?,
                    };
                    needed = (needed - 1)
                        .checked_add(arity)
                        .ok_or("invalid saved assignment arity")?;
                }
                locals.push((start, until));
                output.push(Instruction::StoreLocal(slot));
            }
            Some(&Instruction::LoadLocal(slot)) => {
                if pc > 0 && matches!(instructions[pc-1], Instruction::StoreLocal(i) if i == slot) {
                    return Ok(());
                }
                if locals.get(slot).is_none_or(|&(_, until)| pc >= until) {
                    return Err("assignment local is unavailable on this path");
                }
                output.push(Instruction::LoadLocal(slot));
            }
            op => output.push(op.cloned().unwrap_or(Instruction::IfElse)),
        }
        Ok(())
    })?;
    Ok(std::borrow::Cow::Owned(output))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    Assignment,
    ParameterDefault,
    StaticCondition,
    StampValue,
    Jacobian,
    ReactiveJacobian,
}

const fn entry_kind_has_direct_zi_assignment(entry_kind: EntryKind) -> bool {
    matches!(
        entry_kind,
        EntryKind::StampValue | EntryKind::Jacobian | EntryKind::ReactiveJacobian
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum VoltageNode {
    Terminal(usize),
    Internal(usize),
    Ground,
}

/// The operator of a [`NativeOp::FramedDerivative`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[repr(u8)]
pub(crate) enum FramedOperator {
    Ddt = 0,
    Idt = 1,
    Laplace = 2,
    AbsDelay = 3,
    AbsDelayMax = 4,
    AbsDelayMixed = 5,
    AbsDelayMixedMax = 6,
    IdtMod = 7,
}

impl FramedOperator {
    /// Bits below a packed slot ([`Self::pack`]).
    #[cfg(any(
        feature = "native",
        all(feature = "wasm-jit", any(target_arch = "wasm32", test))
    ))]
    const BITS: u32 = 3;

    /// The operator's own operands, before the column.
    pub(crate) const fn operands(self) -> usize {
        match self {
            Self::Laplace => 1,
            Self::Ddt => 2,
            Self::Idt => 3,
            Self::AbsDelay | Self::AbsDelayMixed => 4,
            Self::AbsDelayMax | Self::AbsDelayMixedMax => 5,
            Self::IdtMod => 6,
        }
    }

    /// The operation this one stands in for at `slot`: the helper it falls
    /// through to without a frame, and so the effects it has.
    pub(crate) const fn delegate(self, slot: usize) -> NativeOp {
        match self {
            Self::Ddt => NativeOp::DdtDerivativeState(slot),
            Self::Idt => NativeOp::IdtDerivativeState(slot),
            Self::Laplace => NativeOp::LaplaceStateDerivative(slot),
            Self::AbsDelay => NativeOp::AbsDelayStateDerivative(slot),
            Self::AbsDelayMax => NativeOp::AbsDelayStateDerivativeMax(slot),
            Self::AbsDelayMixed => NativeOp::AbsDelayStateMixedDerivative(slot),
            Self::AbsDelayMixedMax => NativeOp::AbsDelayStateMixedDerivativeMax(slot),
            Self::IdtMod => NativeOp::IdtModDerivativeState(slot),
        }
    }

    /// The operator as a Verilog-A module spells it.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    pub(crate) const fn verilog_name(self) -> &'static str {
        match self {
            Self::Ddt => "ddt",
            Self::Idt => "idt",
            Self::IdtMod => "idtmod",
            Self::Laplace => "laplace",
            Self::AbsDelay | Self::AbsDelayMax | Self::AbsDelayMixed | Self::AbsDelayMixedMax => {
                "absdelay"
            }
        }
    }

    /// The kind of site a periodic frame lists this operator's slot under.
    #[cfg(feature = "native")]
    pub(crate) const fn kind(self) -> crate::vm::PeriodicOperatorKind {
        use crate::vm::PeriodicOperatorKind as Kind;
        match self {
            Self::Ddt => Kind::Derivative,
            Self::Idt => Kind::Integral,
            Self::IdtMod => Kind::WrappedIntegral,
            Self::Laplace => Kind::Laplace,
            Self::AbsDelay | Self::AbsDelayMax | Self::AbsDelayMixed | Self::AbsDelayMixedMax => {
                Kind::Delay
            }
        }
    }

    /// The operator and `slot` as the one integer a helper call carries.
    #[cfg(feature = "native")]
    pub(crate) fn pack(self, slot: usize) -> usize {
        (slot << Self::BITS) | self as usize
    }

    /// The operator and slot [`Self::pack`] wrote.
    #[cfg(any(
        feature = "native",
        all(feature = "wasm-jit", any(target_arch = "wasm32", test))
    ))]
    pub(crate) fn unpack(packed: usize) -> Option<(Self, usize)> {
        let operator = match packed & ((1 << Self::BITS) - 1) {
            0 => Self::Ddt,
            1 => Self::Idt,
            2 => Self::Laplace,
            3 => Self::AbsDelay,
            4 => Self::AbsDelayMax,
            5 => Self::AbsDelayMixed,
            6 => Self::AbsDelayMixedMax,
            7 => Self::IdtMod,
            _ => return None,
        };
        Some((operator, packed >> Self::BITS))
    }
}

/// Push operator derivative `op`, whose operands the caller has already
/// popped from `depth` as `op` pops them, or, at a site whose derivatives are
/// recorded, the program's column and the framed derivative.
fn push_operator_derivative(
    ops: &mut Vec<NativeOp>,
    depth: usize,
    max_stack_depth: &mut usize,
    limits: &NativeLoweringLimits<'_>,
    operator: FramedOperator,
    slot: usize,
    op: NativeOp,
) {
    match limits.framed_column() {
        Some(column) => {
            // The column rides above the operands until the call takes it.
            *max_stack_depth = (*max_stack_depth).max(depth + operator.operands());
            ops.push(NativeOp::Const(column));
            ops.push(NativeOp::FramedDerivative { operator, slot });
        }
        None => ops.push(op),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum NativeOp {
    /// Whether this dispatch may evaluate and capture analog task arguments.
    AnalogTasksEnabled,
    /// Preserve the task guard's finite-value contract before its arguments.
    AnalogTaskGuard,
    /// Append one source-ordered call to the current candidate journal.
    AnalogFinish(u32),
    /// Append one output task (`$strobe`, `$display`, ...) with its numeric
    /// operands, in source order, to the current candidate journal.
    AnalogOutput {
        site: u32,
        kind: rspice_veriloga_runtime::AnalogTaskKind,
        arguments: usize,
    },
    /// Record a counter write: operands are new value and absolute slot.
    RecordAnalogCounter,
    /// Call the value-returning system function at `site` with `operands`
    /// stack operands, which its value replaces.
    SystemCall {
        site: u32,
        operands: u16,
    },
    /// Replace the target value on the stack with output `index` of the
    /// latest call at `site`, when that call assigned it.
    SystemOutput {
        site: u32,
        index: u32,
    },
    Const(f64),
    LoadParam(usize),
    LoadParamGiven(usize),
    LoadPortConnected(usize),
    LoadVoltage {
        pos: VoltageNode,
        neg: VoltageNode,
    },
    LoadCurrent(usize),
    LoadPriorCurrent(usize),
    LoadInternalVoltage(usize),
    LoadVariable(usize),
    LoadVariableDyn {
        base: usize,
        len: usize,
        lower: i64,
    },
    /// Expanded into two reads of one SSA selector and a validity check before
    /// target encoding. This is never a target-specific helper operation.
    LoadDiscreteVariableDyn {
        base: usize,
        validity_base: usize,
        len: usize,
        lower: i64,
    },
    /// Expanded to checked chunk reads before target encoding.
    LoadPackedVariableDyn {
        base: usize,
        validity_base: usize,
        len: usize,
        layout: crate::array_index::PackedArrayLayout,
    },
    LoadBranchUnknown(usize),
    LoadTemperature,
    LoadThermalVoltage,
    /// k/q, the factor `$vt(T)` multiplies its temperature by.
    LoadThermalVoltagePerKelvin,
    LoadTime,
    Analysis(u8),
    LoadMfactor,
    LoadSimParamValue(rspice_veriloga_runtime::SimulationParameter),
    LoadSimParamPresent(rspice_veriloga_runtime::SimulationParameter),
    Add,
    Sub,
    Mul,
    Div,
    AddConst(f64),
    SubConst(f64),
    MulConst(f64),
    DivConst(f64),
    SubFromConst(f64),
    DivFromConst(f64),
    Neg,
    Abs,
    Square,
    Sqrt,
    Compare(CompareOp),
    CompareConst(CompareOp, f64),
    Logical(LogicalOp),
    LogicalConst(LogicalOp, bool),
    IfElse,
    Extremum(ExtremumOp),
    ExtremumConst(ExtremumOp, f64),
    ExtremumConstLhs(ExtremumOp, f64),
    UnaryMath(UnaryMathOp),
    BinaryMath(BinaryMathOp),
    /// One-rounding (a*b)/(c*d), used after symbolic differentiation.
    ProductRatio,
    /// Range-protected sum of `terms` products divided by the final operand.
    SumProductsDiv(usize),
    CheckedValue,
    /// A further derivative of a ddx readback. Validate both operands,
    /// but retain the operator response during small-signal probes.
    CheckedTangent,
    /// Validate the left discrete-input validity flag and return the right numeric value.
    DiscreteValue,
    CheckedArrayIndex {
        len: usize,
        lower: i64,
    },
    IntegerCast,
    IntegerBinary(IntegerBinaryOp),
    IntegerShiftConst(IntegerBinaryOp, u8),
    IntegerBinaryConst(IntegerBinaryOp, i64),
    TableLookup(usize),
    TableGrid {
        slot: usize,
        dimensions: u8,
        orders: u32,
    },
    TableDerivativeApply(usize, TableDerivative),
    LimitState(usize),
    LimiterPrevious(usize),
    LimiterStore(usize),
    LaplaceState(usize),
    LaplaceStateDerivative(usize),
    ZiState(ZiRuntimeLayout),
    ZiStateDerivative(ZiRuntimeLayout),
    TimerState(usize),
    TransitionState(usize),
    TransitionStateDerivative(usize),
    SlewState(usize),
    SlewStateDerivative(usize),
    AbsDelayState(usize),
    AbsDelayStateMax(usize),
    AbsDelayStateDerivative(usize),
    AbsDelayStateDerivativeMax(usize),
    AbsDelayStateMixedDerivative(usize),
    AbsDelayStateMixedDerivativeMax(usize),
    CrossState(usize),
    AboveState(usize),
    LastCrossingState(usize),
    WhiteNoise,
    FlickerNoise,
    DdtState(usize),
    DdtDerivativeState(usize),
    IdtState(usize),
    IdtJacobian,
    IdtModState(usize),
    IdtDerivativeState(usize),
    IdtModDerivativeState(usize),
    /// An operator derivative at a `ddt`, or at a site a periodic solver may
    /// carry as an unknown: the operator's own operands, then the column the
    /// program differentiates along
    /// ([`crate::vm::encode_derivative_column`]). Under a periodic frame
    /// listing the site, the frame records the derivative along that column
    /// and supplies the output's tangent; anywhere else it is the operator's
    /// own derivative, which a transient step's Newton load records at a
    /// `ddt`.
    FramedDerivative {
        operator: FramedOperator,
        slot: usize,
    },
    /// Read one per-evaluation prelude slot.
    ///
    /// The slot array is `EvalContext::prelude_slots`: scratch a CFG prelude
    /// publishes its shared values into once per evaluation, so an entry that
    /// needs one reads it rather than recomputing its whole cone. Neither
    /// analog state nor a model variable — it lives exactly as long as one
    /// evaluation.
    LoadPreludeSlot(usize),
    /// Immutable procedural state at the start of this numerical evaluation.
    /// This buffer is distinct from the variable slots assignments publish.
    LoadEvaluationState(usize),
    /// Checked absolute dense snapshot slot supplied by one SSA operand.
    LoadEvaluationStateDyn,
    /// Publish one value into a per-evaluation prelude slot, and yield it.
    ///
    /// The only operation in this vocabulary whose point is its side effect.
    /// It is an identity on its operand so that it needs no new value kind and
    /// no publication metadata beside the program: the store rides in the
    /// instruction stream where the value is computed, which is what keeps
    /// that value’s live range from stretching to the exit.
    StorePreludeSlot(usize),
    /// Publish a canonical readback into the validated model-variable array.
    /// Like a prelude publication, this yields its operand unchanged.
    StoreVariable(usize),
    /// Call a SPICE behavioural-expression function on the call's operand
    /// count, replacing them with its result. Only compiled SPICE expressions
    /// emit it; see [`crate::jit::spice`].
    SpiceCall(crate::jit::spice::SpiceCall),
    /// A product of two derivative directions. The AC tape must see its
    /// factors separately before it can replay either of them.
    TangentProduct(crate::small_signal::Product),
    /// A numeric guard on a derivative must keep its physical truth value
    /// while the AC tape isolates individual tangent contributions.
    TangentCompare(CompareOp),
    /// Postfix-only aliases for a repeated expression. The SSA lift binds
    /// the current result once, then reuses its value ID without emitting
    /// a load or store. Counting back from the latest save lets complete
    /// postfix programs concatenate without renumbering.
    SaveTop,
    Recall(usize),
    /// A variable load whose reaching assignment was proven to be a fixed
    /// guard snapshot in this phase. Used only for JIT history scheduling.
    LoadFixedGuard(usize),
}

impl NativeOp {
    /// Input-independent parameter arithmetic includes checked integer
    /// operations. An invalid guard still reports its error before either arm.
    pub(super) fn fixed_guard_op(self) -> bool {
        match self {
            Self::LoadParam(_)
            | Self::LoadParamGiven(_)
            | Self::LoadPortConnected(_)
            | Self::LoadFixedGuard(_)
            | Self::Const(_)
            | Self::Recall(_) => true,
            Self::Analysis(id) => super::ssa::fixed_analysis(id),
            _ => native_op_stack_effect(&self).0 > 0 && is_parameter_default_op(&self),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompareOp {
    Gt,
    Lt,
    Ge,
    Le,
    Eq,
    Ne,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogicalOp {
    And,
    Or,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExtremumOp {
    Min,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IntegerBinaryOp {
    Shl,
    Shr,
    BitAnd,
    BitOr,
    BitXor,
    Arithmetic(IntegerArithmeticOperation),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NativeProgram {
    analog_occurrence_source: Option<crate::analog_occurrences::AnalogOccurrenceSource>,
    ops: Vec<NativeOp>,
    max_stack_depth: usize,
    current_pair_dependencies: Vec<usize>,
    prior_current_dependencies: Vec<usize>,
    branch_unknown_dependencies: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BranchUnknownRuntimeMapping {
    pub(crate) runtime_index: usize,
    pub(crate) inverted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PriorCurrentProbe {
    pub(crate) pos: usize,
    pub(crate) neg: usize,
    pub(crate) current_index: usize,
    pub(crate) inverted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CanonicalDerivativeAxis {
    Node(NodeId),
    Branch(usize),
    LimiterCorrection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DdxProjection {
    Potential(Option<NodeId>, Option<NodeId>),
    Branch {
        runtime_index: usize,
        inverted: bool,
    },
}

impl CanonicalDerivativeAxis {
    fn shadow_suffix(self) -> String {
        match self {
            Self::Node(node) => format!("{SHADOW_MARKER}{}", usize::from(node)),
            Self::Branch(branch) => format!("{SHADOW_MARKER}I{branch}"),
            Self::LimiterCorrection => format!("{SHADOW_MARKER}L"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeIdentifierSlot {
    Parameter(usize),
    Variable(usize),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NativeIdentifierIndex {
    slots: HashMap<SmolStr, NativeIdentifierSlot>,
    // A dynamic selector addresses an entire run, separate from redirected
    // scalar reads of individual cells on the same equation.
    array_snapshots: Vec<(SmolStr, SmolStr)>,
}

impl NativeIdentifierIndex {
    pub(crate) fn new(mir: &MirModel, variable_names: &[SmolStr]) -> Self {
        let mut slots = HashMap::with_capacity(mir.parameters.len() + variable_names.len());
        for (index, name) in variable_names.iter().enumerate() {
            slots.insert(name.clone(), NativeIdentifierSlot::Variable(index));
        }
        for parameter in &mir.parameters {
            slots.insert(
                parameter.name.clone(),
                NativeIdentifierSlot::Parameter(usize::from(parameter.id)),
            );
        }
        Self {
            slots,
            array_snapshots: Vec::new(),
        }
    }

    /// The same index with one equation's reads answered by the snapshots that
    /// hold the definitions reaching it.
    ///
    /// `reads` pairs the name the equation was written with against the
    /// snapshot capturing the definition it reads — see
    /// [`crate::ir::EquationSnapshotReads`]. The lowerer reaches a derivative
    /// shadow by appending axis suffixes to the value's name, so re-pointing
    /// the bare name alone would give the equation the reaching *value* and the
    /// final *derivative*. Every shadow name of the read is re-pointed with it,
    /// and a shadow the snapshot does not have is dropped rather than left
    /// pointing at the original's: the lowerer reads a missing shadow as a zero
    /// derivative, which is what the absence means.
    pub(crate) fn with_snapshot_reads(&self, reads: &[(SmolStr, SmolStr)]) -> Self {
        let mut slots = self.slots.clone();
        let mut array_snapshots = Vec::new();
        for (read, snapshot) in reads {
            if !self.slots.contains_key(read) {
                array_snapshots.push((read.clone(), snapshot.clone()));
                continue;
            }
            for name in self.slots.keys() {
                let Some(suffix) = name.as_str().strip_prefix(read.as_str()) else {
                    continue;
                };
                if !suffix.is_empty() && !is_derivative_shadow_suffix(suffix) {
                    continue;
                }
                let target = SmolStr::new(format!("{snapshot}{suffix}"));
                match self.slots.get(&target) {
                    Some(redirected) => slots.insert(name.clone(), *redirected),
                    None => slots.remove(name),
                };
            }
        }
        Self {
            slots,
            array_snapshots,
        }
    }

    fn get(&self, name: &str) -> Option<NativeIdentifierSlot> {
        self.slots.get(name).copied()
    }
}

/// Recognize exactly the axis groups emitted by shadow_suffix.
fn is_derivative_shadow_suffix(suffix: &str) -> bool {
    let Some(axes) = suffix.strip_prefix(SHADOW_MARKER) else {
        return false;
    };
    axes.split(SHADOW_MARKER).all(|axis| {
        let index = axis.strip_prefix('I').unwrap_or(axis);
        axis == "L" || (!index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()))
    })
}

type EquationSelection = Selection<ExprId>;

#[derive(Debug, Clone, Copy)]
pub(crate) struct NativeLoweringLimits<'a> {
    terminal_count: usize,
    internal_node_count: usize,
    parameter_count: usize,
    variable_count: usize,
    variable_names: &'a [SmolStr],
    cut_probe: Option<usize>,
    cut_scale: Option<usize>,
    dynamic_ddx: bool,
    identifier_index: Option<&'a NativeIdentifierIndex>,
    selections: Option<&'a HashMap<usize, EquationSelection>>,
    branch_unknown_count: usize,
    canonical_branch_unknown_map: &'a [BranchUnknownRuntimeMapping],
    lookup_table_count: usize,
    lookup_tables: &'a [LookupTable],
    laplace_filter_count: usize,
    zi_filter_count: usize,
    available_current_pairs: &'a [usize],
    prior_current_probes: &'a [PriorCurrentProbe],
    canonical_ddt_slots: &'a [(ExprId, usize)],
    canonical_idt_slots: &'a [(ExprId, usize)],
    canonical_idtmod_slots: &'a [(ExprId, usize)],
    canonical_transition_slots: &'a [(ExprId, usize)],
    canonical_slew_slots: &'a [(ExprId, usize)],
    canonical_absdelay_slots: &'a [(ExprId, usize)],
    canonical_laplace_slots: &'a [(ExprId, usize)],
    canonical_zi_slots: &'a [(ExprId, usize)],
    canonical_cross_slots: &'a [(ExprId, usize)],
    canonical_above_slots: &'a [(ExprId, usize)],
    canonical_timer_slots: &'a [(ExprId, usize)],
    canonical_limit_slots: &'a [(ExprId, usize)],
    canonical_table_lookup_slots: &'a [(ExprId, usize)],
    mir_prevalidated: bool,
    /// Whether a routed row's integrated `ddt` lowers to the zero the
    /// interpreter reads it as. Only a noise measurement's programs ask: the
    /// row's charge is integrated by the device, never by the program, so a
    /// gain reads none of it, and every other entry of a routed model is
    /// compiled from canonical IR rather than from this bytecode.
    row_integration_reads_zero: bool,
    /// Whether each operator derivative passes the column it is taken along.
    names_derivative_columns: bool,
    /// The column the program differentiates along: a Jacobian entry's
    /// column, a first-order shadow's axis.
    derivative_column: crate::vm::DerivativeColumn,
}

impl<'a> NativeLoweringLimits<'a> {
    pub(crate) fn new(
        terminal_count: usize,
        internal_node_count: usize,
        parameter_count: usize,
        variable_count: usize,
        branch_unknown_count: usize,
    ) -> Self {
        Self {
            terminal_count,
            internal_node_count,
            parameter_count,
            variable_count,
            variable_names: &[],
            cut_probe: None,
            cut_scale: None,
            dynamic_ddx: false,
            identifier_index: None,
            selections: None,
            branch_unknown_count,
            canonical_branch_unknown_map: &[],
            lookup_table_count: 0,
            lookup_tables: &[],
            laplace_filter_count: 0,
            zi_filter_count: 0,
            available_current_pairs: &[],
            prior_current_probes: &[],
            canonical_ddt_slots: &[],
            canonical_idt_slots: &[],
            canonical_idtmod_slots: &[],
            canonical_transition_slots: &[],
            canonical_slew_slots: &[],
            canonical_absdelay_slots: &[],
            canonical_laplace_slots: &[],
            canonical_zi_slots: &[],
            canonical_cross_slots: &[],
            canonical_above_slots: &[],
            canonical_timer_slots: &[],
            canonical_limit_slots: &[],
            canonical_table_lookup_slots: &[],
            mir_prevalidated: false,
            row_integration_reads_zero: false,
            names_derivative_columns: false,
            derivative_column: crate::vm::DerivativeColumn::Value,
        }
    }

    /// The program differentiates along `column` (see
    /// [`Self::derivative_column`]).
    pub(crate) fn with_derivative_column(self, column: crate::vm::DerivativeColumn) -> Self {
        Self {
            derivative_column: column,
            ..self
        }
    }

    /// The encoded column an operator derivative carries, or `None` in a
    /// program nothing records.
    fn framed_column(&self) -> Option<f64> {
        self.names_derivative_columns
            .then(|| crate::vm::encode_derivative_column(self.derivative_column))
    }

    pub(crate) fn for_model(model: &CompiledModel) -> NativeLoweringLimits<'_> {
        let mut limits = NativeLoweringLimits::new(
            model.num_terminals,
            model.internal_nodes,
            model.parameters.len(),
            model.num_variables,
            model.branch_sources.len(),
        )
        .with_variable_names(&model.variable_names)
        .with_lookup_table_count(model.lookup_tables.len())
        .with_laplace_filter_count(model.laplace_filters.len())
        .with_zi_filter_count(model.zi_filters.len());
        limits.lookup_tables = &model.lookup_tables;
        limits.names_derivative_columns = true;
        limits.cut_probe = crate::ir::cut_probe_slot(&model.variable_names);
        limits.cut_scale = crate::ir::cut_scale_slot(&model.variable_names);
        limits.dynamic_ddx = model.has_dynamic_ddx;
        limits
    }

    pub(crate) fn with_prevalidated_mir(self) -> Self {
        Self {
            mir_prevalidated: true,
            ..self
        }
    }

    /// See [`Self::row_integration_reads_zero`].
    pub(crate) fn with_row_integration_read_as_zero(self) -> Self {
        Self {
            row_integration_reads_zero: true,
            ..self
        }
    }

    pub(crate) fn with_identifier_index<'b>(
        self,
        identifier_index: &'b NativeIdentifierIndex,
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            identifier_index: Some(identifier_index),
            ..self
        }
    }

    fn comparison(kind: &HirExprKind, capture: impl Fn(ExprId) -> ExprId) -> Option<Guard<ExprId>> {
        let HirExprKind::Binary { op, left, right } = kind else {
            return None;
        };
        let relation = match op.as_str() {
            "Lt" | "Le" => Relation::Less,
            "Gt" | "Ge" => Relation::Greater,
            "Eq" => Relation::Equal,
            "Ne" => Relation::Unequal,
            _ => return None,
        };
        Some(Guard {
            relation,
            left: capture(*left),
            right: capture(*right),
        })
    }

    fn guard_expr(
        kind: &HirExprKind,
        capture: impl Fn(ExprId) -> ExprId,
    ) -> Option<GuardExpr<ExprId>> {
        Some(match kind {
            HirExprKind::Number {
                value: v @ (0.0 | 1.0),
                ..
            } => GuardExpr::Literal(*v == 1.0),
            HirExprKind::Unary { op, operand } if op == "Not" => GuardExpr::Not(*operand),
            HirExprKind::Conditional {
                condition,
                then_expr,
                else_expr,
            } => GuardExpr::Branch(*condition, *then_expr, *else_expr),
            _ => GuardExpr::Compare(Self::comparison(kind, capture)?),
        })
    }

    fn arithmetic(kind: &HirExprKind) -> Option<Arithmetic<ExprId>> {
        Some(match kind {
            HirExprKind::Binary { op, left, right } => match op.as_str() {
                "Add" => Arithmetic::Add(*left, *right),
                "Sub" => Arithmetic::Sub(*left, *right),
                "Mul" => Arithmetic::Mul(*left, *right),
                _ => return None,
            },
            HirExprKind::Call { name, args } if args.len() == 2 && name == "min" => {
                Arithmetic::Extreme(Relation::Less, args[0], args[1])
            }
            HirExprKind::Call { name, args } if args.len() == 2 && name == "max" => {
                Arithmetic::Extreme(Relation::Greater, args[0], args[1])
            }
            HirExprKind::Number { value, .. } => Arithmetic::Number(*value),
            HirExprKind::Unary { op, operand } if op == "Neg" => Arithmetic::Neg(*operand),
            _ => return None,
        })
    }

    fn same_read(a: Option<&HirExprKind>, b: Option<&HirExprKind>) -> bool {
        matches!(
            a,
            Some(
                HirExprKind::Identifier { .. }
                    | HirExprKind::BranchAccess { .. }
                    | HirExprKind::NamedBranchAccess { .. }
            )
        ) && a == b
    }

    // Only use final definitions while lowering equations, never while
    // lowering earlier assignment statements. Key by the resolved slot so
    // a snapshot cannot accidentally use a later assignment to its name.
    pub(crate) fn equation_selections(
        self,
        hir: &crate::canonical_ir::HirModel,
        model: &CompiledModel,
    ) -> HashMap<usize, EquationSelection> {
        let mut selections = HashMap::<usize, EquationSelection>::new();
        let Some(index) = self.identifier_index else {
            return selections;
        };
        let variable = |name: &str| match index.get(name) {
            Some(NativeIdentifierSlot::Variable(slot)) => Some(slot),
            _ => None,
        };
        let kind = |id: ExprId| {
            hir.expressions
                .get(usize::from(id))
                .map(|expression| &expression.kind)
        };
        // A later assignment can redirect reads of either the index or
        // the array itself. Copy the proof at the very same HIR boundary
        // as the compiled value and shadow snapshot.
        let mut copies = HashMap::<usize, Vec<(usize, usize)>>::new();
        if !model.reaching_snapshots.copies.is_empty() {
            let sites: HashMap<_, _> = model
                .reaching_snapshots
                .copies
                .iter()
                .filter_map(|c| Some((c.slot, c.definition_statement?)))
                .collect();
            for step in &model.assignment_steps {
                if let crate::codegen::AssignmentStep::Assign(a) = step
                    && let Some(&site) = sites.get(&a.var_index)
                    && let [Instruction::PushVariable(source)] = a.program.instructions.as_slice()
                {
                    copies
                        .entry(site + 1)
                        .or_default()
                        .push((*source, a.var_index));
                }
            }
        }
        for (site, statement) in hir.statements.iter().enumerate() {
            if let Some(group) = copies.get(&site) {
                for &(source, target) in group {
                    if let Some(&value) = selections.get(&source) {
                        selections.insert(target, value);
                    }
                }
            }
            let crate::canonical_ir::HirStatement::Assignment(write) = statement else {
                selections.clear();
                continue;
            };
            let previous = |id: ExprId| match kind(id) {
                Some(HirExprKind::Identifier { name }) => selections.get(&variable(name)?).copied(),
                _ => None,
            };
            let snapshot = |id: ExprId| previous(id).and_then(Selection::value).unwrap_or(id);
            let slot = if let Some(subscript) = &write.index {
                // Resolve a literal or constant local directly. Other writes
                // require a stable subscript and a runtime membership test.
                let Some(array) = hir.arrays.iter().find(|a| a.name == write.target_name) else {
                    selections.clear();
                    continue;
                };
                let base = usize::from(array.base);
                let len = array.len as usize;
                let slot = |member: usize| variable(&hir.variables.get(member)?.name);
                let id = previous(subscript.id)
                    .and_then(Selection::subscript)
                    .unwrap_or(subscript.id);
                let hit = match kind(id) {
                    Some(HirExprKind::Number { value, .. }) => {
                        checked_array_slot(*value, base, len, array.lower)
                            .ok()
                            .and_then(slot)
                    }
                    _ => None,
                };
                let Some(hit) = hit else {
                    for offset in 0..array.len {
                        let Some(candidate) = slot(base + offset as usize) else {
                            continue;
                        };
                        let old = selections.remove(&candidate).and_then(Selection::value);
                        if write.unfiltered_initial_step_guard.is_none() {
                            let member = Member {
                                index: id,
                                offset,
                                len: array.len,
                                lower: array.lower,
                            };
                            selections
                                .insert(candidate, Selection::Indexed(member, write.expr.id, old));
                        }
                    }
                    continue;
                };
                hit
            } else if let Some(slot) = variable(&write.target_name) {
                slot
            } else {
                continue;
            };
            let id = write.expr.id;
            if write.unfiltered_initial_step_guard.is_some() {
                selections.remove(&slot);
                continue;
            }
            let boolean = |id| Guard::boolean(id, |v| Self::guard_expr(kind(v)?, snapshot));
            let selected = match kind(id) {
                Some(HirExprKind::Conditional {
                    condition,
                    then_expr,
                    else_expr,
                }) if let Some(HirExprKind::Conditional {
                    condition: first,
                    then_expr: short,
                    else_expr: last,
                }) = kind(*condition)
                    && let Some(HirExprKind::Number {
                        value: skip @ (0.0 | 1.0),
                        ..
                    }) = kind(*short)
                    && let Some(selected) = Selection::short_circuit(
                        id,
                        *first,
                        *skip == 1.,
                        *last,
                        [snapshot(*then_expr), snapshot(*else_expr)],
                        |id| match kind(id)? {
                            HirExprKind::Unary { op, operand } if op == "Not" => Some(*operand),
                            _ => None,
                        },
                        boolean,
                    ) =>
                {
                    selected
                }
                Some(HirExprKind::Conditional {
                    condition,
                    then_expr,
                    else_expr,
                }) => {
                    // Capture the guard and retained value now. Neither
                    // lookup may follow a later assignment to its name.
                    let (guard, negated) = match kind(*condition) {
                        Some(HirExprKind::Unary { op, operand }) if op == "Not" => (*operand, true),
                        _ => (*condition, false),
                    };
                    let guard = match previous(guard) {
                        Some(Selection::Comparison(g)) => Condition::Compare(g),
                        _ => boolean(guard).map_or(Condition::Test(guard), Condition::Compare),
                    };
                    let arm =
                        |id| boolean(id).map_or(Condition::Test(snapshot(id)), Condition::Compare);
                    Selection::guarded(
                        id,
                        guard,
                        negated,
                        arm(*then_expr),
                        arm(*else_expr),
                        previous(*else_expr),
                    )
                }
                Some(k) if let Some(op) = Self::arithmetic(k) => Selection::arithmetic(
                    id,
                    op,
                    |id| Self::arithmetic(kind(id)?),
                    previous,
                    |a, b| Self::same_read(kind(a), kind(b)),
                ),
                Some(kind @ HirExprKind::Binary { left, right, .. }) => {
                    Self::comparison(kind, snapshot).map_or_else(
                        || Selection::composed(id, *left, Some(*right), snapshot),
                        Selection::Comparison,
                    )
                }
                Some(HirExprKind::Identifier { .. }) => {
                    previous(id).unwrap_or(Selection::Value(id))
                }
                Some(HirExprKind::Call { name, args })
                    if crate::ir::IrFunction::from_call_name(name).is_some()
                        && matches!(args.len(), 1 | 2) =>
                {
                    Selection::composed(id, args[0], args.get(1).copied(), snapshot)
                }
                Some(HirExprKind::Unary { operand, .. }) => {
                    Selection::composed(id, *operand, None, snapshot)
                }
                Some(HirExprKind::Number { .. } | HirExprKind::BranchAccess { .. }) => {
                    EquationSelection::Value(id)
                }
                _ => {
                    selections.remove(&slot);
                    continue;
                }
            };
            selections.insert(slot, selected);
        }
        selections
    }

    pub(crate) fn with_equation_selections<'b>(
        self,
        selections: &'b HashMap<usize, EquationSelection>,
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            selections: Some(selections),
            ..self
        }
    }

    fn validate_mir(self, model: &SmolStr, mir: &MirModel) -> JitResult<()> {
        if self.mir_prevalidated {
            return Ok(());
        }
        mir.validate()
            .map_err(|diagnostics| JitError::InvalidCanonicalIr {
                model: model.clone(),
                detail: diagnostics
                    .first()
                    .map(|diagnostic| diagnostic.message.clone())
                    .unwrap_or_else(|| "MIR validation failed".into())
                    .into(),
            })
    }

    /// The name table these limits resolve identifiers through, when the
    /// lowering has one. A caller redirecting one equation's reads derives its
    /// own table from this and hands it back through
    /// [`Self::with_identifier_index`].
    pub(crate) fn identifier_index(self) -> Option<&'a NativeIdentifierIndex> {
        self.identifier_index
    }

    fn identifier_slot(self, mir: &MirModel, name: &str) -> Option<NativeIdentifierSlot> {
        if let Some(index) = self.identifier_index {
            return index.get(name);
        }
        if let Some(parameter) = mir
            .parameters
            .iter()
            .find(|parameter| parameter.name.as_str() == name)
        {
            return Some(NativeIdentifierSlot::Parameter(usize::from(parameter.id)));
        }
        self.variable_names
            .iter()
            .position(|variable| variable.as_str() == name)
            .map(NativeIdentifierSlot::Variable)
    }

    pub(crate) fn with_canonical_branch_unknown_map<'b>(
        self,
        canonical_branch_unknown_map: &'b [BranchUnknownRuntimeMapping],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_branch_unknown_map,
            ..self
        }
    }

    pub(crate) fn with_available_current_pairs<'b>(
        self,
        available_current_pairs: &'b [usize],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            available_current_pairs,
            ..self
        }
    }

    pub(crate) fn with_prior_current_probes<'b>(
        self,
        prior_current_probes: &'b [PriorCurrentProbe],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            prior_current_probes,
            ..self
        }
    }

    pub(crate) fn with_lookup_table_count(self, lookup_table_count: usize) -> Self {
        Self {
            lookup_table_count,
            ..self
        }
    }

    pub(crate) fn with_variable_names<'b>(
        self,
        variable_names: &'b [SmolStr],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            variable_names,
            identifier_index: None,
            selections: None,
            available_current_pairs: &[],
            ..self
        }
    }

    pub(crate) fn with_laplace_filter_count(self, laplace_filter_count: usize) -> Self {
        Self {
            laplace_filter_count,
            ..self
        }
    }

    pub(crate) fn with_zi_filter_count(self, zi_filter_count: usize) -> Self {
        Self {
            zi_filter_count,
            ..self
        }
    }

    pub(crate) fn with_canonical_ddt_slots<'b>(
        self,
        canonical_ddt_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_ddt_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_idt_slots<'b>(
        self,
        canonical_idt_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_idt_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_idtmod_slots<'b>(
        self,
        canonical_idtmod_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_idtmod_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_transition_slots<'b>(
        self,
        canonical_transition_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_transition_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_slew_slots<'b>(
        self,
        canonical_slew_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_slew_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_absdelay_slots<'b>(
        self,
        canonical_absdelay_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_absdelay_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_laplace_slots<'b>(
        self,
        canonical_laplace_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_laplace_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_zi_slots<'b>(
        self,
        canonical_zi_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_zi_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_cross_slots<'b>(
        self,
        canonical_cross_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_cross_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_above_slots<'b>(
        self,
        canonical_above_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_above_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_timer_slots<'b>(
        self,
        canonical_timer_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_timer_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_limit_slots<'b>(
        self,
        canonical_limit_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_limit_slots,
            ..self
        }
    }

    pub(crate) fn with_canonical_table_lookup_slots<'b>(
        self,
        canonical_table_lookup_slots: &'b [(ExprId, usize)],
    ) -> NativeLoweringLimits<'b>
    where
        'a: 'b,
    {
        NativeLoweringLimits {
            canonical_table_lookup_slots,
            ..self
        }
    }

    fn canonical_ddt_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_ddt_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_idt_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_idt_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_idtmod_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_idtmod_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_transition_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_transition_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_slew_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_slew_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_absdelay_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_absdelay_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_laplace_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_laplace_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_zi_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_zi_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_cross_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_cross_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_above_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_above_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_timer_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_timer_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_limit_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_limit_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }

    fn canonical_table_lookup_slot(&self, expr_id: ExprId) -> Option<usize> {
        self.canonical_table_lookup_slots
            .iter()
            .find_map(|(id, slot)| (*id == expr_id).then_some(*slot))
    }
}

/// The bytecode half of the state vocabulary lives in
/// [`crate::codegen::state_slots`].
///
/// It used to live here, where it was reachable only under a JIT feature. The
/// per-site state renumbering runs on every compiled model whichever runtime
/// will execute it, so the vocabulary had to become unconditional; what stays
/// here is the wrapper that names the model in a [`JitError`].
pub(crate) use crate::codegen::state_slots::CanonicalStateSiteScan;

/// Walk one canonical expression's state sites, naming the model on failure.
pub(crate) fn canonical_state_site_scan(
    model: &SmolStr,
    mir: &MirModel,
    expr_id: ExprId,
) -> JitResult<CanonicalStateSiteScan> {
    CanonicalStateSiteScan::for_expression(mir, expr_id).map_err(|error| {
        JitError::InvalidCanonicalIr {
            model: model.clone(),
            detail: error.to_string().into(),
        }
    })
}

#[cfg(test)]
fn canonical_state_slots_for_equation(
    model: SmolStr,
    mir: &MirModel,
    equation_id: EquationId,
    bytecode_program: &BytecodeProgram,
    operator: CanonicalStateOperator,
) -> JitResult<Vec<(ExprId, usize)>> {
    let equation = mir.equations.get(usize::from(equation_id)).ok_or_else(|| {
        JitError::InvalidCanonicalIr {
            model: model.clone(),
            detail: format!("canonical equation {equation_id} is outside MIR equation arena")
                .into(),
        }
    })?;

    canonical_state_slots_for_expression(
        model,
        mir,
        equation.expression.id,
        bytecode_program,
        operator,
    )
}

#[cfg(test)]
fn canonical_state_slots_for_expression(
    model: SmolStr,
    mir: &MirModel,
    expr_id: ExprId,
    bytecode_program: &BytecodeProgram,
    operator: CanonicalStateOperator,
) -> JitResult<Vec<(ExprId, usize)>> {
    let scan = canonical_state_site_scan(&model, mir, expr_id)?;
    pair_canonical_state_slots(model, expr_id, &scan, bytecode_program, operator)
}

/// Give each canonical site the runtime slot the program it is lowered from
/// allocated for it, naming the model in a [`JitError`] when the two cannot be
/// correlated.
///
/// The correlation itself is [`crate::codegen::state_slots`]'s; this adds only
/// the model name, because a `JitError` carries one and the shared pairing does
/// not.
pub(crate) fn pair_canonical_state_slots(
    model: SmolStr,
    expr_id: ExprId,
    scan: &CanonicalStateSiteScan,
    bytecode_program: &BytecodeProgram,
    operator: CanonicalStateOperator,
) -> JitResult<Vec<(ExprId, usize)>> {
    crate::codegen::state_slots::pair_canonical_state_slots(
        expr_id,
        scan,
        bytecode_program,
        operator,
    )
    .map_err(|error| JitError::InvalidCanonicalIr {
        model,
        detail: error.to_string().into(),
    })
}

impl NativeProgram {
    /// One postfix program that evaluates an output task's numeric operands
    /// in source order and journals them with its last operation, so a plan
    /// executes the call as a single task program on every target.
    pub(crate) fn analog_output(
        site: u32,
        kind: rspice_veriloga_runtime::AnalogTaskKind,
        programs: Vec<NativeProgram>,
    ) -> Self {
        let arguments = programs.len();
        let mut merged = Self {
            analog_occurrence_source: None,
            ops: Vec::new(),
            max_stack_depth: 1,
            current_pair_dependencies: Vec::new(),
            prior_current_dependencies: Vec::new(),
            branch_unknown_dependencies: Vec::new(),
        };
        for (depth, program) in programs.into_iter().enumerate() {
            merged.max_stack_depth = merged.max_stack_depth.max(depth + program.max_stack_depth);
            merged.analog_occurrence_source = merged
                .analog_occurrence_source
                .or(program.analog_occurrence_source);
            merged.ops.extend(program.ops);
            merged
                .current_pair_dependencies
                .extend(program.current_pair_dependencies);
            merged
                .prior_current_dependencies
                .extend(program.prior_current_dependencies);
            merged
                .branch_unknown_dependencies
                .extend(program.branch_unknown_dependencies);
        }
        for dependencies in [
            &mut merged.current_pair_dependencies,
            &mut merged.prior_current_dependencies,
            &mut merged.branch_unknown_dependencies,
        ] {
            dependencies.sort_unstable();
            dependencies.dedup();
        }
        merged.ops.push(NativeOp::AnalogOutput {
            site,
            kind,
            arguments,
        });
        merged
    }

    #[cfg(test)]
    pub(crate) fn from_ops_for_test(
        ops: Vec<NativeOp>,
        max_stack_depth: usize,
        current_pair_dependencies: Vec<usize>,
        prior_current_dependencies: Vec<usize>,
    ) -> Self {
        let branch_unknown_dependencies = collect_branch_unknown_dependencies(&ops);
        Self {
            ops,
            max_stack_depth,
            current_pair_dependencies,
            prior_current_dependencies,
            analog_occurrence_source: None,
            branch_unknown_dependencies,
        }
    }

    pub(crate) fn from_bytecode(
        model: impl Into<SmolStr>,
        entry_kind: EntryKind,
        program: &BytecodeProgram,
        limits: NativeLoweringLimits<'_>,
    ) -> JitResult<Self> {
        let model = model.into();
        let mut current_pair_dependencies = Vec::new();
        let mut prior_current_dependencies = Vec::new();
        let mut depth = 0usize;
        let mut max_stack_depth = 0usize;

        let instructions = postfix_bytecode(&program.instructions)
            .map_err(|reason| stack_error(model.clone(), entry_kind, reason.into()))?;
        let mut ops = Vec::with_capacity(instructions.len());
        let mut saves = 0;
        for instruction in instructions.iter() {
            validate_entry_instruction(model.clone(), entry_kind, instruction)?;
            match instruction {
                Instruction::JumpIfFalse(_) | Instruction::Jump(_) => {
                    return Err(stack_error(
                        model.clone(),
                        entry_kind,
                        "unresolved conditional jump".into(),
                    ));
                }
                Instruction::ArrayIndex { lower, len } => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    if *len == 0 || *len > 65536 || lower.checked_add(i64::from(*len) - 1).is_none()
                    {
                        return Err(stack_error(
                            model.clone(),
                            entry_kind,
                            "invalid array coordinate bounds".into(),
                        ));
                    }
                    ops.push(NativeOp::CheckedArrayIndex {
                        lower: *lower,
                        len: *len as usize,
                    });
                }
                Instruction::StoreLocal(slot) => {
                    debug_assert_eq!(*slot, saves);
                    require_stack(model.clone(), entry_kind, "StoreLocal", depth, 1)?;
                    saves += 1;
                    ops.push(NativeOp::SaveTop);
                }
                Instruction::LoadLocal(slot) => {
                    // The lift checked the local dominates this use. Relative
                    // distances survive concatenation with other programs.
                    ops.push(NativeOp::Recall(saves - *slot));
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushConst(value) => {
                    ops.push(NativeOp::Const(*value));
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushParam(index) => {
                    validate_index(
                        model.clone(),
                        "PushParam parameter",
                        *index,
                        limits.parameter_count,
                    )?;
                    ops.push(NativeOp::LoadParam(*index));
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushParamGiven(index) => {
                    validate_index(
                        model.clone(),
                        "PushParamGiven parameter",
                        *index,
                        limits.parameter_count,
                    )?;
                    ops.push(NativeOp::LoadParamGiven(*index));
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushPortConnected(index) => {
                    validate_index(
                        model.clone(),
                        "PushPortConnected terminal",
                        *index,
                        limits.terminal_count,
                    )?;
                    ops.push(NativeOp::LoadPortConnected(*index));
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushVoltage(pos, neg) => {
                    ops.push(NativeOp::LoadVoltage {
                        pos: lower_voltage_node(
                            model.clone(),
                            *pos,
                            limits.terminal_count,
                            limits.internal_node_count,
                        )?,
                        neg: lower_voltage_node(
                            model.clone(),
                            *neg,
                            limits.terminal_count,
                            limits.internal_node_count,
                        )?,
                    });
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushInternalVoltage(index) => {
                    validate_index(
                        model.clone(),
                        "PushInternalVoltage internal node",
                        *index,
                        limits.internal_node_count,
                    )?;
                    ops.push(NativeOp::LoadInternalVoltage(*index));
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushVariable(index) => {
                    validate_index(
                        model.clone(),
                        "PushVariable variable",
                        *index,
                        limits.variable_count,
                    )?;
                    ops.push(NativeOp::LoadVariable(*index));
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushDiscreteVariableDyn(read) => {
                    let crate::codegen::DiscreteVariableRead {
                        base,
                        validity_base,
                        len,
                        lower,
                    } = read.as_ref();
                    for first in [base, validity_base] {
                        validate_range(
                            model.clone(),
                            "discrete input array range",
                            *first,
                            *len,
                            limits.variable_count,
                        )?;
                    }
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    ops.push(NativeOp::LoadDiscreteVariableDyn {
                        base: *base,
                        validity_base: *validity_base,
                        len: *len,
                        lower: *lower,
                    });
                }
                Instruction::PushPackedVariableDyn(read) => {
                    let crate::codegen::PackedVariableRead {
                        base,
                        validity_base,
                        len,
                        layout,
                    } = read.as_ref();
                    if layout.chunk_len() != Some(*len) {
                        return Err(JitError::Verifier {
                            model: model.clone(),
                            detail: "invalid packed input layout".into(),
                        });
                    }
                    for first in [base, validity_base] {
                        validate_range(
                            model.clone(),
                            "packed input chunk range",
                            *first,
                            *len,
                            limits.variable_count,
                        )?;
                    }
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        2,
                    )?;
                    ops.push(NativeOp::LoadPackedVariableDyn {
                        base: *base,
                        validity_base: *validity_base,
                        len: *len,
                        layout: *layout,
                    });
                    depth -= 1;
                }
                Instruction::PushVariableDyn(read) => {
                    let crate::codegen::VariableRead { base, len, lower } = read.as_ref();
                    validate_range(
                        model.clone(),
                        "PushVariableDyn variable range",
                        *base,
                        *len,
                        limits.variable_count,
                    )?;
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    if lower_constant_dynamic_variable_read(&mut ops, *base, *len, *lower) {
                        continue;
                    }
                    ops.push(NativeOp::LoadVariableDyn {
                        base: *base,
                        len: *len,
                        lower: *lower,
                    });
                }
                Instruction::PushBranchCurrent(index) => {
                    validate_index(
                        model.clone(),
                        "PushBranchCurrent branch unknown",
                        *index,
                        limits.branch_unknown_count,
                    )?;
                    ops.push(NativeOp::LoadBranchUnknown(*index));
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushTemperature => {
                    ops.push(NativeOp::LoadTemperature);
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushVt => {
                    ops.push(NativeOp::LoadThermalVoltage);
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushVtPerKelvin => {
                    ops.push(NativeOp::LoadThermalVoltagePerKelvin);
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushTime => {
                    ops.push(NativeOp::LoadTime);
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::Analysis(analysis_id) => {
                    ops.push(NativeOp::Analysis(*analysis_id));
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushSimParamValue(parameter) => {
                    ops.push(NativeOp::LoadSimParamValue(*parameter));
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushSimParamPresent(parameter) => {
                    ops.push(NativeOp::LoadSimParamPresent(*parameter));
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::PushMfactor => {
                    ops.push(NativeOp::LoadMfactor);
                    push_stack(&mut depth, &mut max_stack_depth);
                }
                Instruction::Add | Instruction::Sub | Instruction::Mul | Instruction::Div => {
                    pop_binary_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                    )?;
                    depth -= 1;
                    if lower_constant_binary_arithmetic(&mut ops, instruction) {
                        continue;
                    }
                    if lower_constant_rhs_arithmetic(&mut ops, instruction) {
                        continue;
                    }
                    if lower_constant_lhs_identity_arithmetic(&mut ops, instruction) {
                        continue;
                    }
                    if lower_constant_lhs_commutative_arithmetic(&mut ops, instruction) {
                        continue;
                    }
                    if lower_constant_lhs_noncommutative_arithmetic(&mut ops, instruction) {
                        continue;
                    }
                    if lower_duplicate_nonfaulting_context_square(&mut ops, instruction) {
                        continue;
                    }
                    ops.push(arithmetic_op(instruction));
                }
                Instruction::Pow | Instruction::FnPow => {
                    pop_binary_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                    )?;
                    depth -= 1;
                    if lower_constant_binary_math(&mut ops, BinaryMathOp::Pow) {
                        continue;
                    }
                    if lower_constant_square_power(&mut ops) {
                        continue;
                    }
                    if lower_constant_identity_power(&mut ops) {
                        continue;
                    }
                    if lower_constant_reciprocal_power(&mut ops) {
                        continue;
                    }
                    ops.push(NativeOp::BinaryMath(BinaryMathOp::Pow));
                }
                Instruction::DiscreteValue => {
                    pop_binary_stack(model.clone(), entry_kind, "DiscreteValue", depth)?;
                    depth -= 1;
                    ops.push(NativeOp::DiscreteValue);
                }
                Instruction::CheckedValue => {
                    pop_binary_stack(model.clone(), entry_kind, "CheckedValue", depth)?;
                    depth -= 1;
                    ops.push(NativeOp::CheckedValue);
                }
                Instruction::TangentProduct(product) => {
                    let count = product.operands();
                    if count > depth || matches!(product, crate::small_signal::Product::Sum(0)) {
                        return Err(JitError::Encoding {
                            model: model.clone(),
                            detail: "invalid tangent product operands".into(),
                        });
                    }
                    depth -= count - 1;
                    ops.push(NativeOp::TangentProduct(*product));
                }
                Instruction::SumProductsDiv(terms) => {
                    let count = terms
                        .checked_mul(2)
                        .and_then(|n| n.checked_add(1))
                        .filter(|&n| n <= depth)
                        .ok_or_else(|| JitError::Encoding {
                            model: model.clone(),
                            detail: "sum-products quotient operand count exceeds the stack".into(),
                        })?;
                    depth -= count - 1;
                    ops.push(NativeOp::SumProductsDiv(*terms));
                }
                Instruction::Atan2
                | Instruction::Hypot
                | Instruction::Mod
                | Instruction::RemainderQuotient
                | Instruction::ExpTail => {
                    pop_binary_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                    )?;
                    depth -= 1;
                    let op = binary_math_op(instruction).expect("matched binary math instruction");
                    if lower_constant_binary_math(&mut ops, op) {
                        continue;
                    }
                    ops.push(NativeOp::BinaryMath(op));
                }
                Instruction::Shl
                | Instruction::Shr
                | Instruction::BitAnd
                | Instruction::BitOr
                | Instruction::IntegerArithmetic(_)
                | Instruction::BitXor => {
                    pop_binary_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                    )?;
                    depth -= 1;
                    let op = integer_binary_op(instruction);
                    if lower_constant_integer_binary(&mut ops, op) {
                        continue;
                    }
                    if lower_constant_rhs_integer_shift(&mut ops, op) {
                        continue;
                    }
                    if lower_constant_rhs_integer_bitwise(&mut ops, op) {
                        continue;
                    }
                    if lower_constant_lhs_integer_bitwise(&mut ops, op) {
                        continue;
                    }
                    ops.push(NativeOp::IntegerBinary(op));
                }
                Instruction::SystemCall { site, operands } => {
                    let count = *operands as usize;
                    let operands = u16::try_from(count)
                        .ok()
                        .filter(|_| count <= depth)
                        .ok_or_else(|| JitError::Encoding {
                            model: model.clone(),
                            detail: "system function operand count exceeds the stack".into(),
                        })?;
                    if count == 0 {
                        push_stack(&mut depth, &mut max_stack_depth);
                    } else {
                        depth -= count - 1;
                    }
                    ops.push(NativeOp::SystemCall {
                        site: *site,
                        operands,
                    });
                }
                Instruction::SystemOutput { site, index } => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    ops.push(NativeOp::SystemOutput {
                        site: *site,
                        index: *index,
                    });
                }
                Instruction::TableGrid {
                    slot,
                    dimensions,
                    orders,
                } => {
                    let n = usize::from(*dimensions);
                    if !(2..=crate::codegen::grid::MAX_DIMENSIONS).contains(&n)
                        || limits
                            .lookup_tables
                            .get(*slot)
                            .and_then(|t| t.grid.as_ref())
                            .is_none_or(|grid| grid.controls.len() != n)
                        || (u64::from(*orders) >> (2 * n)) != 0
                    {
                        return Err(JitError::Encoding {
                            model: model.clone(),
                            detail: "invalid grid slot, arity or derivative descriptor".into(),
                        });
                    }
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        n,
                    )?;
                    depth -= n - 1;
                    ops.push(NativeOp::TableGrid {
                        slot: *slot,
                        dimensions: *dimensions,
                        orders: *orders,
                    });
                }
                Instruction::TableLookup(table_id) => {
                    validate_index(
                        model.clone(),
                        "TableLookup table",
                        *table_id,
                        limits.lookup_table_count,
                    )?;
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    ops.push(NativeOp::TableLookup(*table_id));
                }
                Instruction::TableDerivativeApply(table_id)
                | Instruction::TableHigherDerivativeApply(table_id, _) => {
                    validate_index(
                        model.clone(),
                        "TableDerivativeApply table",
                        *table_id,
                        limits.lookup_table_count,
                    )?;
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        2,
                    )?;
                    depth -= 1;
                    let order = match instruction {
                        Instruction::TableHigherDerivativeApply(_, order) => *order,
                        _ => TableDerivative::First,
                    };
                    ops.push(NativeOp::TableDerivativeApply(*table_id, order));
                }
                Instruction::LimitState(index) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        2,
                    )?;
                    depth -= 1;
                    ops.push(NativeOp::LimitState(*index));
                }
                Instruction::NamedLimiterPrevious(index) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    ops.push(NativeOp::LimiterPrevious(*index));
                }
                Instruction::NamedLimiterStore(index) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        2,
                    )?;
                    depth -= 1;
                    ops.push(NativeOp::LimiterStore(*index));
                }
                Instruction::LaplaceState(filter_id) => {
                    validate_index(
                        model.clone(),
                        "LaplaceState filter",
                        *filter_id,
                        limits.laplace_filter_count,
                    )?;
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    ops.push(NativeOp::LaplaceState(*filter_id));
                }
                Instruction::LaplaceStateDerivative(filter_id) => {
                    validate_index(
                        model.clone(),
                        "LaplaceStateDerivative filter",
                        *filter_id,
                        limits.laplace_filter_count,
                    )?;
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    push_operator_derivative(
                        &mut ops,
                        depth,
                        &mut max_stack_depth,
                        &limits,
                        FramedOperator::Laplace,
                        *filter_id,
                        NativeOp::LaplaceStateDerivative(*filter_id),
                    );
                }
                Instruction::ZiState(layout) | Instruction::ZiStateDerivative(layout) => {
                    validate_index(
                        model.clone(),
                        "ZiState filter",
                        layout.filter_id,
                        limits.zi_filter_count,
                    )?;
                    let operand_count =
                        layout
                            .validate_operand_budget()
                            .map_err(|error| JitError::Lowering {
                                model: model.clone(),
                                detail: error.to_string().into(),
                            })?;
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        operand_count,
                    )?;
                    depth -= operand_count - 1;
                    ops.push(
                        if matches!(instruction, Instruction::ZiStateDerivative(_)) {
                            NativeOp::ZiStateDerivative(**layout)
                        } else {
                            NativeOp::ZiState(**layout)
                        },
                    );
                }
                Instruction::TimerState(timer_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        4,
                    )?;
                    depth -= 3;
                    ops.push(NativeOp::TimerState(*timer_id));
                }
                Instruction::TransitionState(filter_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        4,
                    )?;
                    depth -= 3;
                    ops.push(NativeOp::TransitionState(*filter_id));
                }
                Instruction::TransitionStateDerivative(filter_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        5,
                    )?;
                    depth -= 4;
                    ops.push(NativeOp::TransitionStateDerivative(*filter_id));
                }
                Instruction::SlewState(filter_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        3,
                    )?;
                    depth -= 2;
                    ops.push(NativeOp::SlewState(*filter_id));
                }
                Instruction::SlewStateDerivative(filter_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        6,
                    )?;
                    depth -= 5;
                    ops.push(NativeOp::SlewStateDerivative(*filter_id));
                }
                Instruction::AbsDelayState(buffer_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        2,
                    )?;
                    depth -= 1;
                    ops.push(NativeOp::AbsDelayState(*buffer_id));
                }
                Instruction::AbsDelayStateMax(buffer_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        3,
                    )?;
                    depth -= 2;
                    ops.push(NativeOp::AbsDelayStateMax(*buffer_id));
                }
                Instruction::AbsDelayStateDerivative(buffer_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        4,
                    )?;
                    depth -= 3;
                    push_operator_derivative(
                        &mut ops,
                        depth,
                        &mut max_stack_depth,
                        &limits,
                        FramedOperator::AbsDelay,
                        *buffer_id,
                        NativeOp::AbsDelayStateDerivative(*buffer_id),
                    );
                }
                Instruction::AbsDelayStateDerivativeMax(buffer_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        5,
                    )?;
                    depth -= 4;
                    push_operator_derivative(
                        &mut ops,
                        depth,
                        &mut max_stack_depth,
                        &limits,
                        FramedOperator::AbsDelayMax,
                        *buffer_id,
                        NativeOp::AbsDelayStateDerivativeMax(*buffer_id),
                    );
                }
                Instruction::AbsDelayStateMixedDerivative(buffer_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        4,
                    )?;
                    depth -= 3;
                    push_operator_derivative(
                        &mut ops,
                        depth,
                        &mut max_stack_depth,
                        &limits,
                        FramedOperator::AbsDelayMixed,
                        *buffer_id,
                        NativeOp::AbsDelayStateMixedDerivative(*buffer_id),
                    );
                }
                Instruction::AbsDelayStateMixedDerivativeMax(buffer_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        5,
                    )?;
                    depth -= 4;
                    push_operator_derivative(
                        &mut ops,
                        depth,
                        &mut max_stack_depth,
                        &limits,
                        FramedOperator::AbsDelayMixedMax,
                        *buffer_id,
                        NativeOp::AbsDelayStateMixedDerivativeMax(*buffer_id),
                    );
                }
                Instruction::CrossState(detector_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        5,
                    )?;
                    depth -= 4;
                    ops.push(NativeOp::CrossState(*detector_id));
                }
                Instruction::LastCrossingState(detector_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        2,
                    )?;
                    depth -= 1;
                    ops.push(NativeOp::LastCrossingState(*detector_id));
                }
                Instruction::WhiteNoise => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    ops.push(NativeOp::WhiteNoise);
                }
                Instruction::FlickerNoise => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        2,
                    )?;
                    depth -= 1;
                    ops.push(NativeOp::FlickerNoise);
                }
                Instruction::Neg => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    if lower_constant_neg(&mut ops) {
                        continue;
                    }
                    if lower_unary_composition(&mut ops, NativeOp::Neg) {
                        continue;
                    }
                    ops.push(NativeOp::Neg);
                }
                Instruction::Abs => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    if lower_constant_abs(&mut ops) {
                        continue;
                    }
                    if lower_unary_composition(&mut ops, NativeOp::Abs) {
                        continue;
                    }
                    ops.push(NativeOp::Abs);
                }
                Instruction::Sqrt => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    if lower_constant_sqrt(&mut ops) {
                        continue;
                    }
                    ops.push(NativeOp::Sqrt);
                }
                Instruction::Exp
                | Instruction::Log
                | Instruction::Log10
                | Instruction::Sin
                | Instruction::Cos
                | Instruction::Tan
                | Instruction::Sinh
                | Instruction::Cosh
                | Instruction::Tanh
                | Instruction::Limexp
                | Instruction::LimitedExp
                | Instruction::Asin
                | Instruction::Acos
                | Instruction::Atan
                | Instruction::Asinh
                | Instruction::Acosh
                | Instruction::Atanh
                | Instruction::ExpM1
                | Instruction::Ln1p
                | Instruction::Floor
                | Instruction::Ceil => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    let op = unary_math_op(instruction).expect("matched unary math instruction");
                    if lower_constant_unary_math(&mut ops, op) {
                        continue;
                    }
                    ops.push(NativeOp::UnaryMath(op));
                }
                Instruction::DdtState(index) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    ops.push(NativeOp::DdtState(*index));
                }
                Instruction::IdtState(index) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        2,
                    )?;
                    depth -= 1;
                    ops.push(NativeOp::IdtState(*index));
                }
                Instruction::IdtJacobian => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    ops.push(NativeOp::IdtJacobian);
                }
                Instruction::IdtModState(index) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        4,
                    )?;
                    depth -= 3;
                    ops.push(NativeOp::IdtModState(*index));
                }
                Instruction::DdtDerivativeState(index) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        2,
                    )?;
                    depth -= 1;
                    push_operator_derivative(
                        &mut ops,
                        depth,
                        &mut max_stack_depth,
                        &limits,
                        FramedOperator::Ddt,
                        *index,
                        NativeOp::DdtDerivativeState(*index),
                    );
                }
                // The interpreter's reading of a routed row's integrated
                // `ddt`: the operands go and a zero takes their place, which
                // is exactly what the two noise operators lower to.
                Instruction::RowIntegratedDdt if limits.row_integration_reads_zero => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    ops.push(NativeOp::WhiteNoise);
                }
                Instruction::RowIntegratedDdtDerivative if limits.row_integration_reads_zero => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        2,
                    )?;
                    depth -= 1;
                    ops.push(NativeOp::FlickerNoise);
                }
                // A routed model's bytecode carries its row integration;
                // the native backends compile that model from canonical IR.
                Instruction::RowIntegratedDdt
                | Instruction::RowIntegratedDdtDerivative
                | Instruction::JumpBack(_) => {
                    return Err(JitError::unsupported_program_op(
                        model.clone(),
                        instruction_name(instruction).to_string(),
                    ));
                }
                Instruction::IdtDerivativeState(index)
                | Instruction::IdtModDerivativeState(index) => {
                    let wrapped = matches!(instruction, Instruction::IdtModDerivativeState(_));
                    let arity = if wrapped { 6 } else { 3 };
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        arity,
                    )?;
                    depth -= arity - 1;
                    let (operator, op) = if wrapped {
                        (
                            FramedOperator::IdtMod,
                            NativeOp::IdtModDerivativeState(*index),
                        )
                    } else {
                        (FramedOperator::Idt, NativeOp::IdtDerivativeState(*index))
                    };
                    push_operator_derivative(
                        &mut ops,
                        depth,
                        &mut max_stack_depth,
                        &limits,
                        operator,
                        *index,
                        op,
                    );
                }
                Instruction::Gt
                | Instruction::Lt
                | Instruction::Ge
                | Instruction::Le
                | Instruction::Eq
                | Instruction::Ne => {
                    pop_binary_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                    )?;
                    depth -= 1;
                    let op = compare_op(instruction);
                    if lower_constant_binary_compare(&mut ops, op) {
                        continue;
                    }
                    // Keep both operands for the AC guard marker.
                    if !limits.dynamic_ddx
                        && (lower_constant_rhs_compare(&mut ops, op)
                            || lower_constant_lhs_compare(&mut ops, op))
                    {
                        continue;
                    }
                    ops.push(NativeOp::Compare(op));
                }
                Instruction::And | Instruction::Or => {
                    pop_binary_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                    )?;
                    depth -= 1;
                    let op = logical_op(instruction);
                    if lower_constant_binary_logical(&mut ops, op) {
                        continue;
                    }
                    if lower_dominating_constant_lhs_logical(&mut ops, op) {
                        continue;
                    }
                    if lower_constant_rhs_logical(&mut ops, op) {
                        continue;
                    }
                    if lower_constant_lhs_logical(&mut ops, op) {
                        continue;
                    }
                    ops.push(NativeOp::Logical(op));
                }
                Instruction::Not => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        1,
                    )?;
                    if lower_constant_logical_not(&mut ops) {
                        continue;
                    }
                    ops.push(NativeOp::Logical(LogicalOp::Not));
                }
                Instruction::IfElse => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        3,
                    )?;
                    depth -= 2;
                    if lower_constant_ifelse(&mut ops) {
                        continue;
                    }
                    ops.push(NativeOp::IfElse);
                }
                Instruction::Min | Instruction::Max => {
                    pop_binary_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                    )?;
                    depth -= 1;
                    if lower_constant_binary_extremum(&mut ops, extremum_op(instruction)) {
                        continue;
                    }
                    if lower_constant_rhs_extremum(&mut ops, extremum_op(instruction)) {
                        continue;
                    }
                    if lower_constant_lhs_extremum(&mut ops, extremum_op(instruction)) {
                        continue;
                    }
                    ops.push(NativeOp::Extremum(extremum_op(instruction)));
                }
                Instruction::AboveState(detector_id) => {
                    require_stack(
                        model.clone(),
                        entry_kind,
                        instruction_name(instruction),
                        depth,
                        4,
                    )?;
                    depth -= 3;
                    ops.push(NativeOp::AboveState(*detector_id));
                }
                Instruction::PushCurrent(pos, neg) => {
                    if let Some(pair_index) =
                        current_pair_index_optional(*pos, *neg, limits.terminal_count)
                    {
                        if !limits.available_current_pairs.contains(&pair_index) {
                            if lower_prior_current_probe(
                                &mut ops,
                                &mut depth,
                                &mut max_stack_depth,
                                &mut prior_current_dependencies,
                                limits.prior_current_probes,
                                *pos,
                                *neg,
                            )? {
                                continue;
                            }
                            return Err(JitError::unsupported_program_op(
                                model,
                                format!(
                                    "PushCurrent terminal pair {} unavailable",
                                    format_current_pair(*pos, *neg)
                                ),
                            ));
                        }
                        if !current_pair_dependencies.contains(&pair_index) {
                            current_pair_dependencies.push(pair_index);
                        }
                        ops.push(NativeOp::LoadCurrent(pair_index));
                        push_stack(&mut depth, &mut max_stack_depth);
                    } else if !lower_prior_current_probe(
                        &mut ops,
                        &mut depth,
                        &mut max_stack_depth,
                        &mut prior_current_dependencies,
                        limits.prior_current_probes,
                        *pos,
                        *neg,
                    )? {
                        return Err(JitError::unsupported_program_op(
                            model,
                            format!(
                                "PushCurrent terminal pair {}",
                                format_current_pair(*pos, *neg)
                            ),
                        ));
                    }
                }
            }
        }

        if depth != 1 {
            return Err(stack_error(
                model,
                entry_kind,
                format!("final stack depth {depth}, expected 1"),
            ));
        }
        validate_entry_ops(model.clone(), entry_kind, &ops)?;
        let optimized_max_stack_depth =
            compute_native_max_stack_depth(model.clone(), entry_kind, &ops)?;
        if limits.dynamic_ddx {
            super::tangent_products::mark_postfix(&mut ops, limits.variable_names);
        }
        debug_assert!(optimized_max_stack_depth <= max_stack_depth);
        let branch_unknown_dependencies = collect_branch_unknown_dependencies(&ops);

        Ok(Self {
            ops,
            max_stack_depth: optimized_max_stack_depth,
            current_pair_dependencies,
            prior_current_dependencies,
            analog_occurrence_source: None,
            branch_unknown_dependencies,
        })
    }

    pub(crate) fn from_mir_equation(
        model: impl Into<SmolStr>,
        entry_kind: EntryKind,
        mir: &MirModel,
        equation_id: EquationId,
        limits: NativeLoweringLimits<'_>,
    ) -> JitResult<Self> {
        let model = model.into();
        limits.validate_mir(&model, mir)?;

        let mut lowerer = MirEquationLowerer::new(model, entry_kind, mir, equation_id, limits);
        lowerer.lower(lowerer.equation_expression()?)?;
        lowerer.finish()
    }

    pub(crate) fn from_mir_expression(
        model: impl Into<SmolStr>,
        entry_kind: EntryKind,
        mir: &MirModel,
        expr_id: ExprId,
        limits: NativeLoweringLimits<'_>,
    ) -> JitResult<Self> {
        Self::from_mir_expression_for_equation(
            model,
            entry_kind,
            mir,
            EquationId::new(0),
            expr_id,
            limits,
        )
    }

    pub(crate) fn from_mir_expression_for_equation(
        model: impl Into<SmolStr>,
        entry_kind: EntryKind,
        mir: &MirModel,
        equation_id: EquationId,
        expr_id: ExprId,
        limits: NativeLoweringLimits<'_>,
    ) -> JitResult<Self> {
        let model = model.into();
        limits.validate_mir(&model, mir)?;

        let mut lowerer = MirEquationLowerer::new(model, entry_kind, mir, equation_id, limits);
        lowerer.lower(expr_id)?;
        lowerer.finish()
    }

    #[cfg(test)]
    pub(crate) fn from_mir_expression_derivative(
        model: impl Into<SmolStr>,
        entry_kind: EntryKind,
        mir: &MirModel,
        equation_id: EquationId,
        expr_id: ExprId,
        axis: CanonicalDerivativeAxis,
        limits: NativeLoweringLimits<'_>,
    ) -> JitResult<Self> {
        let model = model.into();
        limits.validate_mir(&model, mir)?;

        let mut lowerer = MirEquationLowerer::new(model, entry_kind, mir, equation_id, limits);
        lowerer.lower_derivative(expr_id, axis)?;
        lowerer.finish()
    }

    #[cfg(test)]
    pub(crate) fn from_mir_expression_second_derivative(
        model: impl Into<SmolStr>,
        entry_kind: EntryKind,
        mir: &MirModel,
        equation_id: EquationId,
        expr_id: ExprId,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
        limits: NativeLoweringLimits<'_>,
    ) -> JitResult<Self> {
        let model = model.into();
        limits.validate_mir(&model, mir)?;

        let mut lowerer = MirEquationLowerer::new(model, entry_kind, mir, equation_id, limits);
        lowerer.lower_second_derivative(expr_id, first, second)?;
        lowerer.finish()
    }

    pub(crate) fn from_mir_expression_mixed_derivative(
        model: impl Into<SmolStr>,
        entry_kind: EntryKind,
        mir: &MirModel,
        equation_id: EquationId,
        expr_id: ExprId,
        axes: &[CanonicalDerivativeAxis],
        limits: NativeLoweringLimits<'_>,
    ) -> JitResult<Self> {
        let model = model.into();
        limits.validate_mir(&model, mir)?;

        let mut lowerer = MirEquationLowerer::new(model, entry_kind, mir, equation_id, limits);
        lowerer.lower_mixed_derivative(expr_id, axes)?;
        lowerer.finish()
    }

    pub(crate) fn from_mir_derivative(
        model: impl Into<SmolStr>,
        entry_kind: EntryKind,
        mir: &MirModel,
        equation_id: EquationId,
        axis: CanonicalDerivativeAxis,
        limits: NativeLoweringLimits<'_>,
    ) -> JitResult<Self> {
        let model = model.into();
        limits.validate_mir(&model, mir)?;

        let mut lowerer = MirEquationLowerer::new(model, entry_kind, mir, equation_id, limits);
        lowerer.lower_derivative(lowerer.equation_expression()?, axis)?;
        lowerer.finish()
    }

    pub(crate) fn with_analog_occurrence_source(
        mut self,
        source: Option<crate::analog_occurrences::AnalogOccurrenceSource>,
    ) -> Self {
        self.analog_occurrence_source = source;
        self
    }

    pub(crate) fn record_analog_counter(
        &mut self,
        slot: usize,
        indexed: Option<(&NativeProgram, usize, i64)>,
    ) -> JitResult<()> {
        if let Some((index, len, lower)) = indexed {
            // Semantic lowering captures the write address before changing data.
            // Reading that temporary again cannot replay an index expression.
            if !index
                .ops
                .iter()
                .all(|op| matches!(op, NativeOp::Const(_) | NativeOp::LoadVariable(_)))
            {
                return Err(JitError::InvalidCanonicalIr {
                    model: "analog occurrence".into(),
                    detail: "counter write address was not captured before assignment".into(),
                });
            }
            self.ops.extend_from_slice(&index.ops);
            self.ops.push(NativeOp::CheckedArrayIndex { len, lower });
            self.ops.push(NativeOp::Const(slot as f64));
            self.ops.push(NativeOp::Add);
        } else {
            self.ops.push(NativeOp::Const(slot as f64));
        }
        self.ops.extend(
            crate::analog_occurrences::AnalogOccurrenceSource::operands(
                self.analog_occurrence_source,
            )
            .map(NativeOp::Const),
        );
        self.ops.push(NativeOp::RecordAnalogCounter);
        self.max_stack_depth = compute_native_max_stack_depth(
            "analog occurrence".into(),
            EntryKind::Assignment,
            &self.ops,
        )?;
        Ok(())
    }

    pub(crate) fn ops(&self) -> &[NativeOp] {
        &self.ops
    }

    pub(super) fn mark_fixed_guard_reads(&mut self, fixed: &std::collections::BTreeSet<usize>) {
        if !self.ops.iter().any(|op| {
            matches!(
                op,
                NativeOp::DdtState(_) | NativeOp::IdtState(_) | NativeOp::IdtModState(_)
            )
        }) {
            return;
        }
        for op in &mut self.ops {
            if let NativeOp::LoadVariable(slot) = *op
                && fixed.contains(&slot)
            {
                *op = NativeOp::LoadFixedGuard(slot);
            }
        }
    }

    pub(crate) fn needs_guarded_conditionals(&self) -> bool {
        self.ops.contains(&NativeOp::IfElse)
            && self
                .ops
                .iter()
                .any(|op| crate::jit::ssa::Effects::for_op(*op).may_fail())
    }

    pub(crate) fn max_stack_depth(&self) -> usize {
        self.max_stack_depth
    }

    pub(crate) fn current_pair_dependencies(&self) -> &[usize] {
        &self.current_pair_dependencies
    }

    pub(crate) fn prior_current_dependencies(&self) -> &[usize] {
        &self.prior_current_dependencies
    }

    pub(crate) fn branch_unknown_dependencies(&self) -> &[usize] {
        &self.branch_unknown_dependencies
    }

    pub(crate) fn validate_dependency_metadata(&self) -> JitResult<()> {
        let current_pair_dependencies = collect_current_pair_dependencies(&self.ops);
        validate_dependency_list(
            "current-pair",
            &self.current_pair_dependencies,
            &current_pair_dependencies,
        )?;

        let prior_current_dependencies = collect_prior_current_dependencies(&self.ops);
        validate_dependency_list(
            "prior-current",
            &self.prior_current_dependencies,
            &prior_current_dependencies,
        )?;

        let branch_unknown_dependencies = collect_branch_unknown_dependencies(&self.ops);
        validate_dependency_list(
            "branch-unknown",
            &self.branch_unknown_dependencies,
            &branch_unknown_dependencies,
        )
    }
}

/// Which runtime read-set, if any, one operation contributes to.
///
/// The single place that decides this. Both program forms carry the same
/// operations, so a flat postfix program and a block program have to agree
/// about what an operation reads: a plan entry dispatched against one read-set
/// and executed against another reads a value nothing published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpDependency {
    /// A contribution current published by this same evaluation pass.
    CurrentPair(usize),
    /// A contribution current published by an earlier pass.
    PriorCurrent(usize),
    /// A branch unknown carried by the runtime's unknown vector.
    BranchUnknown(usize),
}

pub(crate) fn op_dependency(op: NativeOp) -> Option<OpDependency> {
    match op {
        NativeOp::LoadCurrent(index) => Some(OpDependency::CurrentPair(index)),
        NativeOp::LoadPriorCurrent(index) => Some(OpDependency::PriorCurrent(index)),
        NativeOp::LoadBranchUnknown(index) => Some(OpDependency::BranchUnknown(index)),
        _ => None,
    }
}

/// The three read-sets an operation stream implies, in first-appearance order.
///
/// Order is part of the contract, not an accident of collection: recorded
/// metadata is compared against these lists literally, so the same members in
/// another order read as a mismatch.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct OpDependencies {
    pub(crate) current_pairs: Vec<usize>,
    pub(crate) prior_currents: Vec<usize>,
    pub(crate) branch_unknowns: Vec<usize>,
}

/// Collect all three read-sets in one pass over an operation stream.
///
/// Takes an iterator rather than a slice because a block program's operations
/// are not contiguous: they sit inside its instructions, and the traversal that
/// visits them in layout order is the block program's own.
pub(crate) fn collect_op_dependencies(ops: impl IntoIterator<Item = NativeOp>) -> OpDependencies {
    let mut collected = OpDependencies::default();
    for op in ops {
        match op_dependency(op) {
            Some(OpDependency::CurrentPair(index)) => {
                push_unique_dependency(&mut collected.current_pairs, index);
            }
            Some(OpDependency::PriorCurrent(index)) => {
                push_unique_dependency(&mut collected.prior_currents, index);
            }
            Some(OpDependency::BranchUnknown(index)) => {
                push_unique_dependency(&mut collected.branch_unknowns, index);
            }
            None => {}
        }
    }
    collected
}

fn collect_current_pair_dependencies(ops: &[NativeOp]) -> Vec<usize> {
    let mut dependencies = Vec::new();
    for op in ops {
        if let Some(OpDependency::CurrentPair(index)) = op_dependency(*op) {
            push_unique_dependency(&mut dependencies, index);
        }
    }
    dependencies
}

fn collect_prior_current_dependencies(ops: &[NativeOp]) -> Vec<usize> {
    let mut dependencies = Vec::new();
    for op in ops {
        if let Some(OpDependency::PriorCurrent(index)) = op_dependency(*op) {
            push_unique_dependency(&mut dependencies, index);
        }
    }
    dependencies
}

fn collect_branch_unknown_dependencies(ops: &[NativeOp]) -> Vec<usize> {
    let mut dependencies = Vec::new();
    for op in ops {
        if let Some(OpDependency::BranchUnknown(index)) = op_dependency(*op) {
            push_unique_dependency(&mut dependencies, index);
        }
    }
    dependencies
}

fn push_unique_dependency(dependencies: &mut Vec<usize>, index: usize) {
    if !dependencies.contains(&index) {
        dependencies.push(index);
    }
}

fn validate_dependency_list(name: &str, recorded: &[usize], actual: &[usize]) -> JitResult<()> {
    if recorded == actual {
        return Ok(());
    }

    Err(JitError::InternalCompilerError {
        model: "native-program".into(),
        detail: format!(
            "{name} dependency metadata mismatch: recorded {recorded:?}, op stream requires {actual:?}"
        )
        .into(),
    })
}

struct FactorGuard {
    arg: ExprId,
    safe: f64,
    conditions: Vec<Flat<ExprId>>,
}

impl FactorGuard {
    fn safe_value(name: &str) -> Option<f64> {
        match name {
            "sqrt" | "hypot" | "atan2" => Some(1.0),
            "acosh" => Some(2.0),
            "asin" | "acos" => Some(0.0),
            _ => None,
        }
    }
}

struct MirEquationLowerer<'a, 'limits> {
    model: SmolStr,
    entry_kind: EntryKind,
    mir: &'a MirModel,
    equation_id: EquationId,
    limits: NativeLoweringLimits<'limits>,
    ops: Vec<NativeOp>,
    depth: usize,
    max_stack_depth: usize,
    current_pair_dependencies: Vec<usize>,
    prior_current_dependencies: Vec<usize>,
    limiter_context_stack: Vec<LimiterLoweringContext>,
    factor_guard: Option<FactorGuard>,
}

#[derive(Debug, Clone, Copy)]
struct LimiterLoweringContext {
    proposed: ExprId,
    type_metadata: Option<ExprId>,
    slot: usize,
    initial_zero: bool,
}

impl<'a, 'limits> MirEquationLowerer<'a, 'limits> {
    fn new(
        model: SmolStr,
        entry_kind: EntryKind,
        mir: &'a MirModel,
        equation_id: EquationId,
        limits: NativeLoweringLimits<'limits>,
    ) -> Self {
        Self {
            model,
            entry_kind,
            mir,
            equation_id,
            limits,
            ops: Vec::new(),
            depth: 0,
            max_stack_depth: 0,
            current_pair_dependencies: Vec::new(),
            prior_current_dependencies: Vec::new(),
            limiter_context_stack: Vec::new(),
            factor_guard: None,
        }
    }

    /// The expression of the lowered equation, which must sit at its own
    /// index in the MIR equation arena.
    fn equation_expression(&self) -> JitResult<ExprId> {
        self.mir
            .equations
            .get(usize::from(self.equation_id))
            .filter(|equation| equation.id == self.equation_id)
            .map(|equation| equation.expression.id)
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: self.model.clone(),
                detail: format!(
                    "MIR equation {} is outside equation arena",
                    self.equation_id
                )
                .into(),
            })
    }

    /// Checks the finished lowering left exactly one value and publishes it as
    /// a program.
    fn finish(self) -> JitResult<NativeProgram> {
        let Self {
            model,
            entry_kind,
            mut ops,
            limits,
            depth,
            max_stack_depth,
            current_pair_dependencies,
            prior_current_dependencies,
            ..
        } = self;
        if depth != 1 {
            return Err(stack_error(
                model,
                entry_kind,
                format!("final stack depth {depth}, expected 1"),
            ));
        }
        validate_entry_ops(model.clone(), entry_kind, &ops)?;
        let optimized_max_stack_depth = compute_native_max_stack_depth(model, entry_kind, &ops)?;
        if limits.dynamic_ddx {
            super::tangent_products::mark_postfix(&mut ops, limits.variable_names);
        }
        debug_assert!(optimized_max_stack_depth <= max_stack_depth);
        let branch_unknown_dependencies = collect_branch_unknown_dependencies(&ops);
        Ok(NativeProgram {
            ops,
            max_stack_depth: optimized_max_stack_depth,
            current_pair_dependencies,
            prior_current_dependencies,
            analog_occurrence_source: None,
            branch_unknown_dependencies,
        })
    }

    fn lower(&mut self, expr_id: ExprId) -> JitResult<()> {
        let expression = self.expression(expr_id)?;
        match &expression.kind {
            HirExprKind::Number { value, .. } => self.push(NativeOp::Const(*value)),
            HirExprKind::Identifier { name } => self.lower_identifier(name.as_str()),
            HirExprKind::ArrayAccess {
                array,
                index,
                discrete_validity,
                packed,
            } => {
                if let Some(packed) = packed {
                    self.lower_packed_array_access(
                        array.as_str(),
                        discrete_validity.as_deref(),
                        *index,
                        packed,
                    )
                } else {
                    self.lower_array_access(array.as_str(), discrete_validity.as_deref(), *index)
                }
            }
            HirExprKind::BranchAccess {
                kind: access,
                pos,
                neg,
                ..
            } => self.lower_branch_access(access, pos.as_str(), neg.as_deref()),
            HirExprKind::NamedBranchAccess {
                kind: access, name, ..
            } => self.lower_named_branch_access(access, name.as_str()),
            HirExprKind::ArrayIndex {
                operand,
                lower,
                len,
            } => {
                self.lower(*operand)?;
                self.append_unary(NativeOp::CheckedArrayIndex {
                    lower: *lower,
                    len: *len as usize,
                })
            }
            HirExprKind::Unary { op, operand } => self.lower_unary(op.as_str(), *operand),
            HirExprKind::Binary { op, left, right } => {
                self.lower_binary(op.as_str(), *left, *right)
            }
            HirExprKind::Conditional { .. } => {
                // A right-nested chain lowers in a loop, appending the ops
                // lowering each arm's else-branch in turn would, in order.
                let (arms, tail) = conditional_chain(&self.mir.expressions, expr_id);
                for [_, condition, then_expr] in &arms {
                    self.lower(*condition)?;
                    self.lower(*then_expr)?;
                }
                self.lower(tail)?;
                arms.iter().try_for_each(|_| self.append_ifelse())
            }
            HirExprKind::SystemFunction { name, args } => {
                self.lower_system_function_call(expression.id, name.as_str(), args.as_slice())
            }
            HirExprKind::Call { name, args } => match normalize_intrinsic_name(name).as_str() {
                "ddt" => self.lower_ddt_operator(expression.id, args.as_slice(), None),
                "idt" => self.lower_idt_operator(expression.id, args.as_slice(), None, None, None),
                "idtmod" => self.lower_idtmod_call(expression.id, args.as_slice()),
                "transition" => self.lower_transition_call(expression.id, args.as_slice()),
                "slew" => self.lower_slew_call(expression.id, args.as_slice()),
                "absdelay" => self.lower_absdelay_call(expression.id, args.as_slice()),
                "laplace_zp" | "laplace_zd" | "laplace_np" | "laplace_nd" => {
                    let slot = self.laplace_slot(expression.id, name.as_str(), args)?;
                    self.lower(args[0])?;
                    self.append_unary(NativeOp::LaplaceState(slot))
                }
                "zi_zp" | "zi_zd" | "zi_np" | "zi_nd" => {
                    self.lower_zi_call(expression.id, args.as_slice())
                }
                "cross" => self.lower_cross_call(expression.id, args.as_slice()),
                "last_crossing" => self.lower_last_crossing_call(expression.id, args.as_slice()),
                "above" => self.lower_above_call(expression.id, args.as_slice()),
                "timer" => self.lower_timer_call(expression.id, args.as_slice()),
                "ddx" => self.lower_ddx_call(args.as_slice()),
                _ => self.lower_intrinsic_call(name.as_str(), args.as_slice()),
            },
            HirExprKind::AnalogOperator { op } => self.lower_analog_operator(expression.id, op),
            HirExprKind::NoiseSource {
                source, operands, ..
            } => self.lower_noise_source(source.as_str(), operands.as_slice()),
            HirExprKind::NullArgument
            | HirExprKind::StringLiteral { .. }
            | HirExprKind::ArrayLiteral { .. } => Err(self.unsupported(format!(
                "expression kind {}",
                expression_kind_name(&expression.kind)
            ))),
        }
    }

    fn lower_noise_source(&mut self, source: &str, operands: &[ExprId]) -> JitResult<()> {
        match source.to_ascii_lowercase().as_str() {
            "white" => {
                if operands.len() != 1 {
                    return Err(self.unsupported(format!(
                        "noise source {source} expects one operand, found {}",
                        operands.len()
                    )));
                }
                self.push(NativeOp::Const(0.0))
            }
            "flicker" => {
                if operands.len() != 2 {
                    return Err(self.unsupported(format!(
                        "noise source {source} expects two operands, found {}",
                        operands.len()
                    )));
                }
                self.push(NativeOp::Const(0.0))
            }
            // Both table spellings. `noise_table_log` used to lower to the
            // same `Table` kind as `noise_table`; the grouped-noise landing
            // split it out as `TableLog` and taught every other reader the new
            // spelling, so a large-signal residual that still only knows
            // `table` refuses a model it compiled the day before.
            "table" | "tablelog" => self.push(NativeOp::Const(0.0)),
            _ => Err(self.unsupported(format!("noise source {source}"))),
        }
    }

    fn lower_system_function_call(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
    ) -> JitResult<()> {
        match normalize_intrinsic_name(name).as_str() {
            "limit" => self.lower_limit_call(expr_id, args),
            "table_model" => self.lower_table_model_call(expr_id, args),
            _ => self.lower_intrinsic_call(name, args),
        }
    }

    fn lower_analog_operator(&mut self, expr_id: ExprId, op: &HirAnalogOperator) -> JitResult<()> {
        match op {
            HirAnalogOperator::Limit {
                proposed,
                candidate,
                type_metadata,
                selector,
            } => self.lower_named_limit_operator(
                expr_id,
                *proposed,
                *candidate,
                *type_metadata,
                selector,
            ),
            HirAnalogOperator::LimiterArgument { argument } => {
                self.lower_limiter_argument(*argument)
            }
        }
    }

    fn lower_named_limit_operator(
        &mut self,
        expr_id: ExprId,
        proposed: ExprId,
        candidate: ExprId,
        type_metadata: Option<ExprId>,
        selector: &str,
    ) -> JitResult<()> {
        let Some(slot) = self.limits.canonical_limit_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "named limiter '{selector}' expression {expr_id} state slot"
            )));
        };

        // Preserve the oriented proposal alongside the candidate so the
        // runtime helper can both bypass limiting for probe/small-signal
        // evaluation and report whether the limiter changed this Newton
        // iterate.
        self.lower_oriented_limiter_proposed(proposed, type_metadata)?;
        self.limiter_context_stack.push(LimiterLoweringContext {
            proposed,
            type_metadata,
            slot,
            initial_zero: selector == crate::semantic::LIMEXP_LIMITER,
        });
        let candidate_result = self.lower(candidate);
        self.limiter_context_stack.pop();
        candidate_result?;
        self.pop_binary("named limiter candidate publish")?;
        self.ops.push(NativeOp::LimiterStore(slot));
        Ok(())
    }

    fn lower_limiter_argument(&mut self, argument: HirLimiterArgument) -> JitResult<()> {
        let Some(context) = self.limiter_context_stack.last().copied() else {
            return Err(self.unsupported(format!(
                "named limiter implicit {} argument escaped its limiter body",
                limiter_argument_name(argument)
            )));
        };
        if argument == HirLimiterArgument::Previous && context.initial_zero {
            self.push(NativeOp::Const(0.0))?;
        } else {
            self.lower_oriented_limiter_proposed(context.proposed, context.type_metadata)?;
        }
        if argument == HirLimiterArgument::Previous {
            self.ops.push(NativeOp::LimiterPrevious(context.slot));
        }
        Ok(())
    }

    fn lower_oriented_limiter_proposed(
        &mut self,
        proposed: ExprId,
        type_metadata: Option<ExprId>,
    ) -> JitResult<()> {
        if let Some(type_metadata) = type_metadata {
            self.lower(type_metadata)?;
            self.lower(proposed)?;
            self.append_arithmetic("Mul")
        } else {
            self.lower(proposed)
        }
    }

    fn lower_ddx_call(&mut self, args: &[ExprId]) -> JitResult<()> {
        let [expr, probe] = args else {
            return Err(self.unsupported(format!(
                "analog operator ddx expects two operands, found {}",
                args.len()
            )));
        };
        self.lower_ddx_projection_mixed(*expr, *probe, &[])
    }

    fn ddx_probe_projection(&self, probe: ExprId) -> JitResult<DdxProjection> {
        let expression = self.expression(probe)?;
        match &expression.kind {
            HirExprKind::BranchAccess {
                kind: access,
                pos,
                neg,
                ..
            } if is_flow_access(access) => {
                let mapping = self
                    .resolve_current_branch_runtime_mapping(pos.as_str(), neg.as_deref())?
                    .ok_or_else(|| {
                        self.unsupported(
                            "ddx flow probe requires a solver-owned branch-current unknown",
                        )
                    })?;
                Ok(DdxProjection::Branch {
                    runtime_index: mapping.runtime_index,
                    inverted: mapping.inverted,
                })
            }
            HirExprKind::BranchAccess { pos, neg, .. } => Ok(DdxProjection::Potential(
                self.branch_endpoint(pos.as_str())?,
                neg.as_deref()
                    .map(|node| self.branch_endpoint(node))
                    .transpose()?
                    .flatten(),
            )),
            HirExprKind::NamedBranchAccess {
                kind: access, name, ..
            } if is_flow_access(access) => {
                let unknown = self.named_branch_unknown(name).ok_or_else(|| {
                    self.unsupported(format!(
                        "ddx flow probe I(<{name}>) requires a solver-owned branch-current unknown"
                    ))
                })?;
                let mapping = self.map_canonical_branch_unknown(usize::from(unknown.id))?;
                Ok(DdxProjection::Branch {
                    runtime_index: mapping.runtime_index,
                    inverted: mapping.inverted,
                })
            }
            HirExprKind::NamedBranchAccess { name, .. } => {
                let branch = self
                    .mir
                    .branches
                    .iter()
                    .find(|branch| branch.name.as_str() == name.as_str())
                    .ok_or_else(|| self.unsupported(format!("unknown ddx probe branch {name}")))?;
                Ok(DdxProjection::Potential(branch.pos_node, branch.neg_node))
            }
            other => Err(self.unsupported(format!(
                "ddx probe must be a branch potential or solver-owned branch flow, found {}",
                expression_kind_name(other)
            ))),
        }
    }

    fn lower_derivative(&mut self, expr_id: ExprId, wrt: CanonicalDerivativeAxis) -> JitResult<()> {
        let expression = self.expression(expr_id)?;
        let scheduled_zi = matches!(
            &expression.kind,
            HirExprKind::Call { name, .. }
                if matches!(normalize_intrinsic_name(name).as_str(), "zi_zp" | "zi_zd" | "zi_np" | "zi_nd")
        );
        if !scheduled_zi && self.expr_derivative_is_zero(expr_id, wrt)? {
            return self.push(NativeOp::Const(0.0));
        }
        match &expression.kind {
            HirExprKind::ArrayIndex { .. } => {
                self.lower(expr_id)?;
                self.push(NativeOp::Const(0.0))?;
                self.append_checked_value()
            }
            HirExprKind::NullArgument
            | HirExprKind::Number { .. }
            | HirExprKind::StringLiteral { .. }
            | HirExprKind::ArrayLiteral { .. }
            | HirExprKind::NoiseSource { .. } => self.push(NativeOp::Const(0.0)),
            HirExprKind::Identifier { name } => {
                self.lower_identifier_derivative(name.as_str(), wrt)
            }
            HirExprKind::BranchAccess {
                kind: access,
                pos,
                neg,
                ..
            } => self.lower_branch_access_derivative(access, pos.as_str(), neg.as_deref(), wrt),
            HirExprKind::NamedBranchAccess {
                kind: access, name, ..
            } => self.lower_named_branch_access_derivative(access, name.as_str(), wrt),
            HirExprKind::Unary { op, operand } => {
                self.lower_unary_derivative(op.as_str(), *operand, wrt)
            }
            HirExprKind::Binary { op, left, right } if self.scaled_algebra(op, *left, *right) => {
                self.lower_algebra_derivative(expr_id, &[wrt])
            }
            HirExprKind::Binary { op, left, right } => {
                self.lower_binary_derivative(op.as_str(), *left, *right, wrt)
            }
            HirExprKind::Conditional { .. } => {
                let (arms, tail) = conditional_chain(&self.mir.expressions, expr_id);
                let zero =
                    chain_suffix_is_zero(&arms, tail, |id| self.expr_derivative_is_zero(id, wrt))?;
                let opened = self.lower_chain_arms(&arms, &zero, |lowerer, id| {
                    lowerer.lower_derivative(id, wrt)
                })?;
                if opened == arms.len() {
                    self.lower_derivative(tail, wrt)?;
                }
                (0..opened).try_for_each(|_| self.append_ifelse())
            }
            HirExprKind::SystemFunction { name, args } => self.lower_system_function_derivative(
                expression.id,
                name.as_str(),
                args.as_slice(),
                wrt,
            ),
            HirExprKind::Call { name, args } => {
                self.lower_call_derivative(expression.id, name.as_str(), args.as_slice(), wrt)
            }
            HirExprKind::ArrayAccess {
                packed: Some(_), ..
            } => self.push(NativeOp::Const(0.0)),
            HirExprKind::ArrayAccess { array, index, .. } => {
                self.lower_array_access_derivative(array.as_str(), *index, wrt)
            }
            HirExprKind::AnalogOperator { op } => {
                self.lower_analog_operator_derivative(expr_id, op, wrt)
            }
        }
    }

    fn lower_second_derivative(
        &mut self,
        expr_id: ExprId,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let expression = self.expression(expr_id)?;
        let scheduled_zi = matches!(
            &expression.kind,
            HirExprKind::Call { name, .. }
                if matches!(normalize_intrinsic_name(name).as_str(), "zi_zp" | "zi_zd" | "zi_np" | "zi_nd")
        );
        if !scheduled_zi && self.expr_second_derivative_is_zero(expr_id, first, second)? {
            return self.push(NativeOp::Const(0.0));
        }
        match &expression.kind {
            HirExprKind::ArrayIndex { .. } => {
                self.lower(expr_id)?;
                self.push(NativeOp::Const(0.0))?;
                self.append_checked_value()
            }
            HirExprKind::NullArgument
            | HirExprKind::Number { .. }
            | HirExprKind::StringLiteral { .. }
            | HirExprKind::ArrayLiteral { .. }
            | HirExprKind::NoiseSource { .. }
            | HirExprKind::BranchAccess { .. }
            | HirExprKind::NamedBranchAccess { .. } => self.push(NativeOp::Const(0.0)),
            HirExprKind::Identifier { name } => {
                self.lower_identifier_second_derivative(name.as_str(), first, second)
            }
            HirExprKind::Unary { op, operand } => {
                self.lower_unary_second_derivative(op.as_str(), *operand, first, second)
            }
            HirExprKind::Binary { op, left, right } if self.scaled_algebra(op, *left, *right) => {
                self.lower_algebra_derivative(expr_id, &[first, second])
            }
            HirExprKind::Binary { op, left, right } => {
                self.lower_binary_second_derivative(op.as_str(), *left, *right, first, second)
            }
            HirExprKind::Conditional { .. } => {
                let (arms, tail) = conditional_chain(&self.mir.expressions, expr_id);
                let zero = chain_suffix_is_zero(&arms, tail, |id| {
                    self.expr_second_derivative_is_zero(id, first, second)
                })?;
                let opened = self.lower_chain_arms(&arms, &zero, |lowerer, id| {
                    lowerer.lower_second_derivative(id, first, second)
                })?;
                if opened == arms.len() {
                    self.lower_second_derivative(tail, first, second)?;
                }
                (0..opened).try_for_each(|_| self.append_ifelse())
            }
            HirExprKind::SystemFunction { name, args } => self
                .lower_system_function_second_derivative(
                    expression.id,
                    name.as_str(),
                    args.as_slice(),
                    first,
                    second,
                ),
            HirExprKind::Call { name, args } => self.lower_call_second_derivative(
                expression.id,
                name.as_str(),
                args.as_slice(),
                first,
                second,
            ),
            HirExprKind::ArrayAccess {
                packed: Some(_), ..
            } => self.push(NativeOp::Const(0.0)),
            HirExprKind::ArrayAccess { array, index, .. } => {
                self.lower_array_access_second_derivative(array.as_str(), *index, first, second)
            }
            HirExprKind::AnalogOperator { op } => {
                self.lower_analog_operator_second_derivative(op, first, second)
            }
        }
    }

    fn expr_derivative_is_zero(
        &self,
        expr_id: ExprId,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<bool> {
        let expression = self.expression(expr_id)?;
        match &expression.kind {
            HirExprKind::ArrayIndex { .. } => Ok(false),
            HirExprKind::NullArgument
            | HirExprKind::Number { .. }
            | HirExprKind::StringLiteral { .. }
            | HirExprKind::ArrayLiteral { .. }
            | HirExprKind::NoiseSource { .. } => Ok(true),
            HirExprKind::Identifier { name } => Ok(self.identifier_derivative_is_zero(name, wrt)),
            HirExprKind::BranchAccess {
                kind: access,
                pos,
                neg,
                ..
            } => self.branch_access_derivative_is_zero(access, pos.as_str(), neg.as_deref(), wrt),
            HirExprKind::NamedBranchAccess {
                kind: access, name, ..
            } => self.named_branch_access_derivative_is_zero(access, name.as_str(), wrt),
            HirExprKind::Unary { op, operand } => match op.as_str() {
                "Pos" | "Neg" => self.expr_derivative_is_zero(*operand, wrt),
                "Not" | "BitNot" | "ToInteger" | FROZEN_DERIVATIVE_UNARY => Ok(true),
                _ => Ok(false),
            },
            HirExprKind::Binary { op, left, right } => match op.as_str() {
                // The checked primal is not part of the returned value, so it
                // cannot contribute a slope either.
                "CheckedValue" | "DiscreteValue" => self.expr_derivative_is_zero(*right, wrt),
                "Add" | "Sub" | "Mul" | "Div" | "Mod" => Ok(self
                    .expr_derivative_is_zero(*left, wrt)?
                    && self.expr_derivative_is_zero(*right, wrt)?),
                "Pow" => {
                    if self.constant_number(*right).is_some() {
                        self.expr_derivative_is_zero(*left, wrt)
                    } else {
                        Ok(self.expr_derivative_is_zero(*left, wrt)?
                            && self.expr_derivative_is_zero(*right, wrt)?)
                    }
                }
                "IntAdd" | "IntSub" | "IntMul" | "IntDiv" | "IntMod" | "IntPow" | "Eq" | "Ne"
                | "Lt" | "Le" | "Gt" | "Ge" | "And" | "Or" | "BitAnd" | "BitOr" | "BitXor"
                | "Shl" | "Shr" => Ok(true),
                _ => Ok(false),
            },
            HirExprKind::Conditional { .. } => {
                let (arms, tail) = conditional_chain(&self.mir.expressions, expr_id);
                for [_, _, then_expr] in arms {
                    if !self.expr_derivative_is_zero(then_expr, wrt)? {
                        return Ok(false);
                    }
                }
                self.expr_derivative_is_zero(tail, wrt)
            }
            HirExprKind::SystemFunction { name, args } | HirExprKind::Call { name, args } => {
                self.call_derivative_is_zero(name.as_str(), args.as_slice(), wrt)
            }
            HirExprKind::ArrayAccess {
                packed: Some(_), ..
            } => Ok(true),
            HirExprKind::ArrayAccess { array, .. } => {
                Ok(self.array_derivative_is_zero(array.as_str(), wrt))
            }
            HirExprKind::AnalogOperator { op } => self.analog_operator_derivative_is_zero(op, wrt),
        }
    }

    fn expr_second_derivative_is_zero(
        &self,
        expr_id: ExprId,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<bool> {
        let expression = self.expression(expr_id)?;
        match &expression.kind {
            HirExprKind::ArrayIndex { .. } => Ok(false),
            HirExprKind::NullArgument
            | HirExprKind::Number { .. }
            | HirExprKind::StringLiteral { .. }
            | HirExprKind::ArrayLiteral { .. }
            | HirExprKind::NoiseSource { .. }
            | HirExprKind::BranchAccess { .. }
            | HirExprKind::NamedBranchAccess { .. } => Ok(true),
            HirExprKind::Identifier { name } => {
                Ok(self.identifier_second_derivative_is_zero(name, first, second))
            }
            HirExprKind::Unary { op, operand } => match op.as_str() {
                "Pos" | "Neg" => self.expr_second_derivative_is_zero(*operand, first, second),
                "Not" | "BitNot" | "ToInteger" | FROZEN_DERIVATIVE_UNARY => Ok(true),
                _ => Ok(false),
            },
            HirExprKind::Binary { op, left, right } => match op.as_str() {
                "CheckedValue" | "DiscreteValue" => {
                    self.expr_second_derivative_is_zero(*right, first, second)
                }
                "Add" | "Sub" | "Mod" => Ok(self
                    .expr_second_derivative_is_zero(*left, first, second)?
                    && self.expr_second_derivative_is_zero(*right, first, second)?),
                "Mul" => Ok(self.expr_second_derivative_is_zero(*left, first, second)?
                    && self.expr_second_derivative_is_zero(*right, first, second)?
                    && (self.expr_derivative_is_zero(*left, first)?
                        || self.expr_derivative_is_zero(*right, second)?)
                    && (self.expr_derivative_is_zero(*left, second)?
                        || self.expr_derivative_is_zero(*right, first)?)),
                "Div" => Ok(self.expr_second_derivative_is_zero(*left, first, second)?
                    && self.expr_second_derivative_is_zero(*right, first, second)?
                    && self.expr_derivative_is_zero(*left, first)?
                    && self.expr_derivative_is_zero(*left, second)?
                    && self.expr_derivative_is_zero(*right, first)?
                    && self.expr_derivative_is_zero(*right, second)?),
                "Pow" => {
                    if self.constant_number(*right).is_some() {
                        Ok(self.expr_second_derivative_is_zero(*left, first, second)?
                            && (self.expr_derivative_is_zero(*left, first)?
                                || self.expr_derivative_is_zero(*left, second)?))
                    } else {
                        Ok(self.expr_second_derivative_is_zero(*left, first, second)?
                            && self.expr_second_derivative_is_zero(*right, first, second)?
                            && self.expr_derivative_is_zero(*left, first)?
                            && self.expr_derivative_is_zero(*left, second)?
                            && self.expr_derivative_is_zero(*right, first)?
                            && self.expr_derivative_is_zero(*right, second)?)
                    }
                }
                "IntAdd" | "IntSub" | "IntMul" | "IntDiv" | "IntMod" | "IntPow" | "Eq" | "Ne"
                | "Lt" | "Le" | "Gt" | "Ge" | "And" | "Or" | "BitAnd" | "BitOr" | "BitXor"
                | "Shl" | "Shr" => Ok(true),
                _ => Ok(false),
            },
            HirExprKind::Conditional { .. } => {
                let (arms, tail) = conditional_chain(&self.mir.expressions, expr_id);
                for [_, _, then_expr] in arms {
                    if !self.expr_second_derivative_is_zero(then_expr, first, second)? {
                        return Ok(false);
                    }
                }
                self.expr_second_derivative_is_zero(tail, first, second)
            }
            HirExprKind::SystemFunction { name, args } | HirExprKind::Call { name, args } => {
                self.call_second_derivative_is_zero(name.as_str(), args.as_slice(), first, second)
            }
            HirExprKind::ArrayAccess {
                packed: Some(_), ..
            } => Ok(true),
            HirExprKind::ArrayAccess { array, .. } => {
                Ok(self.array_second_derivative_is_zero(array.as_str(), first, second))
            }
            HirExprKind::AnalogOperator { op } => {
                self.analog_operator_second_derivative_is_zero(op, first, second)
            }
        }
    }

    fn identifier_derivative_is_zero(&self, name: &str, wrt: CanonicalDerivativeAxis) -> bool {
        match self.limits.identifier_slot(self.mir, name) {
            Some(NativeIdentifierSlot::Parameter(_)) => true,
            Some(NativeIdentifierSlot::Variable(_)) => {
                let shadow_name = format!("{name}{}", wrt.shadow_suffix());
                self.limits
                    .identifier_slot(self.mir, &shadow_name)
                    .is_none()
            }
            None => false,
        }
    }

    fn identifier_second_derivative_is_zero(
        &self,
        name: &str,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> bool {
        match self.limits.identifier_slot(self.mir, name) {
            Some(NativeIdentifierSlot::Parameter(_)) => true,
            Some(NativeIdentifierSlot::Variable(_)) => {
                let first_shadow = format!("{name}{}", first.shadow_suffix());
                let second_shadow = format!("{first_shadow}{}", second.shadow_suffix());
                self.limits
                    .identifier_slot(self.mir, &second_shadow)
                    .is_none()
            }
            None => false,
        }
    }

    fn array_derivative_is_zero(&self, array: &str, wrt: CanonicalDerivativeAxis) -> bool {
        let suffix = wrt.shadow_suffix();
        !self.limits.variable_names.iter().any(|variable| {
            variable
                .strip_prefix(array)
                .is_some_and(|tail| tail.contains(&suffix))
        })
    }

    fn array_second_derivative_is_zero(
        &self,
        array: &str,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> bool {
        let suffix = format!("{}{}", first.shadow_suffix(), second.shadow_suffix());
        !self.limits.variable_names.iter().any(|variable| {
            variable
                .strip_prefix(array)
                .is_some_and(|tail| tail.contains(&suffix))
        })
    }

    fn branch_access_derivative_is_zero(
        &self,
        access: &AccessKind,
        pos: &str,
        neg: Option<&str>,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<bool> {
        if is_flow_access(access) {
            return match wrt {
                CanonicalDerivativeAxis::Branch(runtime_branch) => {
                    let nonzero = if let Some(mapping) =
                        self.resolve_current_branch_runtime_mapping(pos, neg)?
                    {
                        mapping.runtime_index == runtime_branch
                    } else {
                        false
                    };
                    Ok(!nonzero)
                }
                CanonicalDerivativeAxis::Node(_) | CanonicalDerivativeAxis::LimiterCorrection => {
                    Ok(true)
                }
            };
        }
        let pos = self.branch_endpoint(pos)?;
        let neg = neg
            .map(|node| self.branch_endpoint(node))
            .transpose()?
            .flatten();
        Ok(match wrt {
            CanonicalDerivativeAxis::Node(node) => {
                branch_voltage_derivative(pos, neg, node).to_bits() == 0.0_f64.to_bits()
            }
            CanonicalDerivativeAxis::Branch(_) | CanonicalDerivativeAxis::LimiterCorrection => true,
        })
    }

    fn named_branch_access_derivative_is_zero(
        &self,
        access: &AccessKind,
        name: &str,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<bool> {
        if is_flow_access(access) {
            return match wrt {
                CanonicalDerivativeAxis::Branch(runtime_branch) => {
                    let nonzero = if let Some(branch_unknown) = self.named_branch_unknown(name) {
                        self.map_canonical_branch_unknown(usize::from(branch_unknown.id))?
                            .runtime_index
                            == runtime_branch
                    } else {
                        false
                    };
                    Ok(!nonzero)
                }
                CanonicalDerivativeAxis::Node(_) | CanonicalDerivativeAxis::LimiterCorrection => {
                    Ok(true)
                }
            };
        }
        let branch = self
            .mir
            .branches
            .iter()
            .find(|branch| branch.name.as_str() == name);
        Ok(match (branch, wrt) {
            (Some(branch), CanonicalDerivativeAxis::Node(node)) => {
                branch_voltage_derivative(branch.pos_node, branch.neg_node, node).to_bits()
                    == 0.0_f64.to_bits()
            }
            (
                _,
                CanonicalDerivativeAxis::Branch(_) | CanonicalDerivativeAxis::LimiterCorrection,
            ) => true,
            (None, CanonicalDerivativeAxis::Node(_)) => false,
        })
    }

    fn call_derivative_is_zero(
        &self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<bool> {
        let normalized = normalize_intrinsic_name(name);
        match normalized.as_str() {
            "limit" if wrt == CanonicalDerivativeAxis::LimiterCorrection => Ok(false),
            query if electrically_independent_query(query) => Ok(true),
            "vt" | "thermal_vt" => match args {
                [] => Ok(true),
                [temperature] => self.expr_derivative_is_zero(*temperature, wrt),
                _ => Ok(false),
            },
            "simparam" => match args {
                [_] => Ok(true),
                [_, fallback] => self.expr_derivative_is_zero(*fallback, wrt),
                _ => Ok(false),
            },
            "white_noise" | "flicker_noise" | "noise_table" | "noise_table_log" => Ok(true),
            "slew" | "idt" if (1..=3).contains(&args.len()) => {
                for argument in args {
                    if !self.expr_derivative_is_zero(*argument, wrt)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            "absdelay" if (2..=3).contains(&args.len()) => {
                // The read position depends on td as well as the current
                // sample. maxdelay is a frozen definition, not a runtime axis.
                Ok(self.expr_derivative_is_zero(args[0], wrt)?
                    && self.expr_derivative_is_zero(args[1], wrt)?)
            }
            "abs"
            | "fabs"
            | "sqrt"
            | "exp"
            | "ln"
            | "log"
            | "log10"
            | "sin"
            | "cos"
            | "tan"
            | "sinh"
            | "cosh"
            | "tanh"
            | "asinh"
            | "acosh"
            | "atanh"
            | "expm1"
            | "ln1p"
            | "asin"
            | "acos"
            | "atan"
            | "limexp"
            | "__rspice_limited_exp"
            | "floor"
            | "ceil"
            | "limit"
            | "ddt"
            | "transition"
                if !args.is_empty() =>
            {
                self.expr_derivative_is_zero(args[0], wrt)
            }
            "pow" if args.len() == 2 => {
                if self.constant_number(args[1]).is_some() {
                    self.expr_derivative_is_zero(args[0], wrt)
                } else {
                    Ok(self.expr_derivative_is_zero(args[0], wrt)?
                        && self.expr_derivative_is_zero(args[1], wrt)?)
                }
            }
            "min" | "max" | "atan2" | "hypot" if args.len() == 2 => Ok(self
                .expr_derivative_is_zero(args[0], wrt)?
                && self.expr_derivative_is_zero(args[1], wrt)?),
            "ddx" | "table_model" | "idtmod" | "laplace_zp" | "laplace_zd" | "laplace_np"
            | "laplace_nd" | "zi_zp" | "zi_zd" | "zi_np" | "zi_nd" => Ok(false),
            _ => Ok(false),
        }
    }

    fn call_second_derivative_is_zero(
        &self,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<bool> {
        let normalized = normalize_intrinsic_name(name);
        match normalized.as_str() {
            query if electrically_independent_query(query) => Ok(true),
            "vt" | "thermal_vt" => match args {
                [] => Ok(true),
                [temperature] => self.expr_second_derivative_is_zero(*temperature, first, second),
                _ => Ok(false),
            },
            "simparam" => match args {
                [_] => Ok(true),
                [_, fallback] => self.expr_second_derivative_is_zero(*fallback, first, second),
                _ => Ok(false),
            },
            "white_noise" | "flicker_noise" | "noise_table" | "noise_table_log" | "floor"
            | "ceil" => Ok(true),
            "abs" | "fabs" if args.len() == 1 => {
                // The sign is locally fixed, but a nonlinear operand retains
                // its curvature on either side of zero.
                self.expr_second_derivative_is_zero(args[0], first, second)
            }
            "slew" | "idt" | "idtmod" if (1..=4).contains(&args.len()) => {
                for argument in args {
                    if !self.expr_second_derivative_is_zero(*argument, first, second)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            "absdelay" if (2..=3).contains(&args.len()) => {
                // Changing both the sample and read position can produce a
                // mixed derivative even when each operand is affine.
                let independent_first = self.expr_derivative_is_zero(args[0], first)?
                    && self.expr_derivative_is_zero(args[1], first)?;
                let independent_second = self.expr_derivative_is_zero(args[0], second)?
                    && self.expr_derivative_is_zero(args[1], second)?;
                Ok(self.expr_second_derivative_is_zero(args[0], first, second)?
                    && self.expr_second_derivative_is_zero(args[1], first, second)?
                    && (independent_first || independent_second))
            }
            "sqrt"
            | "exp"
            | "ln"
            | "log"
            | "log10"
            | "sin"
            | "cos"
            | "tan"
            | "sinh"
            | "cosh"
            | "tanh"
            | "asinh"
            | "acosh"
            | "atanh"
            | "expm1"
            | "ln1p"
            | "asin"
            | "acos"
            | "atan"
            | "limexp"
            | "__rspice_limited_exp"
            | "limit"
            | "ddt"
            | "transition"
                if !args.is_empty() =>
            {
                Ok(self.expr_second_derivative_is_zero(args[0], first, second)?
                    && (self.expr_derivative_is_zero(args[0], first)?
                        || self.expr_derivative_is_zero(args[0], second)?))
            }
            "pow" if args.len() == 2 => {
                if self.constant_number(args[1]).is_some() {
                    Ok(self.expr_second_derivative_is_zero(args[0], first, second)?
                        && (self.expr_derivative_is_zero(args[0], first)?
                            || self.expr_derivative_is_zero(args[0], second)?))
                } else {
                    Ok(self.expr_second_derivative_is_zero(args[0], first, second)?
                        && self.expr_second_derivative_is_zero(args[1], first, second)?
                        && self.expr_derivative_is_zero(args[0], first)?
                        && self.expr_derivative_is_zero(args[0], second)?
                        && self.expr_derivative_is_zero(args[1], first)?
                        && self.expr_derivative_is_zero(args[1], second)?)
                }
            }
            "min" | "max" if args.len() == 2 => Ok(self
                .expr_second_derivative_is_zero(args[0], first, second)?
                && self.expr_second_derivative_is_zero(args[1], first, second)?),
            "atan2" | "hypot" if args.len() == 2 => {
                // Both diagonal and mixed Hessian entries can be nonzero.
                // A missing dependence in one operand does not erase the
                // other operand's curvature, as a product-rule test would.
                let independent_first = self.expr_derivative_is_zero(args[0], first)?
                    && self.expr_derivative_is_zero(args[1], first)?;
                let independent_second = self.expr_derivative_is_zero(args[0], second)?
                    && self.expr_derivative_is_zero(args[1], second)?;
                Ok(self.expr_second_derivative_is_zero(args[0], first, second)?
                    && self.expr_second_derivative_is_zero(args[1], first, second)?
                    && (independent_first || independent_second))
            }
            "ddx" | "table_model" | "idtmod" | "laplace_zp" | "laplace_zd" | "laplace_np"
            | "laplace_nd" | "zi_zp" | "zi_zd" | "zi_np" | "zi_nd" => Ok(false),
            _ => Ok(false),
        }
    }

    fn analog_operator_derivative_is_zero(
        &self,
        op: &HirAnalogOperator,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<bool> {
        match op {
            HirAnalogOperator::Limit { .. }
                if wrt == CanonicalDerivativeAxis::LimiterCorrection =>
            {
                Ok(false)
            }
            HirAnalogOperator::Limit {
                proposed,
                type_metadata: None,
                ..
            } => self.expr_derivative_is_zero(*proposed, wrt),
            HirAnalogOperator::Limit {
                type_metadata: Some(_),
                ..
            } => Ok(false),
            HirAnalogOperator::LimiterArgument { argument } => Err(self.unsupported(format!(
                "named limiter implicit {} derivative escaped its limiter body",
                limiter_argument_name(*argument)
            ))),
        }
    }

    fn analog_operator_second_derivative_is_zero(
        &self,
        op: &HirAnalogOperator,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<bool> {
        match op {
            HirAnalogOperator::Limit {
                proposed,
                type_metadata: None,
                ..
            } => self.expr_second_derivative_is_zero(*proposed, first, second),
            HirAnalogOperator::Limit {
                type_metadata: Some(_),
                ..
            } => Ok(false),
            HirAnalogOperator::LimiterArgument { argument } => Err(self.unsupported(format!(
                "named limiter implicit {} second derivative escaped its limiter body",
                limiter_argument_name(*argument)
            ))),
        }
    }

    fn lower_identifier_derivative(
        &mut self,
        name: &str,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        match self.limits.identifier_slot(self.mir, name) {
            Some(NativeIdentifierSlot::Parameter(_)) => self.push(NativeOp::Const(0.0)),
            Some(NativeIdentifierSlot::Variable(_)) => {
                let shadow_name = format!("{name}{}", wrt.shadow_suffix());
                let Some(NativeIdentifierSlot::Variable(shadow_index)) =
                    self.limits.identifier_slot(self.mir, &shadow_name)
                else {
                    return self.push(NativeOp::Const(0.0));
                };
                validate_index(
                    self.model.clone(),
                    "canonical variable derivative shadow",
                    shadow_index,
                    self.limits.variable_count,
                )?;
                self.push(NativeOp::LoadVariable(shadow_index))
            }
            None => Err(self.unsupported(format!("ddx derivative of identifier {name}"))),
        }
    }

    fn lower_identifier_second_derivative(
        &mut self,
        name: &str,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        match self.limits.identifier_slot(self.mir, name) {
            Some(NativeIdentifierSlot::Parameter(_)) => self.push(NativeOp::Const(0.0)),
            Some(NativeIdentifierSlot::Variable(_)) => {
                let first_shadow = format!("{name}{}", first.shadow_suffix());
                let second_shadow = format!("{first_shadow}{}", second.shadow_suffix());
                let Some(NativeIdentifierSlot::Variable(shadow_index)) =
                    self.limits.identifier_slot(self.mir, &second_shadow)
                else {
                    return self.push(NativeOp::Const(0.0));
                };
                validate_index(
                    self.model.clone(),
                    "canonical variable second-derivative shadow",
                    shadow_index,
                    self.limits.variable_count,
                )?;
                self.push(NativeOp::LoadVariable(shadow_index))
            }
            None => Err(self.unsupported(format!("second derivative of identifier {name}"))),
        }
    }

    fn lower_physical_seed(&mut self, sign: f64) -> JitResult<()> {
        if sign != 0.
            && let Some(slot) = self.limits.cut_probe
        {
            self.push(NativeOp::LoadVariable(slot))?;
            self.append_unary(NativeOp::SubFromConst(1.))?;
            if let Some(low) = self.limits.cut_scale {
                self.push(NativeOp::LoadVariable(low))?;
                self.append_arithmetic("Add")?;
            }
            if sign < 0. {
                self.append_unary(NativeOp::Neg)?;
            }
            return Ok(());
        }
        self.push(NativeOp::Const(sign))
    }

    fn lower_branch_access_derivative(
        &mut self,
        access: &AccessKind,
        pos: &str,
        neg: Option<&str>,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        if is_flow_access(access) {
            let derivative = match wrt {
                CanonicalDerivativeAxis::Branch(runtime_branch) => {
                    if let Some(mapping) = self.resolve_current_branch_runtime_mapping(pos, neg)? {
                        if mapping.runtime_index == runtime_branch {
                            if mapping.inverted { -1.0 } else { 1.0 }
                        } else {
                            0.0
                        }
                    } else {
                        0.0
                    }
                }
                CanonicalDerivativeAxis::Node(_) | CanonicalDerivativeAxis::LimiterCorrection => {
                    0.0
                }
            };
            return self.lower_physical_seed(derivative);
        }
        let pos = self.branch_endpoint(pos)?;
        let neg = neg
            .map(|node| self.branch_endpoint(node))
            .transpose()?
            .flatten();
        let derivative = match wrt {
            CanonicalDerivativeAxis::Node(node) => branch_voltage_derivative(pos, neg, node),
            CanonicalDerivativeAxis::Branch(_) | CanonicalDerivativeAxis::LimiterCorrection => 0.0,
        };
        self.lower_physical_seed(derivative)
    }

    fn lower_named_branch_access_derivative(
        &mut self,
        access: &AccessKind,
        name: &str,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        if is_flow_access(access) {
            let derivative = match wrt {
                CanonicalDerivativeAxis::Branch(runtime_branch) => {
                    if let Some(branch_unknown) = self.named_branch_unknown(name) {
                        let mapping =
                            self.map_canonical_branch_unknown(usize::from(branch_unknown.id))?;
                        if mapping.runtime_index == runtime_branch {
                            if mapping.inverted { -1.0 } else { 1.0 }
                        } else {
                            0.0
                        }
                    } else {
                        0.0
                    }
                }
                CanonicalDerivativeAxis::Node(_) | CanonicalDerivativeAxis::LimiterCorrection => {
                    0.0
                }
            };
            return self.lower_physical_seed(derivative);
        }
        let branch = self
            .mir
            .branches
            .iter()
            .find(|branch| branch.name.as_str() == name)
            .ok_or_else(|| self.unsupported(format!("unknown branch access {name}")))?;
        let derivative = match wrt {
            CanonicalDerivativeAxis::Node(node) => {
                branch_voltage_derivative(branch.pos_node, branch.neg_node, node)
            }
            CanonicalDerivativeAxis::Branch(_) | CanonicalDerivativeAxis::LimiterCorrection => 0.0,
        };
        self.lower_physical_seed(derivative)
    }

    fn lower_unary_derivative(
        &mut self,
        op: &str,
        operand: ExprId,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        match op {
            "Pos" => self.lower_derivative(operand, wrt),
            "Neg" => {
                self.lower_derivative(operand, wrt)?;
                if lower_constant_neg(&mut self.ops) {
                    Ok(())
                } else {
                    self.append_unary(NativeOp::Neg)
                }
            }
            "Not" | "BitNot" | "ToInteger" | FROZEN_DERIVATIVE_UNARY => {
                self.push(NativeOp::Const(0.0))
            }
            _ => Err(self.unsupported(format!("ddx derivative of unary operator {op}"))),
        }
    }

    fn lower_unary_second_derivative(
        &mut self,
        op: &str,
        operand: ExprId,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        match op {
            "Pos" => self.lower_second_derivative(operand, first, second),
            "Neg" => {
                self.lower_second_derivative(operand, first, second)?;
                if lower_constant_neg(&mut self.ops) {
                    Ok(())
                } else {
                    self.append_unary(NativeOp::Neg)
                }
            }
            "Not" | "BitNot" | "ToInteger" | FROZEN_DERIVATIVE_UNARY => {
                self.push(NativeOp::Const(0.0))
            }
            _ => Err(self.unsupported(format!("second derivative of unary operator {op}"))),
        }
    }

    // Reuse expression IR when a first or second derivative requires
    // scaled products. Keep the short integer and half-power paths.
    fn scaled_algebra(&self, op: &str, left: ExprId, right: ExprId) -> bool {
        match op {
            "Pow" => self.constant_number(right).is_none_or(|b| {
                b > 2.0 || (b != 0.0 && b != 0.5 && crate::derivative_rules::power_uses_ratio(b))
            }),
            "Mul" => [(left, right), (right, left)]
                .into_iter()
                .any(|(id, operand)| {
                    let scale = match self.expression(id).map(|expr| &expr.kind) {
                        Ok(HirExprKind::Unary { op, operand }) if op == "Neg" => {
                            self.constant_number(*operand).map(|k| -k)
                        }
                        _ => self.constant_number(id),
                    };
                    let Some(k) = scale else {
                        return false;
                    };
                    self.expression(operand).is_ok_and(|expr| match &expr.kind {
                        HirExprKind::Binary { op, .. } if matches!(op.as_str(), "Add" | "Sub") => {
                            crate::derivative_rules::split_sum_scale(k).is_some()
                        }
                        HirExprKind::Binary { op, .. } if op == "Pow" => {
                            crate::derivative_rules::ScaledProduct::<ExprId>::applies(k)
                        }
                        HirExprKind::Call { name, .. }
                            if matches!(
                                name.as_str(),
                                "exp" | "expm1" | "sinh" | "cosh" | "pow"
                            ) =>
                        {
                            crate::derivative_rules::ScaledProduct::<ExprId>::applies(k)
                        }
                        _ => false,
                    })
                }),
            _ => false,
        }
    }

    fn cancelling_terms(
        &self,
        left: ExprId,
        right: ExprId,
        subtract: bool,
    ) -> Option<[(ExprId, f64); 3]> {
        let kind = |id| self.expression(id).ok().map(|e| &e.kind);
        crate::derivative_rules::cancelling_terms(
            left,
            right,
            subtract,
            |id| NativeLoweringLimits::arithmetic(kind(id)?),
            |a, b| NativeLoweringLimits::same_read(kind(a), kind(b)),
        )
    }

    fn lower_cancelling_terms(
        &mut self,
        terms: [(ExprId, f64); 3],
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        for (term, sign) in terms {
            self.lower_mixed_derivative(term, axes)?;
            self.push(NativeOp::Const(sign))?;
        }
        self.push(NativeOp::Const(1.0))?;
        self.append_sum_products_div(3)
    }

    fn lower_binary_derivative(
        &mut self,
        op: &str,
        left: ExprId,
        right: ExprId,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        match op {
            "Add" | "Sub" => {
                let left_zero = self.expr_derivative_is_zero(left, wrt)?;
                let right_zero = self.expr_derivative_is_zero(right, wrt)?;
                if left_zero && right_zero {
                    return self.push(NativeOp::Const(0.0));
                }
                if left_zero {
                    self.lower_derivative(right, wrt)?;
                    return if op == "Sub" {
                        self.append_unary(NativeOp::Neg)
                    } else {
                        Ok(())
                    };
                }
                if right_zero {
                    return self.lower_derivative(left, wrt);
                }
                if let Some(terms) = self.cancelling_terms(left, right, op == "Sub") {
                    return self.lower_cancelling_terms(terms, &[wrt]);
                }
                self.lower_derivative(left, wrt)?;
                self.lower_derivative(right, wrt)?;
                self.append_arithmetic(op)
            }
            "Mul" => {
                let left_zero = self.expr_derivative_is_zero(left, wrt)?;
                let right_zero = self.expr_derivative_is_zero(right, wrt)?;
                if left_zero && right_zero {
                    return self.push(NativeOp::Const(0.0));
                }
                if left_zero {
                    self.lower_derivative(right, wrt)?;
                    self.lower(left)?;
                    return self.append_arithmetic("Mul");
                }
                if right_zero {
                    self.lower_derivative(left, wrt)?;
                    self.lower(right)?;
                    return self.append_arithmetic("Mul");
                }
                self.lower_derivative(left, wrt)?;
                self.lower(right)?;
                self.lower_derivative(right, wrt)?;
                self.lower(left)?;
                self.push(NativeOp::Const(1.0))?;
                self.append_sum_products_div(2)
            }
            "Div" => {
                let left_zero = self.expr_derivative_is_zero(left, wrt)?;
                let right_zero = self.expr_derivative_is_zero(right, wrt)?;
                if left_zero && right_zero {
                    return self.push(NativeOp::Const(0.0));
                }
                if right_zero {
                    self.lower_derivative(left, wrt)?;
                    self.lower(right)?;
                    return self.append_arithmetic("Div");
                }
                // Keep the numerator exact: q*dr may overflow before the
                // subtraction or final division returns to the finite range.
                let terms = if left_zero { 1 } else { 2 };
                if !left_zero {
                    self.lower_derivative(left, wrt)?;
                    self.push(NativeOp::Const(1.0))?;
                }
                self.lower_quotient_term(left, right, |this| this.lower_derivative(right, wrt))?;
                self.lower(right)?;
                self.append_sum_products_div(terms)
            }
            "Pow" => self.lower_pow_derivative(left, right, wrt),
            "Mod" => {
                let left_zero = self.expr_derivative_is_zero(left, wrt)?;
                let right_zero = self.expr_derivative_is_zero(right, wrt)?;
                self.lower_mod_derivative(left, right, left_zero, right_zero, |this, id| {
                    this.lower_derivative(id, wrt)
                })
            }
            // `CheckedValue(primal, value)` validates the primal and returns
            // the value, so the quantity being differentiated is the value
            // alone and the check is an assertion about a number this node
            // never returns. Both other differentiators state exactly that:
            // the bytecode autodiff (`ir.rs`, `BinaryOp::CheckedValue => dr`)
            // and the canonical AD (`canonical_ir/ad.rs`,
            // `CfgBinaryOp::CheckedValue => d_right`).
            "CheckedValue" | "DiscreteValue" => self.lower_derivative(right, wrt),
            "IntAdd" | "IntSub" | "IntMul" | "IntDiv" | "IntMod" | "IntPow" | "Eq" | "Ne"
            | "Lt" | "Le" | "Gt" | "Ge" | "And" | "Or" | "BitAnd" | "BitOr" | "BitXor" | "Shl"
            | "Shr" => self.push(NativeOp::Const(0.0)),
            _ => Err(self.unsupported(format!("ddx derivative of binary operator {op}"))),
        }
    }

    fn lower_binary_second_derivative(
        &mut self,
        op: &str,
        left: ExprId,
        right: ExprId,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        match op {
            "Add" | "Sub" => {
                let left_zero = self.expr_second_derivative_is_zero(left, first, second)?;
                let right_zero = self.expr_second_derivative_is_zero(right, first, second)?;
                if left_zero && right_zero {
                    return self.push(NativeOp::Const(0.0));
                }
                if left_zero {
                    self.lower_second_derivative(right, first, second)?;
                    return if op == "Sub" {
                        self.append_unary(NativeOp::Neg)
                    } else {
                        Ok(())
                    };
                }
                if right_zero {
                    return self.lower_second_derivative(left, first, second);
                }
                if let Some(terms) = self.cancelling_terms(left, right, op == "Sub") {
                    return self.lower_cancelling_terms(terms, &[first, second]);
                }
                self.lower_second_derivative(left, first, second)?;
                self.lower_second_derivative(right, first, second)?;
                self.append_arithmetic(op)
            }
            "Mul" => {
                let left_ab_zero = self.expr_second_derivative_is_zero(left, first, second)?;
                let right_ab_zero = self.expr_second_derivative_is_zero(right, first, second)?;
                let left_a_zero = self.expr_derivative_is_zero(left, first)?;
                let left_b_zero = self.expr_derivative_is_zero(left, second)?;
                let right_a_zero = self.expr_derivative_is_zero(right, first)?;
                let right_b_zero = self.expr_derivative_is_zero(right, second)?;

                let mut terms = 0;
                if !left_ab_zero {
                    self.lower_second_derivative(left, first, second)?;
                    self.lower(right)?;
                    terms += 1;
                }
                if !(left_a_zero || right_b_zero) {
                    self.lower_derivative(left, first)?;
                    self.lower_derivative(right, second)?;
                    terms += 1;
                }
                if !(left_b_zero || right_a_zero) {
                    self.lower_derivative(left, second)?;
                    self.lower_derivative(right, first)?;
                    terms += 1;
                }
                if !right_ab_zero {
                    self.lower_second_derivative(right, first, second)?;
                    self.lower(left)?;
                    terms += 1;
                }
                match terms {
                    0 => self.push(NativeOp::Const(0.0)),
                    1 => self.append_arithmetic("Mul"),
                    _ => {
                        self.push(NativeOp::Const(1.0))?;
                        self.append_sum_products_div(terms)
                    }
                }
            }
            "Div" => self.lower_div_second_derivative(left, right, first, second),
            "Pow" => self.lower_pow_second_derivative(left, right, first, second),
            "Mod" => {
                let left_zero = self.expr_second_derivative_is_zero(left, first, second)?;
                let right_zero = self.expr_second_derivative_is_zero(right, first, second)?;
                self.lower_mod_derivative(left, right, left_zero, right_zero, |this, id| {
                    this.lower_second_derivative(id, first, second)
                })
            }
            "CheckedValue" | "DiscreteValue" => self.lower_second_derivative(right, first, second),
            "IntAdd" | "IntSub" | "IntMul" | "IntDiv" | "IntMod" | "IntPow" | "Eq" | "Ne"
            | "Lt" | "Le" | "Gt" | "Ge" | "And" | "Or" | "BitAnd" | "BitOr" | "BitXor" | "Shl"
            | "Shr" => self.push(NativeOp::Const(0.0)),
            _ => Err(self.unsupported(format!("second derivative of binary operator {op}"))),
        }
    }

    /// Every supported derivative order of a remainder holds trunc(left/right)
    /// constant. Omit it entirely when the divisor's derivative is zero.
    fn lower_mod_derivative(
        &mut self,
        left: ExprId,
        right: ExprId,
        left_zero: bool,
        right_zero: bool,
        derivative: impl Fn(&mut Self, ExprId) -> JitResult<()>,
    ) -> JitResult<()> {
        if right_zero {
            return if left_zero {
                self.push(NativeOp::Const(0.0))
            } else {
                derivative(self, left)
            };
        }
        if !left_zero {
            derivative(self, left)?;
        }
        derivative(self, right)?;
        self.lower(left)?;
        self.lower(right)?;
        self.pop_binary("remainder quotient")?;
        self.append_binary_math_op(BinaryMathOp::RemainderQuotient)?;
        self.append_arithmetic("Mul")?;
        if left_zero {
            self.append_unary(NativeOp::Neg)
        } else {
            self.append_arithmetic("Sub")
        }
    }

    fn lower_div_second_derivative(
        &mut self,
        left: ExprId,
        right: ExprId,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let left_ab_zero = self.expr_second_derivative_is_zero(left, first, second)?;
        let right_ab_zero = self.expr_second_derivative_is_zero(right, first, second)?;
        let left_a_zero = self.expr_derivative_is_zero(left, first)?;
        let left_b_zero = self.expr_derivative_is_zero(left, second)?;
        let right_a_zero = self.expr_derivative_is_zero(right, first)?;
        let right_b_zero = self.expr_derivative_is_zero(right, second)?;

        // From l=q*r: q_ab=(l_ab-q*r_ab-q_a*r_b-q_b*r_a)/r.
        // Accumulate every product before rounding the final quotient.
        let mut terms = 0;
        if !left_ab_zero {
            self.lower_second_derivative(left, first, second)?;
            self.push(NativeOp::Const(1.0))?;
            terms += 1;
        }
        if !right_ab_zero {
            self.lower_quotient_term(left, right, |this| {
                this.lower_second_derivative(right, first, second)
            })?;
            terms += 1;
        }
        for (quotient_axis, denominator_axis, zero) in [
            (first, second, right_b_zero || (left_a_zero && right_a_zero)),
            (second, first, right_a_zero || (left_b_zero && right_b_zero)),
        ] {
            if zero {
                continue;
            }
            self.lower_binary_derivative("Div", left, right, quotient_axis)?;
            self.append_unary(NativeOp::Neg)?;
            self.lower_derivative(right, denominator_axis)?;
            terms += 1;
        }
        if terms == 0 {
            self.push(NativeOp::Const(0.0))
        } else {
            self.lower(right)?;
            self.append_sum_products_div(terms)
        }
    }

    fn append_sum_products_div(&mut self, terms: usize) -> JitResult<()> {
        for _ in 0..2 * terms {
            self.pop_binary("sum-products quotient")?;
        }
        self.ops.push(NativeOp::SumProductsDiv(terms));
        Ok(())
    }

    /// Keep the distinct zero-domain rules for pow and sqrt. Apply the
    /// same scaled ratios on both paths. The second derivative is
    /// x12/(2 sqrt(x)) - (x1/(2 sqrt(x)))*(x2/(2 x)), avoiding x^(-3/2)
    /// and a product of two possibly enormous tangents.
    fn lower_root_derivative(
        &mut self,
        x: ExprId,
        exponent: Option<ExprId>,
        first: CanonicalDerivativeAxis,
        second: Option<CanonicalDerivativeAxis>,
    ) -> JitResult<()> {
        let base = |this: &mut Self| match exponent {
            Some(half) => this.lower_power_rule_base(x, half, 1.0),
            None => this.lower_factor_input(x),
        };
        let root_ratio = |this: &mut Self| {
            base(this)?;
            this.append_unary(NativeOp::Sqrt)?;
            this.push(NativeOp::Const(2.0))?;
            this.append_arithmetic("Mul")?;
            this.append_arithmetic("Div")
        };
        if let Some(axis) = second {
            self.lower_second_derivative(x, first, axis)?;
            root_ratio(self)?;
        }
        self.lower_derivative(x, first)?;
        root_ratio(self)?;
        if let Some(axis) = second {
            self.lower_derivative(x, axis)?;
            base(self)?;
            self.append_arithmetic("Div")?;
            self.push(NativeOp::Const(0.5))?;
            self.append_arithmetic("Mul")?;
            self.append_arithmetic("Mul")?;
            self.append_arithmetic("Sub")?;
        }
        Ok(())
    }

    // For a runtime exponent keep u^b below one, then divide by u
    // after multiplying the incoming tangent. Do not form the exponent
    // term at all when a parameter is independent of the requested axis.
    fn lower_reduced_exponent(&mut self, right: ExprId) -> JitResult<()> {
        self.lower(right)?;
        self.lower(right)?;
        self.push(NativeOp::Const(1.0))?;
        self.append_compare("Ge")?;
        self.append_arithmetic("Sub")
    }

    fn apply_runtime_power_divisor(
        &mut self,
        left: ExprId,
        right: ExprId,
        order: f64,
    ) -> JitResult<()> {
        self.lower(right)?;
        self.push(NativeOp::Const(1.0))?;
        self.append_compare("Lt")?;
        self.lower_power_rule_base(left, right, order)?;
        self.push(NativeOp::Const(1.0))?;
        self.append_ifelse()?;
        self.append_sum_products_div(1)
    }

    fn lower_pow_derivative(
        &mut self,
        left: ExprId,
        right: ExprId,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        if let Some(exponent) = self.constant_number(right) {
            if exponent == 0.0 {
                return self.push(NativeOp::Const(0.0));
            }
            if exponent == 0.5 {
                return self.lower_root_derivative(left, Some(right), wrt, None);
            }
            self.push(NativeOp::Const(exponent))?;
            self.lower_power_rule_base(left, right, 1.0)?;
            self.push(NativeOp::Const(exponent - 1.0))?;
            self.append_binary_math("Pow")?;
            self.append_arithmetic("Mul")?;
            self.lower_derivative(left, wrt)?;
            return self.append_arithmetic("Mul");
        }

        let left_zero = self.expr_derivative_is_zero(left, wrt)?;
        let right_zero = self.expr_derivative_is_zero(right, wrt)?;
        if left_zero && right_zero {
            return self.push(NativeOp::Const(0.0));
        }

        let mut emitted = false;
        // d(a^b)/da * da = b * a^(b-1) * da
        if !left_zero {
            self.lower(right)?;
            self.lower_power_rule_base(left, right, 1.0)?;
            self.lower_reduced_exponent(right)?;
            self.append_binary_math("Pow")?;
            self.append_arithmetic("Mul")?;
            self.lower_derivative(left, wrt)?;
            self.apply_runtime_power_divisor(left, right, 1.0)?;
            emitted = true;
        }

        // d(a^b)/db * db = a^b * ln(a) * db
        if !right_zero {
            self.lower(left)?;
            self.lower(right)?;
            self.append_binary_math("Pow")?;
            self.lower_power_rule_guarded_log(left)?;
            self.append_arithmetic("Mul")?;
            self.lower_derivative(right, wrt)?;
            self.append_arithmetic("Mul")?;
            if emitted {
                self.append_arithmetic("Add")?;
            }
        }
        Ok(())
    }

    /// Select the base *before* evaluating a^(b-order). Exactly zero
    /// needs the finite fractional-power convention only for b<order.
    /// At a vanishing prefactor choose one, avoiding 0*infinity. Keep the
    /// ordinary literal case free of comparisons.
    fn lower_power_rule_base(
        &mut self,
        base: ExprId,
        exponent: ExprId,
        order: f64,
    ) -> JitResult<()> {
        let literal = self.constant_number(exponent);
        if literal.is_some_and(|value| value >= order) {
            return self.lower(base);
        }
        self.lower(base)?;
        self.push(NativeOp::Const(0.0))?;
        self.append_compare("Eq")?;
        if let Some(value) = literal {
            self.push(NativeOp::Const(if value > order - 1.0 {
                f64::MIN_POSITIVE
            } else {
                1.0
            }))?;
        } else {
            self.lower(exponent)?;
            self.push(NativeOp::Const(order))?;
            self.append_compare("Lt")?;
            self.lower(exponent)?;
            self.push(NativeOp::Const(order - 1.0))?;
            self.append_compare("Gt")?;
            self.push(NativeOp::Const(f64::MIN_POSITIVE))?;
            self.push(NativeOp::Const(1.0))?;
            self.append_ifelse()?;
            self.push(NativeOp::Const(0.0))?;
            self.append_ifelse()?;
        }
        self.lower(base)?;
        self.append_ifelse()
    }

    /// Select ln(1) outside the exponent derivative's real domain.
    fn lower_power_rule_guarded_log(&mut self, base: ExprId) -> JitResult<()> {
        self.lower(base)?;
        self.push(NativeOp::Const(0.0))?;
        self.append_compare("Gt")?;
        self.lower(base)?;
        self.push(NativeOp::Const(1.0))?;
        self.append_ifelse()?;
        self.append_unary(NativeOp::UnaryMath(UnaryMathOp::Log))
    }

    /// The base curvature is b*(b-1)*u^(b-2)*u1*u2. For runtime b<1,
    /// retain u^b and apply each tangent as a scaled product divided by u.
    fn lower_base_curvature(
        &mut self,
        left: ExprId,
        right: ExprId,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let literal = self.constant_number(right);
        self.lower_power_rule_base(left, right, 2.0)?;
        if let Some(b) = literal {
            self.push(NativeOp::Const(if b > 0.0 && b < 1.0 {
                b - 1.0
            } else {
                b - 2.0
            }))?;
            self.append_binary_math("Pow")?;
            self.push(NativeOp::Const(b * (b - 1.0)))?;
        } else {
            // At b=0 and b=1 the coefficient vanishes. At both
            // endpoints the exponent below is zero, avoiding 0*infinity.
            self.lower_reduced_exponent(right)?;
            self.lower(right)?;
            self.push(NativeOp::Const(1.0))?;
            self.append_compare("Gt")?;
            self.append_arithmetic("Sub")?;
            self.append_binary_math("Pow")?;
            self.lower(right)?;
            self.lower(right)?;
            self.push(NativeOp::Const(1.0))?;
            self.append_arithmetic("Sub")?;
            self.append_arithmetic("Mul")?;
        }
        self.append_arithmetic("Mul")?;
        self.lower_derivative(left, first)?;
        if literal.is_none() {
            self.apply_runtime_power_divisor(left, right, 2.0)?;
            self.lower_derivative(left, second)?;
            return self.apply_runtime_power_divisor(left, right, 2.0);
        }
        self.append_arithmetic("Mul")?;
        self.lower_derivative(left, second)?;
        if literal.is_some_and(|b| b > 0.0 && b < 1.0) {
            self.lower_power_rule_base(left, right, 2.0)?;
            self.append_sum_products_div(1)
        } else {
            self.append_arithmetic("Mul")
        }
    }

    fn lower_pow_second_derivative(
        &mut self,
        left: ExprId,
        right: ExprId,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let Some(exponent) = self.constant_number(right) else {
            return self.lower_variable_pow_second_derivative(left, right, first, second);
        };
        if exponent == 0.5 {
            return self.lower_root_derivative(left, Some(right), first, Some(second));
        }
        if exponent.to_bits() == 0.0_f64.to_bits() {
            return self.push(NativeOp::Const(0.0));
        }

        let left_a_zero = self.expr_derivative_is_zero(left, first)?;
        let left_b_zero = self.expr_derivative_is_zero(left, second)?;
        let left_ab_zero = self.expr_second_derivative_is_zero(left, first, second)?;
        let mut emitted = false;

        let first_coefficient = exponent * (exponent - 1.0);
        if first_coefficient.to_bits() != 0.0_f64.to_bits() && !(left_a_zero || left_b_zero) {
            self.lower_base_curvature(left, right, first, second)?;
            emitted = true;
        }

        if !left_ab_zero {
            self.lower_second_derivative(left, first, second)?;
            self.push(NativeOp::Const(exponent))?;
            // The first-order rule's own factor, guarded the way it guards it.
            self.lower_power_rule_base(left, right, 1.0)?;
            self.push(NativeOp::Const(exponent - 1.0))?;
            self.append_binary_math("Pow")?;
            self.append_arithmetic("Mul")?;
            self.append_arithmetic("Mul")?;
            if emitted {
                self.append_arithmetic("Add")?;
            }
            emitted = true;
        }

        if emitted {
            Ok(())
        } else {
            self.push(NativeOp::Const(0.0))
        }
    }

    fn lower_variable_pow_second_derivative(
        &mut self,
        left: ExprId,
        right: ExprId,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let left_a_zero = self.expr_derivative_is_zero(left, first)?;
        let left_b_zero = self.expr_derivative_is_zero(left, second)?;
        let left_ab_zero = self.expr_second_derivative_is_zero(left, first, second)?;
        let right_a_zero = self.expr_derivative_is_zero(right, first)?;
        let right_b_zero = self.expr_derivative_is_zero(right, second)?;
        let right_ab_zero = self.expr_second_derivative_is_zero(right, first, second)?;

        // The common compact-model case is a runtime parameter exponent:
        // dynamic in value, but independent of every Newton axis. Keep the
        // literal-exponent formula and substitute the runtime exponent.
        if right_a_zero && right_b_zero && right_ab_zero {
            let mut emitted = false;
            if !(left_a_zero || left_b_zero) {
                self.lower_base_curvature(left, right, first, second)?;
                emitted = true;
            }
            if !left_ab_zero {
                self.lower_second_derivative(left, first, second)?;
                self.lower(right)?;
                self.lower_power_rule_base(left, right, 1.0)?;
                self.lower_reduced_exponent(right)?;
                self.append_binary_math("Pow")?;
                self.append_arithmetic("Mul")?;
                self.apply_runtime_power_divisor(left, right, 1.0)?;
                if emitted {
                    self.append_arithmetic("Add")?;
                }
                emitted = true;
            }
            return if emitted {
                Ok(())
            } else {
                self.push(NativeOp::Const(0.0))
            };
        }

        // `a^b · (q_a·q_b + q_ab)` with `q_x = b_x·ln(a) + b·a_x/a` is the
        // textbook form, and it cannot be evaluated at a zero base: the
        // quotient is `∞` wherever `a_x ≠ 0`, `a^b` is `0`, and the product is
        // NaN. Nudging the *divisor* off zero does not rescue it either —
        // `b·a_x/MIN_POSITIVE` is `4.5e307`, so `q_a·q_b` overflows to `∞`
        // before the `a^b` factor can bring it back down.
        //
        // So multiply the `a^b` through *before* forming any product. Every
        // quotient becomes a power of the base, which is what the guard can
        // hold, exactly as the first-order rule and the two arms above carry
        // theirs:
        //
        //     a^b·ln²(a)·b_x·b_y                          (i)
        //   + a^(b−1)·(b·ln(a) + 1)·(b_x·a_y + b_y·a_x)   (ii)
        //   + a^(b−2)·b·(b−1)·a_x·a_y                     (iii)
        //   + a^b·ln(a)·b_xy                              (iv)
        //   + a^(b−1)·b·a_xy                              (v)
        //
        // These are the same nine products the quotient form had, regrouped:
        // (iii) merges `q_a·q_b`'s `b²·a_x·a_y` with `q_ab`'s `−b·a_x·a_y`,
        // which is the `b(b−1)` cross term the constant-exponent rule emits;
        // (ii) merges `q_a·q_b`'s logarithmic cross terms with `q_ab`'s bare
        // ones. The five conditions below are the same union the two
        // `q_*_nonzero` predicates formed, so nothing new is emitted and
        // nothing that was is dropped — including the all-zero case, which
        // falls through to the `Const(0.0)` at the end.
        //
        // The exponent is never a literal here — `lower_pow_second_derivative`
        // would have taken the constant arm if it were — so every base factor
        // takes [`Self::lower_power_rule_base`] unconditionally, and every
        // logarithm the guarded form the first-order exponent term uses.
        let cross_first = !(right_a_zero || left_b_zero);
        let cross_second = !(right_b_zero || left_a_zero);
        let mut emitted = false;

        // (i) a^b·ln(a)·ln(a)·b_x·b_y
        if !(right_a_zero || right_b_zero) {
            self.lower(left)?;
            self.lower(right)?;
            self.append_binary_math("Pow")?;
            self.lower_power_rule_guarded_log(left)?;
            self.append_arithmetic("Mul")?;
            self.lower_power_rule_guarded_log(left)?;
            self.append_arithmetic("Mul")?;
            self.lower_derivative(right, first)?;
            self.append_arithmetic("Mul")?;
            self.lower_derivative(right, second)?;
            self.append_arithmetic("Mul")?;
            emitted = true;
        }

        // (ii) a^(b−1)·(b·ln(a) + 1)·(b_x·a_y + b_y·a_x)
        if cross_first || cross_second {
            self.lower_power_rule_base(left, right, 1.0)?;
            self.lower(right)?;
            self.push(NativeOp::Const(1.0))?;
            self.append_arithmetic("Sub")?;
            self.append_binary_math("Pow")?;
            self.lower(right)?;
            self.lower_power_rule_guarded_log(left)?;
            self.append_arithmetic("Mul")?;
            self.push(NativeOp::Const(1.0))?;
            self.append_arithmetic("Add")?;
            self.append_arithmetic("Mul")?;
            let mut cross_emitted = false;
            if cross_first {
                self.lower_derivative(right, first)?;
                self.lower_derivative(left, second)?;
                self.append_arithmetic("Mul")?;
                cross_emitted = true;
            }
            if cross_second {
                self.lower_derivative(right, second)?;
                self.lower_derivative(left, first)?;
                self.append_arithmetic("Mul")?;
                if cross_emitted {
                    self.append_arithmetic("Add")?;
                }
            }
            self.append_arithmetic("Mul")?;
            if emitted {
                self.append_arithmetic("Add")?;
            }
            emitted = true;
        }

        // (iii) a^(b−2)·b·(b−1)·a_x·a_y
        if !(left_a_zero || left_b_zero) {
            self.lower_base_curvature(left, right, first, second)?;
            if emitted {
                self.append_arithmetic("Add")?;
            }
            emitted = true;
        }

        // (iv) a^b·ln(a)·b_xy
        if !right_ab_zero {
            self.lower(left)?;
            self.lower(right)?;
            self.append_binary_math("Pow")?;
            self.lower_power_rule_guarded_log(left)?;
            self.append_arithmetic("Mul")?;
            self.lower_second_derivative(right, first, second)?;
            self.append_arithmetic("Mul")?;
            if emitted {
                self.append_arithmetic("Add")?;
            }
            emitted = true;
        }

        // (v) a^(b−1)·b·a_xy
        if !left_ab_zero {
            self.lower_power_rule_base(left, right, 1.0)?;
            self.lower(right)?;
            self.push(NativeOp::Const(1.0))?;
            self.append_arithmetic("Sub")?;
            self.append_binary_math("Pow")?;
            self.lower(right)?;
            self.append_arithmetic("Mul")?;
            self.lower_second_derivative(left, first, second)?;
            self.append_arithmetic("Mul")?;
            if emitted {
                self.append_arithmetic("Add")?;
            }
            emitted = true;
        }

        if emitted {
            Ok(())
        } else {
            self.push(NativeOp::Const(0.0))
        }
    }

    fn flat_path(&self, id: ExprId, axis: CanonicalDerivativeAxis) -> JitResult<Flat<ExprId>> {
        let mut budget = crate::derivative_rules::PROOF_BUDGET;
        self.visit_flat_path(id, Some(axis), &mut budget)
    }

    fn stable_selector(&self, id: ExprId, budget: &mut usize) -> JitResult<bool> {
        if *budget == 0 {
            return Ok(false);
        }
        *budget -= 1;
        let mut stable = |id| self.stable_selector(id, budget);
        Ok(match &self.expression(id)?.kind {
            HirExprKind::Number { .. } => true,
            HirExprKind::BranchAccess { kind, .. } => !is_flow_access(kind),
            HirExprKind::Identifier { name } => {
                guard_snapshot(name)
                    || matches!(
                        self.limits.identifier_slot(self.mir, name),
                        Some(NativeIdentifierSlot::Parameter(_))
                    )
            }
            HirExprKind::Binary { left, right, .. } => stable(*left)? && stable(*right)?,
            HirExprKind::Unary { operand, .. } => stable(*operand)?,
            HirExprKind::Call { name, args }
                if crate::ir::IrFunction::from_call_name(name).is_some() =>
            {
                match args.as_slice() {
                    [a] => stable(*a)?,
                    [a, b] => stable(*a)? && stable(*b)?,
                    _ => false,
                }
            }
            HirExprKind::Conditional {
                condition,
                then_expr,
                else_expr,
            } => stable(*condition)? && stable(*then_expr)? && stable(*else_expr)?,
            _ => false,
        })
    }

    fn guard_expr(&self, id: ExprId) -> Option<GuardExpr<ExprId>> {
        NativeLoweringLimits::guard_expr(&self.expression(id).ok()?.kind, |v| v)
    }

    fn guard_chain(
        &self,
        g: Guard<ExprId>,
        yes: Condition<ExprId>,
        no: Condition<ExprId>,
    ) -> Option<Flat<ExprId>> {
        g.chain(yes, no, |id| self.guard_expr(id), |id| self.guard_leaf(id))
    }

    fn guard_leaf(&self, id: ExprId) -> bool {
        let Ok(expr) = self.expression(id) else {
            return false;
        };
        match &expr.kind {
            HirExprKind::Number { .. } => true,
            HirExprKind::BranchAccess { kind, .. } => !is_flow_access(kind),
            HirExprKind::Identifier { name } => matches!(
                self.limits.identifier_slot(self.mir, name),
                Some(NativeIdentifierSlot::Parameter(_))
            ),
            _ => false,
        }
    }

    fn visit_flat_path(
        &self,
        id: ExprId,
        axis: Option<CanonicalDerivativeAxis>,
        budget: &mut usize,
    ) -> JitResult<Flat<ExprId>> {
        if *budget == 0 {
            return Ok(Flat::Never);
        }
        *budget -= 1;
        let mut visit = |id| self.visit_flat_path(id, axis, budget);
        match &self.expression(id)?.kind {
            HirExprKind::Call { name, args }
                if matches!(name.as_str(), "min" | "max") && args.len() == 2 =>
            {
                let [l, r] = [args[0], args[1]];
                Ok(Flat::extreme(
                    if name == "min" {
                        Relation::Less
                    } else {
                        Relation::Greater
                    },
                    l,
                    r,
                    visit(l)?,
                    visit(r)?,
                ))
            }
            HirExprKind::Call { name, args }
                if crate::ir::IrFunction::from_call_name(name).is_some() =>
            {
                match args.as_slice() {
                    [a] => visit(*a),
                    [a, b] => Ok(visit(*a)?.both(visit(*b)?)),
                    _ => Ok(Flat::Never),
                }
            }
            HirExprKind::Conditional {
                condition,
                then_expr,
                else_expr,
            } => match Guard::boolean(*condition, |id| self.guard_expr(id)) {
                Some(g) => match self.guard_chain(
                    g,
                    Condition::Test(*then_expr),
                    Condition::Test(*else_expr),
                ) {
                    Some(flat) => Ok(flat),
                    None => Ok(Flat::branch(g, visit(*then_expr)?, visit(*else_expr)?)),
                },
                None => Ok(Flat::selected(
                    *condition,
                    visit(*condition)?,
                    visit(*then_expr)?,
                    visit(*else_expr)?,
                )),
            },
            HirExprKind::Binary { op, left, right } if matches!(op.as_str(), "And" | "Or") => {
                Ok(visit(*left)?.both(visit(*right)?))
            }
            HirExprKind::Binary { op, left, right } if op == "Mul" => {
                Flat::try_product(*left, *right, axis, |id, dir| {
                    self.visit_flat_path(id, dir, budget)
                })
            }
            HirExprKind::Binary { op, left, right }
                if matches!(op.as_str(), "Lt" | "Le" | "Gt" | "Ge" | "Eq" | "Ne") =>
            {
                Ok(Flat::Unequal(*left, *right))
            }
            HirExprKind::Binary { op, left, right } if op == "Sub" => {
                let sum = match &self.expression(*left)?.kind {
                    HirExprKind::Binary { op, left, right } if op == "Add" => Some((*left, *right)),
                    _ => None,
                };
                let kind = |id| self.expression(id).ok().map(|e| &e.kind);
                let same = |a, b| NativeLoweringLimits::same_read(kind(a), kind(b));
                Flat::difference(*left, *right, sum, same, visit)
            }
            HirExprKind::Binary { op, left, right }
                if matches!(op.as_str(), "Add" | "Div" | "Pow" | "Mod") =>
            {
                let l = visit(*left)?;
                if matches!(l, Flat::Never) {
                    return Ok(Flat::Never);
                }
                Ok(l.both(visit(*right)?))
            }
            HirExprKind::Unary { op, operand } if matches!(op.as_str(), "Not" | "Neg" | "Pos") => {
                visit(*operand)
            }
            HirExprKind::Number { .. } => Ok(Flat::Always),
            HirExprKind::Identifier { name }
                if matches!(
                    self.limits.identifier_slot(self.mir, name),
                    Some(NativeIdentifierSlot::Parameter(_))
                ) =>
            {
                Ok(Flat::Always)
            }
            HirExprKind::Identifier { .. }
            | HirExprKind::BranchAccess { .. }
            | HirExprKind::NamedBranchAccess { .. }
                if let Some(axis) = axis
                    && !matches!(&self.expression(id)?.kind, HirExprKind::Identifier { name } if guard_snapshot(name))
                    && self.expr_derivative_is_zero(id, axis)? =>
            {
                Ok(Flat::Always)
            }
            HirExprKind::Identifier { name } => {
                let Some(NativeIdentifierSlot::Variable(slot)) =
                    self.limits.identifier_slot(self.mir, name)
                else {
                    return Ok(Flat::Never);
                };
                self.selection_path(slot, axis, budget)
            }
            HirExprKind::ArrayAccess {
                array,
                index,
                packed: None,
                discrete_validity: None,
            } => {
                let Some((base, len, lower)) = self.resolve_array_variable_range(array)? else {
                    return Ok(Flat::Never);
                };
                let mut id = *index;
                if let HirExprKind::Identifier { name } = &self.expression(id)?.kind
                    && let Some(NativeIdentifierSlot::Variable(slot)) =
                        self.limits.identifier_slot(self.mir, name)
                    && let Some(Selection::Value(value)) =
                        self.limits.selections.and_then(|s| s.get(&slot))
                    && matches!(self.expression(*value)?.kind, HirExprKind::Number { .. })
                {
                    id = *value;
                }
                match &self.expression(id)?.kind {
                    HirExprKind::Number { value, .. } => {
                        if let Ok(slot) = checked_array_slot(*value, base, len, lower) {
                            return self.selection_path(slot, axis, budget);
                        }
                    }
                    _ if len <= *budget => {
                        let stable = self.visit_flat_path(id, None, budget)?;
                        if matches!(stable, Flat::Never) || len > *budget {
                            return Ok(Flat::Never);
                        }
                        let mut flat = Flat::Never;
                        *budget -= len;
                        for offset in 0..len {
                            let member = Member {
                                index: id,
                                lower,
                                len: len as u32,
                                offset: offset as u32,
                            };
                            flat = Flat::indexed(
                                member,
                                self.selection_path(base + offset, axis, budget)?,
                                flat,
                            );
                        }
                        return Ok(stable.both(flat));
                    }
                    _ => {}
                }
                Ok(Flat::Never)
            }
            _ => Ok(Flat::Never),
        }
    }

    fn selection_path(
        &self,
        slot: usize,
        axis: Option<CanonicalDerivativeAxis>,
        budget: &mut usize,
    ) -> JitResult<Flat<ExprId>> {
        let Some(&selected) = self.limits.selections.and_then(|s| s.get(&slot)) else {
            return Ok(Flat::Never);
        };
        selected.try_path(
            axis,
            budget,
            |g, y, n| self.guard_chain(g, y, n),
            |id| self.guard_leaf(id),
            |id, budget| self.stable_selector(id, budget),
            |id, axis, budget| self.visit_flat_path(id, axis, budget),
        )
    }

    fn lower_flat_predicate(&mut self, flat: &Flat<ExprId>) -> JitResult<()> {
        match flat {
            Flat::Zero(input) => {
                self.lower(*input)?;
                self.append_unary(NativeOp::Logical(LogicalOp::Not))
            }
            Flat::Less(a, b) => {
                self.lower(*a)?;
                self.lower(*b)?;
                self.append_compare("Lt")
            }
            Flat::Unequal(a, b) => {
                self.lower(*a)?;
                self.lower(*b)?;
                self.append_compare("Ne")
            }
            Flat::Both(a, b) => {
                self.lower_flat_predicate(a)?;
                self.lower_flat_predicate(b)?;
                self.append_arithmetic("Mul")
            }
            Flat::Always => self.push(NativeOp::Const(1.0)),
            Flat::Never => self.push(NativeOp::Const(0.0)),
            Flat::Either(a, b) => {
                self.lower_flat_predicate(a)?;
                self.lower_flat_predicate(b)?;
                self.append_arithmetic("Add")
            }
            Flat::Indexed(member, yes, no) => {
                self.lower(member.index)?;
                self.append_unary(NativeOp::CheckedArrayIndex {
                    lower: member.lower,
                    len: member.len as usize,
                })?;
                self.push(NativeOp::Const(f64::from(member.offset)))?;
                self.append_compare("Eq")?;
                self.lower_flat_predicate(yes)?;
                self.lower_flat_predicate(no)?;
                self.append_ifelse()
            }
            Flat::Predicate(id) => self.lower(*id),
            Flat::Select(condition, yes, no) => {
                self.lower_flat_predicate(condition)?;
                self.lower_flat_predicate(yes)?;
                self.lower_flat_predicate(no)?;
                self.append_ifelse()
            }
        }
    }

    /// Protect the argument before evaluating a potentially singular
    /// factor. Wasm select evaluates both operands, so selecting a zero
    /// *after* the division would still materialize the singularity.
    fn factor_guard(
        &self,
        name: &str,
        args: &[ExprId],
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<Option<FactorGuard>> {
        let Some(safe) = FactorGuard::safe_value(name) else {
            return Ok(None);
        };
        let mut conditions = Vec::new();
        for &axis in axes {
            // A mixed partial is zero if either direction is locally absent.
            let flat = match args {
                [arg] => self.flat_path(*arg, axis)?,
                [a, b] => self.flat_path(*a, axis)?.both(self.flat_path(*b, axis)?),
                _ => Flat::Never,
            };
            if !matches!(flat, Flat::Never) {
                conditions.push(flat);
            }
        }
        Ok((!conditions.is_empty()).then(|| FactorGuard {
            arg: args[0],
            safe,
            conditions,
        }))
    }

    fn lower_factor_input(&mut self, id: ExprId) -> JitResult<()> {
        if self
            .factor_guard
            .as_ref()
            .is_none_or(|guard| guard.arg != id)
        {
            return self.lower(id);
        }
        let guard = self.factor_guard.take().unwrap();
        self.lower_guarded_input(&guard)?;
        self.factor_guard = Some(guard);
        Ok(())
    }

    fn lower_guarded_input(&mut self, guard: &FactorGuard) -> JitResult<()> {
        for condition in &guard.conditions {
            self.lower_flat_predicate(condition)?;
            self.push(NativeOp::Const(guard.safe))?;
        }
        self.lower(guard.arg)?;
        for _ in &guard.conditions {
            self.append_ifelse()?;
        }
        Ok(())
    }

    fn lower_call_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let normalized = normalize_intrinsic_name(name);
        let guard = self.factor_guard(&normalized, args, &[wrt])?;
        let previous = std::mem::replace(&mut self.factor_guard, guard);
        match normalized.as_str() {
            query if electrically_independent_query(query) => self.push(NativeOp::Const(0.0)),
            "vt" | "thermal_vt" => self.lower_thermal_voltage_intrinsic(
                name,
                args,
                NativeOp::Const(0.0),
                |this, temperature| this.lower_derivative(temperature, wrt),
            ),
            "ddx" => {
                let [expr, probe] = args else {
                    return Err(self.unsupported(format!(
                        "analog operator ddx expects two operands, found {}",
                        args.len()
                    )));
                };
                self.lower_ddx_projection_mixed(*expr, *probe, &[wrt])
            }
            "ddt" => self.lower_ddt_derivative(expr_id, name, args, &[wrt]),
            "idt" | "idtmod" => self.lower_idt_derivative(expr_id, name, args, &[wrt]),
            "slew" => {
                let (expr, max_rise, max_fall) = match args {
                    [expr] => (*expr, None, None),
                    [expr, max_rise] => (*expr, Some(*max_rise), None),
                    [expr, max_rise, max_fall] => (*expr, Some(*max_rise), Some(*max_fall)),
                    _ => {
                        return Err(self.unsupported(format!(
                            "analog operator slew expects one to three operands, found {}",
                            args.len()
                        )));
                    }
                };
                self.lower_slew_derivative_operator(expr_id, expr, max_rise, max_fall, &[wrt])
            }
            "transition" => self.lower_transition_operator(expr_id, args, Some(&[wrt])),
            "absdelay" => self.lower_absdelay_call_derivative(expr_id, name, args, &[wrt]),
            "laplace_zp" | "laplace_zd" | "laplace_np" | "laplace_nd" => {
                self.lower_laplace_call_derivative(expr_id, name, args, wrt)
            }
            "zi_zp" | "zi_zd" | "zi_np" | "zi_nd" => {
                self.lower_zi_call_derivative(expr_id, name, args, &[wrt])
            }
            "limit" => self.lower_limit_derivative(expr_id, name, args, wrt),
            "table_model" => self.lower_table_model_derivative(expr_id, name, args, &[wrt]),
            "abs" | "fabs" => {
                self.require_intrinsic_arity(name, args, 1)?;
                self.lower(args[0])?;
                self.push(NativeOp::Const(0.0))?;
                self.append_compare("Gt")?;
                self.push(NativeOp::Const(1.0))?;
                self.push(NativeOp::Const(-1.0))?;
                self.append_ifelse()?;
                self.lower_derivative(args[0], wrt)?;
                self.append_arithmetic("Mul")
            }
            "sqrt" => {
                self.require_intrinsic_arity(name, args, 1)?;
                self.lower_root_derivative(args[0], None, wrt, None)
            }
            "exp" | "expm1" => self.lower_algebra_derivative(expr_id, &[wrt]),
            // LRM 2.4 section 4.3.2: `ln` is natural, `log` decimal.
            "ln" | "ln1p" => {
                self.require_intrinsic_arity(name, args, 1)?;
                self.lower_derivative(args[0], wrt)?;
                self.lower(args[0])?;
                if normalized == "ln1p" {
                    self.push(NativeOp::Const(1.0))?;
                    self.append_arithmetic("Add")?;
                }
                self.append_arithmetic("Div")
            }
            "log" | "log10" => self.lower_log10_derivative(name, args, wrt),
            "sin" => {
                self.require_intrinsic_arity(name, args, 1)?;
                self.lower(args[0])?;
                self.append_unary(NativeOp::UnaryMath(UnaryMathOp::Cos))?;
                self.lower_derivative(args[0], wrt)?;
                self.append_arithmetic("Mul")
            }
            "cos" => {
                self.require_intrinsic_arity(name, args, 1)?;
                self.lower(args[0])?;
                self.append_unary(NativeOp::UnaryMath(UnaryMathOp::Sin))?;
                self.append_unary(NativeOp::Neg)?;
                self.lower_derivative(args[0], wrt)?;
                self.append_arithmetic("Mul")
            }
            "tan" => self.lower_tan_derivative(name, args, wrt),
            "sinh" => self.lower_unary_chain_derivative(name, args, wrt, UnaryMathOp::Cosh),
            "cosh" => self.lower_unary_chain_derivative(name, args, wrt, UnaryMathOp::Sinh),
            "tanh" => self.lower_tanh_derivative(name, args, wrt),
            "asinh" | "acosh" => self.lower_inverse_hyperbolic_derivative(&normalized, args, wrt),
            "atanh" => self.lower_atanh_derivative(name, args, wrt),
            "limexp" => {
                self.require_intrinsic_arity(name, args, 1)?;
                self.lower_limexp_slope(args[0])?;
                self.lower_derivative(args[0], wrt)?;
                self.append_arithmetic("Mul")
            }
            "__rspice_limited_exp" => self.lower_limited_exp_derivative(name, args, wrt),
            "pow" => {
                self.require_intrinsic_arity(name, args, 2)?;
                if self.scaled_algebra("Pow", args[0], args[1]) {
                    self.lower_algebra_derivative(expr_id, &[wrt])
                } else {
                    self.lower_pow_derivative(args[0], args[1], wrt)
                }
            }
            "min" | "max" => {
                self.require_intrinsic_arity(name, args, 2)?;
                self.lower_extremum_intrinsic(
                    name,
                    args,
                    if normalized == "min" {
                        ExtremumOp::Min
                    } else {
                        ExtremumOp::Max
                    },
                )?;
                self.lower(args[1])?;
                self.append_compare("Eq")?;
                self.lower_derivative(args[1], wrt)?;
                self.lower_derivative(args[0], wrt)?;
                self.append_ifelse()
            }
            "asin" => self.lower_asin_derivative(name, args, wrt),
            "acos" => self.lower_acos_derivative(name, args, wrt),
            "atan" => self.lower_atan_derivative(name, args, wrt),
            "floor" | "ceil" => {
                self.require_intrinsic_arity(name, args, 1)?;
                self.push(NativeOp::Const(0.0))
            }
            "atan2" => self.lower_atan2_derivative(name, args, wrt),
            "hypot" => self.lower_hypot_derivative(name, args, wrt),
            "simparam" => self.lower_simparam_action(name, args, true, |this, fallback| {
                this.lower_derivative(fallback, wrt)
            }),
            "white_noise" | "flicker_noise" | "noise_table" | "noise_table_log" => {
                self.push(NativeOp::Const(0.0))
            }
            _ => Err(self.unsupported(format!("ddx derivative of intrinsic function '{name}'"))),
        }?;
        self.factor_guard = previous;
        Ok(())
    }

    fn lower_system_function_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        match normalize_intrinsic_name(name).as_str() {
            query if electrically_independent_query(query) => self.push(NativeOp::Const(0.0)),
            "vt" | "thermal_vt" => self.lower_thermal_voltage_intrinsic(
                name,
                args,
                NativeOp::Const(0.0),
                |this, temperature| this.lower_derivative(temperature, wrt),
            ),
            "limit" => self.lower_limit_derivative(expr_id, name, args, wrt),
            "table_model" => self.lower_table_model_derivative(expr_id, name, args, &[wrt]),
            "simparam" => self.lower_simparam_action(name, args, true, |this, fallback| {
                this.lower_derivative(fallback, wrt)
            }),
            _ => Err(self.unsupported(format!("ddx derivative of system function '{name}'"))),
        }
    }

    fn lower_system_function_second_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        match normalize_intrinsic_name(name).as_str() {
            query if electrically_independent_query(query) => self.push(NativeOp::Const(0.0)),
            "vt" | "thermal_vt" => self.lower_thermal_voltage_intrinsic(
                name,
                args,
                NativeOp::Const(0.0),
                |this, temperature| this.lower_second_derivative(temperature, first, second),
            ),
            "limit" => {
                self.require_intrinsic_arity_range(name, args, 1, 2)?;
                self.lower_second_derivative(args[0], first, second)
            }
            "table_model" => {
                self.lower_table_model_derivative(expr_id, name, args, &[first, second])
            }
            "simparam" => self.lower_simparam_action(name, args, true, |this, fallback| {
                this.lower_second_derivative(fallback, first, second)
            }),
            _ => Err(self.unsupported(format!("second derivative of system function '{name}'"))),
        }
    }

    fn lower_call_second_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let normalized = normalize_intrinsic_name(name);
        let guard = self.factor_guard(&normalized, args, &[first, second])?;
        let previous = std::mem::replace(&mut self.factor_guard, guard);
        match normalized.as_str() {
            query if electrically_independent_query(query) => self.push(NativeOp::Const(0.0)),
            "vt" | "thermal_vt" => self.lower_thermal_voltage_intrinsic(
                name,
                args,
                NativeOp::Const(0.0),
                |this, temperature| this.lower_second_derivative(temperature, first, second),
            ),
            "ddx" => {
                let [expr, probe] = args else {
                    return Err(self.unsupported(format!(
                        "analog operator ddx expects two operands, found {}",
                        args.len()
                    )));
                };
                self.lower_ddx_projection_mixed(*expr, *probe, &[first, second])
            }
            "idt" | "idtmod" => self.lower_idt_derivative(expr_id, name, args, &[first, second]),
            "ddt" => self.lower_ddt_derivative(expr_id, name, args, &[first, second]),
            "slew" => {
                let (expr, max_rise, max_fall) = match args {
                    [expr] => (*expr, None, None),
                    [expr, max_rise] => (*expr, Some(*max_rise), None),
                    [expr, max_rise, max_fall] => (*expr, Some(*max_rise), Some(*max_fall)),
                    _ => {
                        return Err(self.unsupported(format!(
                            "analog operator slew expects one to three operands, found {}",
                            args.len()
                        )));
                    }
                };
                self.lower_slew_derivative_operator(
                    expr_id,
                    expr,
                    max_rise,
                    max_fall,
                    &[first, second],
                )
            }
            "transition" => self.lower_transition_operator(expr_id, args, Some(&[first, second])),
            "absdelay" => {
                self.lower_absdelay_call_derivative(expr_id, name, args, &[first, second])
            }
            "laplace_zp" | "laplace_zd" | "laplace_np" | "laplace_nd" => {
                self.lower_laplace_call_second_derivative(expr_id, name, args, first, second)
            }
            "zi_zp" | "zi_zd" | "zi_np" | "zi_nd" => {
                self.lower_zi_call_derivative(expr_id, name, args, &[first, second])
            }
            "limit" => {
                self.require_intrinsic_arity_range(name, args, 1, 2)?;
                self.lower_second_derivative(args[0], first, second)
            }
            "table_model" => {
                self.lower_table_model_derivative(expr_id, name, args, &[first, second])
            }
            "abs" | "fabs" => {
                self.require_intrinsic_arity(name, args, 1)?;
                self.lower(args[0])?;
                self.push(NativeOp::Const(0.0))?;
                self.append_compare("Gt")?;
                self.push(NativeOp::Const(1.0))?;
                self.push(NativeOp::Const(-1.0))?;
                self.append_ifelse()?;
                self.lower_second_derivative(args[0], first, second)?;
                self.append_arithmetic("Mul")
            }
            "sqrt" => {
                self.require_intrinsic_arity(name, args, 1)?;
                self.lower_root_derivative(args[0], None, first, Some(second))
            }
            "exp" | "expm1" => self.lower_algebra_derivative(expr_id, &[first, second]),
            // Past their thresholds both bounded exponentials are straight
            // lines (or, below the limited one's floor, a constant), so their
            // curvature there is zero and their slope is held.
            "limexp" => self.lower_unary_function_second_derivative(
                name,
                args,
                first,
                second,
                Self::lower_limexp_slope,
                |lowerer, arg| lowerer.lower_exp_inside(arg, Some(LIMEXP_THRESHOLD), None),
            ),
            "__rspice_limited_exp" => self.lower_unary_function_second_derivative(
                name,
                args,
                first,
                second,
                Self::lower_limited_exp_slope,
                |lowerer, arg| {
                    lowerer.lower_exp_inside(
                        arg,
                        Some(LIMITED_EXP_THRESHOLD),
                        Some(-LIMITED_EXP_THRESHOLD),
                    )
                },
            ),
            "ln" | "ln1p" | "log" | "log10" => {
                self.require_intrinsic_arity(name, args, 1)?;
                let x = args[0];
                // (x12*c - f1*x2)/x with f1 = x1*c/x. Preserve products
                // across the full range, just as in the scalar CFG rule.
                let scale = if normalized == "ln" || normalized == "ln1p" {
                    1.0
                } else {
                    std::f64::consts::LOG10_E
                };
                self.lower_second_derivative(x, first, second)?;
                self.push(NativeOp::Const(scale))?;
                self.lower_derivative(x, first)?;
                self.push(NativeOp::Const(scale))?;
                self.lower(x)?;
                if normalized == "ln1p" {
                    self.push(NativeOp::Const(1.0))?;
                    self.append_arithmetic("Add")?;
                }
                self.append_sum_products_div(1)?;
                self.append_unary(NativeOp::Neg)?;
                self.lower_derivative(x, second)?;
                self.lower(x)?;
                if normalized == "ln1p" {
                    self.push(NativeOp::Const(1.0))?;
                    self.append_arithmetic("Add")?;
                }
                self.append_sum_products_div(2)
            }
            "sin" => self.lower_unary_function_second_derivative(
                name,
                args,
                first,
                second,
                |lowerer, arg| {
                    lowerer.lower(arg)?;
                    lowerer.append_unary(NativeOp::UnaryMath(UnaryMathOp::Cos))
                },
                |lowerer, arg| {
                    lowerer.lower(arg)?;
                    lowerer.append_unary(NativeOp::UnaryMath(UnaryMathOp::Sin))?;
                    lowerer.append_unary(NativeOp::Neg)
                },
            ),
            "cos" => self.lower_unary_function_second_derivative(
                name,
                args,
                first,
                second,
                |lowerer, arg| {
                    lowerer.lower(arg)?;
                    lowerer.append_unary(NativeOp::UnaryMath(UnaryMathOp::Sin))?;
                    lowerer.append_unary(NativeOp::Neg)
                },
                |lowerer, arg| {
                    lowerer.lower(arg)?;
                    lowerer.append_unary(NativeOp::UnaryMath(UnaryMathOp::Cos))?;
                    lowerer.append_unary(NativeOp::Neg)
                },
            ),
            "tan" => self.lower_tan_second_derivative(name, args, first, second),
            "sinh" => self.lower_unary_function_second_derivative(
                name,
                args,
                first,
                second,
                |lowerer, arg| {
                    lowerer.lower(arg)?;
                    lowerer.append_unary(NativeOp::UnaryMath(UnaryMathOp::Cosh))
                },
                |lowerer, arg| {
                    lowerer.lower(arg)?;
                    lowerer.append_unary(NativeOp::UnaryMath(UnaryMathOp::Sinh))
                },
            ),
            "cosh" => self.lower_unary_function_second_derivative(
                name,
                args,
                first,
                second,
                |lowerer, arg| {
                    lowerer.lower(arg)?;
                    lowerer.append_unary(NativeOp::UnaryMath(UnaryMathOp::Sinh))
                },
                |lowerer, arg| {
                    lowerer.lower(arg)?;
                    lowerer.append_unary(NativeOp::UnaryMath(UnaryMathOp::Cosh))
                },
            ),
            "tanh" => self.lower_tanh_second_derivative(name, args, first, second),
            "asinh" | "acosh" => {
                self.lower_inverse_hyperbolic_second_derivative(&normalized, args, first, second)
            }
            "atanh" => self.lower_atanh_second_derivative(name, args, first, second),
            "asin" => self.lower_asin_second_derivative(name, args, first, second),
            "acos" => self.lower_acos_second_derivative(name, args, first, second),
            "atan" => self.lower_atan_second_derivative(name, args, first, second),
            "pow" => {
                self.require_intrinsic_arity(name, args, 2)?;
                if self.scaled_algebra("Pow", args[0], args[1]) {
                    self.lower_algebra_derivative(expr_id, &[first, second])
                } else {
                    self.lower_pow_second_derivative(args[0], args[1], first, second)
                }
            }
            "min" | "max" => {
                self.require_intrinsic_arity(name, args, 2)?;
                self.lower_extremum_intrinsic(
                    name,
                    args,
                    if normalized == "min" {
                        ExtremumOp::Min
                    } else {
                        ExtremumOp::Max
                    },
                )?;
                self.lower(args[1])?;
                self.append_compare("Eq")?;
                self.lower_second_derivative(args[1], first, second)?;
                self.lower_second_derivative(args[0], first, second)?;
                self.append_ifelse()
            }
            "simparam" => self.lower_simparam_action(name, args, true, |this, fallback| {
                this.lower_second_derivative(fallback, first, second)
            }),
            "floor" | "ceil" | "white_noise" | "flicker_noise" | "noise_table"
            | "noise_table_log" => self.push(NativeOp::Const(0.0)),
            "atan2" => self.lower_atan2_second_derivative(name, args, first, second),
            "hypot" => self.lower_hypot_second_derivative(name, args, first, second),
            _ => Err(self.unsupported(format!("second derivative of intrinsic function '{name}'"))),
        }?;
        self.factor_guard = previous;
        Ok(())
    }

    fn lower_unary_function_second_derivative<F, G>(
        &mut self,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
        lower_first_factor: F,
        lower_second_factor: G,
    ) -> JitResult<()>
    where
        F: FnOnce(&mut Self, ExprId) -> JitResult<()>,
        G: FnOnce(&mut Self, ExprId) -> JitResult<()>,
    {
        self.require_intrinsic_arity(name, args, 1)?;
        let arg = args[0];

        self.lower_derivative(arg, first)?;
        self.lower_derivative(arg, second)?;
        self.append_arithmetic("Mul")?;
        lower_second_factor(self, arg)?;
        self.append_arithmetic("Mul")?;

        self.lower_second_derivative(arg, first, second)?;
        lower_first_factor(self, arg)?;
        self.append_arithmetic("Mul")?;
        self.append_arithmetic("Add")
    }

    fn lower_tan_second_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.lower_unary_function_second_derivative(
            name,
            args,
            first,
            second,
            |lowerer, arg| {
                lowerer.push(NativeOp::Const(1.0))?;
                lowerer.lower_arg_cos_square(arg)?;
                lowerer.append_arithmetic("Div")
            },
            |lowerer, arg| {
                lowerer.push(NativeOp::Const(2.0))?;
                lowerer.lower(arg)?;
                lowerer.append_unary(NativeOp::UnaryMath(UnaryMathOp::Tan))?;
                lowerer.append_arithmetic("Mul")?;
                lowerer.lower_arg_cos_square(arg)?;
                lowerer.append_arithmetic("Div")
            },
        )
    }

    fn lower_tanh_second_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        let arg = args[0];
        if !self.unit_probe(arg)? {
            // d12 tanh(x) = (d12 x * sech) * sech
            //            - 2 tanh(x) * (d1 x * sech) * (d2 x * sech).
            for axis in [first, second] {
                self.lower_derivative(arg, axis)?;
                self.lower_sech(arg)?;
                self.append_arithmetic("Mul")?;
            }
            self.lower(arg)?;
            self.append_unary(NativeOp::UnaryMath(UnaryMathOp::Tanh))?;
            self.append_arithmetic("Mul")?;
            self.append_arithmetic("Mul")?;
            self.push(NativeOp::Const(-2.0))?;
            self.append_arithmetic("Mul")?;
            if !self.expr_second_derivative_is_zero(arg, first, second)? {
                self.lower_second_derivative(arg, first, second)?;
                self.apply_sech_twice(arg)?;
                self.append_arithmetic("Add")?;
            }
            return Ok(());
        }
        self.lower_unary_function_second_derivative(
            name,
            args,
            first,
            second,
            |lowerer, arg| lowerer.lower_sech_square(arg),
            |lowerer, arg| {
                lowerer.push(NativeOp::Const(-2.0))?;
                lowerer.lower(arg)?;
                lowerer.append_unary(NativeOp::UnaryMath(UnaryMathOp::Tanh))?;
                lowerer.append_arithmetic("Mul")?;
                lowerer.lower_sech_square(arg)?;
                lowerer.append_arithmetic("Mul")
            },
        )
    }

    fn lower_inverse_hyperbolic_second_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        let arg = args[0];
        // For h = sqrt(x² ± 1), d12 f = d12 x/h - (x/h)(d1 x/h)(d2 x/h).
        // Divide before multiplying so large gains do not overflow or vanish.
        self.lower_second_derivative(arg, first, second)?;
        self.lower_inverse_hyperbolic_denominator(name, arg)?;
        self.append_arithmetic("Div")?;
        self.lower(arg)?;
        self.lower_inverse_hyperbolic_denominator(name, arg)?;
        self.append_arithmetic("Div")?;
        for axis in [first, second] {
            self.lower_inverse_hyperbolic_derivative(name, args, axis)?;
            self.append_arithmetic("Mul")?;
        }
        self.append_arithmetic("Sub")
    }

    fn lower_atanh_second_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.lower_unary_function_second_derivative(
            name,
            args,
            first,
            second,
            |lowerer, arg| lowerer.lower_one_minus_arg_square_reciprocal(arg),
            |lowerer, arg| {
                lowerer.push(NativeOp::Const(2.0))?;
                lowerer.lower(arg)?;
                lowerer.append_arithmetic("Mul")?;
                lowerer.lower_one_minus_arg_square(arg)?;
                lowerer.push(NativeOp::Const(2.0))?;
                lowerer.append_binary_math("Pow")?;
                lowerer.append_arithmetic("Div")
            },
        )
    }

    fn lower_asin_second_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.lower_unary_function_second_derivative(
            name,
            args,
            first,
            second,
            |lowerer, arg| {
                lowerer.push(NativeOp::Const(1.0))?;
                lowerer.lower_one_minus_arg_square(arg)?;
                lowerer.append_unary(NativeOp::Sqrt)?;
                lowerer.append_arithmetic("Div")
            },
            |lowerer, arg| {
                lowerer.lower(arg)?;
                lowerer.lower_one_minus_arg_square(arg)?;
                lowerer.push(NativeOp::Const(1.5))?;
                lowerer.append_binary_math("Pow")?;
                lowerer.append_arithmetic("Div")
            },
        )
    }

    fn lower_acos_second_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.lower_unary_function_second_derivative(
            name,
            args,
            first,
            second,
            |lowerer, arg| {
                lowerer.push(NativeOp::Const(-1.0))?;
                lowerer.lower_one_minus_arg_square(arg)?;
                lowerer.append_unary(NativeOp::Sqrt)?;
                lowerer.append_arithmetic("Div")
            },
            |lowerer, arg| {
                lowerer.lower(arg)?;
                lowerer.append_unary(NativeOp::Neg)?;
                lowerer.lower_one_minus_arg_square(arg)?;
                lowerer.push(NativeOp::Const(1.5))?;
                lowerer.append_binary_math("Pow")?;
                lowerer.append_arithmetic("Div")
            },
        )
    }

    fn lower_atan_second_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.lower_unary_function_second_derivative(
            name,
            args,
            first,
            second,
            |lowerer, arg| {
                lowerer.push(NativeOp::Const(1.0))?;
                lowerer.lower_arg_square_plus_const(arg, 1.0)?;
                lowerer.append_arithmetic("Div")
            },
            |lowerer, arg| {
                lowerer.push(NativeOp::Const(-2.0))?;
                lowerer.lower(arg)?;
                lowerer.append_arithmetic("Mul")?;
                lowerer.lower_arg_square_plus_const(arg, 1.0)?;
                lowerer.push(NativeOp::Const(2.0))?;
                lowerer.append_binary_math("Pow")?;
                lowerer.append_arithmetic("Div")
            },
        )
    }

    fn lower_unary_chain_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
        op: UnaryMathOp,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        self.lower(args[0])?;
        self.append_unary(NativeOp::UnaryMath(op))?;
        self.lower_derivative(args[0], wrt)?;
        self.append_arithmetic("Mul")
    }

    fn lower_log10_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        self.lower_derivative(args[0], wrt)?;
        self.push(NativeOp::Const(std::f64::consts::LOG10_E))?;
        self.lower(args[0])?;
        self.append_sum_products_div(1)
    }

    fn lower_tan_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        self.lower_derivative(args[0], wrt)?;
        self.lower_arg_cos_square(args[0])?;
        self.append_arithmetic("Div")
    }

    fn lower_tanh_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        self.lower_derivative(args[0], wrt)?;
        if self.unit_probe(args[0])? {
            self.lower_sech_square(args[0])?;
            self.append_arithmetic("Mul")
        } else {
            self.apply_sech_twice(args[0])
        }
    }

    fn lower_inverse_hyperbolic_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        self.lower_derivative(args[0], wrt)?;
        self.lower_inverse_hyperbolic_denominator(name, args[0])?;
        self.append_arithmetic("Div")
    }

    fn lower_inverse_hyperbolic_denominator(&mut self, name: &str, arg: ExprId) -> JitResult<()> {
        self.lower_factor_input(arg)?;
        self.push(NativeOp::Const(1.0))?;
        if name == "asinh" {
            self.pop_binary("asinh derivative magnitude")?;
            return self.append_binary_math_op(BinaryMathOp::Hypot);
        }
        debug_assert_eq!(name, "acosh");
        self.append_arithmetic("Sub")?;
        self.append_unary(NativeOp::Sqrt)?;
        self.lower_factor_input(arg)?;
        self.push(NativeOp::Const(1.0))?;
        self.append_arithmetic("Add")?;
        self.append_unary(NativeOp::Sqrt)?;
        self.append_arithmetic("Mul")
    }

    fn lower_atanh_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        self.lower_derivative(args[0], wrt)?;
        self.push(NativeOp::Const(1.0))?;
        self.lower_arg_square(args[0])?;
        self.append_arithmetic("Sub")?;
        self.append_arithmetic("Div")
    }

    fn lower_asin_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        self.lower_derivative(args[0], wrt)?;
        self.push(NativeOp::Const(1.0))?;
        self.lower_arg_square(args[0])?;
        self.append_arithmetic("Sub")?;
        self.append_unary(NativeOp::Sqrt)?;
        self.append_arithmetic("Div")
    }

    fn lower_acos_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        self.lower_derivative(args[0], wrt)?;
        self.append_unary(NativeOp::Neg)?;
        self.push(NativeOp::Const(1.0))?;
        self.lower_arg_square(args[0])?;
        self.append_arithmetic("Sub")?;
        self.append_unary(NativeOp::Sqrt)?;
        self.append_arithmetic("Div")
    }

    fn lower_atan_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        self.lower_derivative(args[0], wrt)?;
        self.lower_arg_square_plus_const(args[0], 1.0)?;
        self.append_arithmetic("Div")
    }

    fn lower_atan2_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 2)?;
        self.lower_angle_projection(args[0], args[1], wrt, None, true)
    }

    fn lower_hypot_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 2)?;
        self.lower_planar_projection(args[0], args[1], wrt, None, false, true)
    }

    fn lower_atan2_second_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 2)?;
        let (y, x) = (args[0], args[1]);
        // d2(angle) = cross(d2 inputs)/r^2 - angle'1*log(r)'2
        //             - angle'2*log(r)'1. Normalize before each projection.
        self.lower_angle_projection(y, x, first, Some(second), true)?;
        self.lower_angle_projection(y, x, first, None, true)?;
        self.lower_angle_projection(y, x, second, None, false)?;
        self.append_arithmetic("Mul")?;
        self.append_arithmetic("Sub")?;
        self.lower_angle_projection(y, x, second, None, true)?;
        self.lower_angle_projection(y, x, first, None, false)?;
        self.append_arithmetic("Mul")?;
        self.append_arithmetic("Sub")
    }

    fn lower_hypot_second_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 2)?;
        let (left, right) = (args[0], args[1]);
        // The Hessian is the outer product of the perpendicular unit vector
        // divided by the radius. This avoids subtracting near-equal norms.
        self.lower_planar_projection(left, right, first, Some(second), false, true)?;
        self.lower_planar_projection(left, right, first, None, true, true)?;
        self.lower_planar_projection(left, right, second, None, true, true)?;
        self.lower_normalized_hypot(left, right)?;
        self.lower_planar_scale(left, right)?;
        // Keep both products exact until the final ratio is rounded. Large
        // input gains can overflow their product despite finite curvature.
        for _ in 0..3 {
            self.pop_binary("hypot curvature product ratio")?;
        }
        self.ops.push(NativeOp::ProductRatio);
        self.append_arithmetic("Add")
    }

    fn lower_planar_scale(&mut self, left: ExprId, right: ExprId) -> JitResult<()> {
        self.lower_factor_input(left)?;
        self.append_unary(NativeOp::Abs)?;
        self.lower_factor_input(right)?;
        self.append_unary(NativeOp::Abs)?;
        self.append_extremum(ExtremumOp::Max)
    }

    fn lower_normalized_coordinate(
        &mut self,
        coordinate: ExprId,
        left: ExprId,
        right: ExprId,
    ) -> JitResult<()> {
        self.lower_factor_input(coordinate)?;
        self.lower_planar_scale(left, right)?;
        self.append_arithmetic("Div")
    }

    fn lower_normalized_hypot(&mut self, left: ExprId, right: ExprId) -> JitResult<()> {
        self.lower_normalized_coordinate(left, left, right)?;
        self.lower_normalized_coordinate(right, left, right)?;
        self.pop_binary("normalized hypot")?;
        self.append_binary_math_op(BinaryMathOp::Hypot)
    }

    /// For a norm, use the median of the coordinate magnitudes and one.
    /// Neither normalized coordinate can vanish, even for disparate inputs.
    fn lower_norm_scale(&mut self, left: ExprId, right: ExprId, unit: bool) -> JitResult<()> {
        if !unit {
            self.lower_planar_scale(left, right)?;
            self.push(NativeOp::Const(1.0 / crate::derivative_rules::ANGLE_BOOST))?;
            self.append_compare("Lt")?;
        }
        self.lower_planar_scale(left, right)?;
        self.lower_factor_input(left)?;
        self.append_unary(NativeOp::Abs)?;
        self.lower_factor_input(right)?;
        self.append_unary(NativeOp::Abs)?;
        self.append_extremum(ExtremumOp::Min)?;
        self.push(NativeOp::Const(1.0))?;
        self.append_extremum(ExtremumOp::Max)?;
        if unit {
            self.append_extremum(ExtremumOp::Min)
        } else {
            self.append_ifelse()
        }
    }

    // Mirror derivative_rules::angle_factors for postfix projections.
    fn lower_angle_boost(&mut self, left: ExprId, right: ExprId) -> JitResult<()> {
        self.lower_planar_scale(left, right)?;
        self.push(NativeOp::Const(f64::MIN_POSITIVE))?;
        self.append_compare("Lt")?;
        self.push(NativeOp::Const(crate::derivative_rules::ANGLE_BOOST))?;
        self.push(NativeOp::Const(1.0))?;
        self.append_ifelse()
    }

    // The dot exceeds MAX/2 only when the larger coordinate is at
    // least MAX/2 and the smaller is below two. Test those bounds
    // directly to avoid reconstructing the dot twice per projection.
    fn lower_angle_split(&mut self, left: ExprId, right: ExprId, outer: bool) -> JitResult<()> {
        self.lower_planar_scale(left, right)?;
        self.push(NativeOp::Const(2.0))?;
        self.append_compare("Lt")?;
        if outer {
            self.push(NativeOp::Const(1.0))?;
        }
        self.lower_planar_scale(left, right)?;
        let adjust = if outer { 0.5 } else { 2.0 };
        self.lower_planar_scale(left, right)?;
        self.push(NativeOp::Const(f64::MAX / 2.0))?;
        self.append_compare("Lt")?;
        self.push(NativeOp::Const(adjust))?;
        self.lower_factor_input(left)?;
        self.append_unary(NativeOp::Abs)?;
        self.lower_factor_input(right)?;
        self.append_unary(NativeOp::Abs)?;
        self.append_extremum(ExtremumOp::Min)?;
        self.push(NativeOp::Const(2.0))?;
        self.append_compare("Lt")?;
        self.push(NativeOp::Const(1.0))?;
        self.push(NativeOp::Const(adjust))?;
        self.append_ifelse()?;
        self.append_ifelse()?;
        if outer {
            self.append_arithmetic("Mul")?;
        }
        self.append_ifelse()
    }

    /// Project derivatives onto the radius or its perpendicular. Keep
    /// the products together with their divisor until after range checks.
    fn lower_planar_projection(
        &mut self,
        left: ExprId,
        right: ExprId,
        first: CanonicalDerivativeAxis,
        second: Option<CanonicalDerivativeAxis>,
        perpendicular: bool,
        unit: bool,
    ) -> JitResult<()> {
        let coordinate = |this: &mut Self, id| {
            this.lower_factor_input(id)?;
            this.lower_norm_scale(left, right, unit)?;
            this.append_arithmetic("Div")
        };
        for (arg, weight, negative) in [
            (left, if perpendicular { right } else { left }, false),
            (
                right,
                if perpendicular { left } else { right },
                perpendicular,
            ),
        ] {
            coordinate(self, weight)?;
            if !unit {
                self.lower_angle_boost(left, right)?;
                self.append_arithmetic("Mul")?;
            }
            if negative {
                self.append_unary(NativeOp::Neg)?;
            }
            if let Some(second) = second {
                self.lower_second_derivative(arg, first, second)?;
            } else {
                self.lower_derivative(arg, first)?;
            }
        }
        if unit {
            coordinate(self, left)?;
            coordinate(self, right)?;
            self.pop_binary("normalized hypot")?;
            self.append_binary_math_op(BinaryMathOp::Hypot)?;
        } else {
            for arg in [left, right] {
                coordinate(self, arg)?;
                self.lower_normalized_coordinate(arg, left, right)?;
                self.append_arithmetic("Mul")?;
            }
            self.append_arithmetic("Add")?;
            self.lower_angle_split(left, right, false)?;
            self.lower_angle_boost(left, right)?;
            self.append_arithmetic("Mul")?;
            self.append_arithmetic("Mul")?;
        }
        self.append_sum_products_div(2)
    }

    fn lower_angle_projection(
        &mut self,
        left: ExprId,
        right: ExprId,
        first: CanonicalDerivativeAxis,
        second: Option<CanonicalDerivativeAxis>,
        perpendicular: bool,
    ) -> JitResult<()> {
        self.lower_planar_projection(left, right, first, second, perpendicular, false)?;
        self.lower_angle_split(left, right, true)?;
        self.append_arithmetic("Div")
    }

    fn lower_arg_square(&mut self, arg: ExprId) -> JitResult<()> {
        self.lower_factor_input(arg)?;
        self.lower_factor_input(arg)?;
        self.append_arithmetic("Mul")
    }

    fn lower_arg_square_plus_const(&mut self, arg: ExprId, constant: f64) -> JitResult<()> {
        self.lower_arg_square(arg)?;
        self.push(NativeOp::Const(constant))?;
        self.append_arithmetic("Add")
    }

    fn lower_one_minus_arg_square(&mut self, arg: ExprId) -> JitResult<()> {
        self.push(NativeOp::Const(1.0))?;
        self.lower_arg_square(arg)?;
        self.append_arithmetic("Sub")
    }

    fn lower_one_minus_arg_square_reciprocal(&mut self, arg: ExprId) -> JitResult<()> {
        self.push(NativeOp::Const(1.0))?;
        self.lower_one_minus_arg_square(arg)?;
        self.append_arithmetic("Div")
    }

    fn lower_arg_cos_square(&mut self, arg: ExprId) -> JitResult<()> {
        self.lower(arg)?;
        self.append_unary(NativeOp::UnaryMath(UnaryMathOp::Cos))?;
        self.append_unary(NativeOp::Square)
    }

    fn unit_probe(&self, arg: ExprId) -> JitResult<bool> {
        Ok(matches!(
            self.expression(arg)?.kind,
            HirExprKind::BranchAccess { .. } | HirExprKind::NamedBranchAccess { .. }
        ))
    }

    fn lower_sech(&mut self, arg: ExprId) -> JitResult<()> {
        self.lower(arg)?;
        self.append_unary(NativeOp::Abs)?;
        self.append_unary(NativeOp::Neg)?;
        self.append_unary(NativeOp::UnaryMath(UnaryMathOp::Exp))?;
        self.lower(arg)?;
        self.append_unary(NativeOp::UnaryMath(UnaryMathOp::Tanh))?;
        self.append_unary(NativeOp::Abs)?;
        self.push(NativeOp::Const(1.0))?;
        self.append_arithmetic("Add")?;
        self.append_arithmetic("Mul")
    }

    fn apply_sech_twice(&mut self, arg: ExprId) -> JitResult<()> {
        for _ in 0..2 {
            self.lower_sech(arg)?;
            self.append_arithmetic("Mul")?;
        }
        Ok(())
    }

    // For a unit probe the squared slope is itself the final magnitude.
    fn lower_sech_square(&mut self, arg: ExprId) -> JitResult<()> {
        self.push(NativeOp::Const(1.0))?;
        self.lower(arg)?;
        self.append_unary(NativeOp::Abs)?;
        self.push(NativeOp::Const(crate::derivative_rules::TANH_SLOPE_LIMIT))?;
        self.append_extremum(ExtremumOp::Min)?;
        self.append_unary(NativeOp::UnaryMath(UnaryMathOp::Cosh))?;
        self.append_arithmetic("Div")?;
        self.append_unary(NativeOp::Square)
    }

    fn lower_limited_exp_derivative(
        &mut self,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        self.lower_limited_exp_slope(args[0])?;
        self.lower_derivative(args[0], wrt)?;
        self.append_arithmetic("Mul")
    }

    /// The slope of `limexp`: `exp(x)` below the threshold and `exp` of the
    /// threshold above it, where `limexp` is a straight line. That is
    /// `limexp(min(x, threshold))`, which reaches the threshold's slope
    /// bit-exactly rather than through a second `exp`.
    fn lower_limexp_slope(&mut self, arg: ExprId) -> JitResult<()> {
        self.lower(arg)?;
        self.push(NativeOp::Const(LIMEXP_THRESHOLD))?;
        self.append_extremum(ExtremumOp::Min)?;
        self.append_unary(NativeOp::UnaryMath(UnaryMathOp::Limexp))
    }

    /// The slope of the compact-model bounded exponential: `exp(x)` between
    /// its thresholds, `exp` of the upper one above it and zero below the
    /// floor, where the function is constant.
    fn lower_limited_exp_slope(&mut self, arg: ExprId) -> JitResult<()> {
        self.lower(arg)?;
        self.push(NativeOp::Const(LIMITED_EXP_THRESHOLD))?;
        self.append_compare("Gt")?;
        self.push(NativeOp::Const(LIMEXP_MAX))?;
        self.lower_exp_inside(arg, None, Some(-LIMITED_EXP_THRESHOLD))?;
        self.append_ifelse()
    }

    /// `exp(x)` where `x` lies inside the given bounds and zero outside them:
    /// the curvature of a bounded exponential, which is that of `exp` inside
    /// its band and of a line or a constant outside it.
    fn lower_exp_inside(
        &mut self,
        arg: ExprId,
        ceiling: Option<f64>,
        floor: Option<f64>,
    ) -> JitResult<()> {
        let mut outside = 0;
        if let Some(ceiling) = ceiling {
            self.lower(arg)?;
            self.push(NativeOp::Const(ceiling))?;
            self.append_compare("Gt")?;
            self.push(NativeOp::Const(0.0))?;
            outside += 1;
        }
        if let Some(floor) = floor {
            self.lower(arg)?;
            self.push(NativeOp::Const(floor))?;
            self.append_compare("Lt")?;
            self.push(NativeOp::Const(0.0))?;
            outside += 1;
        }
        self.lower(arg)?;
        self.append_unary(NativeOp::UnaryMath(UnaryMathOp::Exp))?;
        for _ in 0..outside {
            self.append_ifelse()?;
        }
        Ok(())
    }

    fn lower_ddt_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        let slot = self.limits.canonical_ddt_slot(expr_id).ok_or_else(|| {
            self.unsupported(format!("{name} derivative at {expr_id} has no state slot"))
        })?;
        self.lower(expr_id)?;
        self.lower_mixed_derivative(args[0], axes)?;
        self.depth -= 1;
        self.push_operator_derivative(
            FramedOperator::Ddt,
            slot,
            NativeOp::DdtDerivativeState(slot),
        );
        Ok(())
    }

    fn lower_idt_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        self.require_intrinsic_arity_range(name, args, 1, 4)?;
        let wrapped = normalize_intrinsic_name(name) == "idtmod" && args.len() >= 3;
        let slot = if wrapped {
            self.limits.canonical_idtmod_slot(expr_id)
        } else {
            self.limits.canonical_idt_slot(expr_id)
        }
        .ok_or_else(|| {
            self.unsupported(format!("{name} derivative at {expr_id} has no state slot"))
        })?;
        self.lower(expr_id)?;
        if wrapped {
            self.lower(args[2])?;
            if let Some(offset) = args.get(3) {
                self.lower(*offset)?;
            } else {
                self.push(NativeOp::Const(0.0))?;
            }
        }
        let derivative = |this: &mut Self, argument| this.lower_mixed_derivative(argument, axes);
        derivative(self, args[0])?;
        if let Some(ic) = args.get(1) {
            derivative(self, *ic)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        if wrapped {
            derivative(self, args[2])?;
        }
        self.depth -= if wrapped { 5 } else { 2 };
        if wrapped {
            self.push_operator_derivative(
                FramedOperator::IdtMod,
                slot,
                NativeOp::IdtModDerivativeState(slot),
            );
        } else {
            self.push_operator_derivative(
                FramedOperator::Idt,
                slot,
                NativeOp::IdtDerivativeState(slot),
            );
        }
        Ok(())
    }

    fn lower_limit_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        self.require_intrinsic_arity_range(name, args, 1, 2)?;
        self.lower_derivative(args[0], wrt)?;
        if wrt == CanonicalDerivativeAxis::LimiterCorrection {
            self.lower_limit_call(expr_id, args)?;
            self.lower(args[0])?;
            self.append_arithmetic("Sub")?;
            self.append_arithmetic("Add")?;
        }
        Ok(())
    }

    fn lower_table_model_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        if args.len() < 2 {
            return Err(self.unsupported(format!(
                "system function {name} expects at least two operands, found {}",
                args.len()
            )));
        }
        let Some(table_id) = self.limits.canonical_table_lookup_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "system function {name} expression {expr_id} table slot"
            )));
        };
        validate_index(
            self.model.clone(),
            "TableDerivative table",
            table_id,
            self.limits.lookup_table_count,
        )?;
        // A spline's own higher derivatives contribute alongside those of
        // its input. Share the product rule with bytecode's algebra AD.
        if self.table_grid(table_id).is_some()
            || (axes.len() > 1 && self.spline_control(table_id).is_some())
        {
            return self.lower_algebra_derivative(expr_id, axes);
        }
        self.lower(args[0])?;
        self.lower_mixed_derivative(args[0], axes)?;
        self.pop_binary("canonical table derivative action")?;
        self.ops.push(NativeOp::TableDerivativeApply(
            table_id,
            TableDerivative::First,
        ));
        Ok(())
    }

    fn table_grid(&self, slot: usize) -> Option<&std::sync::Arc<crate::codegen::grid::TableGrid>> {
        self.limits.lookup_tables.get(slot)?.grid.as_ref()
    }

    fn append_grid(&mut self, slot: usize, n: usize, orders: u32) -> JitResult<()> {
        if !(2..=crate::codegen::grid::MAX_DIMENSIONS).contains(&n) {
            return Err(self.unsupported("$table_model grid input count"));
        }
        require_stack(
            self.model.clone(),
            self.entry_kind,
            "$table_model",
            self.depth,
            n,
        )?;
        self.depth -= n - 1;
        self.ops.push(NativeOp::TableGrid {
            slot,
            dimensions: n as u8,
            orders,
        });
        Ok(())
    }

    fn spline_control(&self, slot: usize) -> Option<crate::codegen::TableControl> {
        let control = self.limits.lookup_tables.get(slot)?.control;
        TableDerivative::First
            .next(control.interpolation)
            .map(|_| control)
    }

    fn lower_analog_operator_derivative(
        &mut self,
        expr_id: ExprId,
        op: &HirAnalogOperator,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        match op {
            HirAnalogOperator::Limit {
                proposed,
                type_metadata,
                ..
            } => {
                self.lower_oriented_limiter_proposed_derivative(*proposed, *type_metadata, wrt)?;
                if wrt == CanonicalDerivativeAxis::LimiterCorrection {
                    self.lower_analog_operator(expr_id, op)?;
                    self.lower_oriented_limiter_proposed(*proposed, *type_metadata)?;
                    self.append_arithmetic("Sub")?;
                    self.append_arithmetic("Add")?;
                }
                Ok(())
            }
            HirAnalogOperator::LimiterArgument { argument } => Err(self.unsupported(format!(
                "named limiter implicit {} derivative escaped its limiter body",
                limiter_argument_name(*argument)
            ))),
        }
    }

    fn lower_analog_operator_second_derivative(
        &mut self,
        op: &HirAnalogOperator,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        match op {
            HirAnalogOperator::Limit {
                proposed,
                type_metadata,
                ..
            } => self.lower_oriented_limiter_proposed_second_derivative(
                *proposed,
                *type_metadata,
                first,
                second,
            ),
            HirAnalogOperator::LimiterArgument { argument } => Err(self.unsupported(format!(
                "named limiter implicit {} second derivative escaped its limiter body",
                limiter_argument_name(*argument)
            ))),
        }
    }

    fn lower_oriented_limiter_proposed_derivative(
        &mut self,
        proposed: ExprId,
        type_metadata: Option<ExprId>,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let Some(type_metadata) = type_metadata else {
            return self.lower_derivative(proposed, wrt);
        };

        let metadata_derivative_is_zero = self.expr_derivative_is_zero(type_metadata, wrt)?;
        let proposed_derivative_is_zero = self.expr_derivative_is_zero(proposed, wrt)?;
        match (metadata_derivative_is_zero, proposed_derivative_is_zero) {
            (true, true) => self.push(NativeOp::Const(0.0)),
            (true, false) => {
                self.lower(type_metadata)?;
                self.lower_derivative(proposed, wrt)?;
                self.append_arithmetic("Mul")
            }
            (false, true) => {
                self.lower_derivative(type_metadata, wrt)?;
                self.lower(proposed)?;
                self.append_arithmetic("Mul")
            }
            (false, false) => {
                self.lower_derivative(type_metadata, wrt)?;
                self.lower(proposed)?;
                self.append_arithmetic("Mul")?;
                self.lower(type_metadata)?;
                self.lower_derivative(proposed, wrt)?;
                self.append_arithmetic("Mul")?;
                self.append_arithmetic("Add")
            }
        }
    }

    fn lower_oriented_limiter_proposed_second_derivative(
        &mut self,
        proposed: ExprId,
        type_metadata: Option<ExprId>,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let Some(type_metadata) = type_metadata else {
            return self.lower_second_derivative(proposed, first, second);
        };

        self.lower_second_derivative(type_metadata, first, second)?;
        self.lower(proposed)?;
        self.append_arithmetic("Mul")?;

        self.lower_derivative(type_metadata, first)?;
        self.lower_derivative(proposed, second)?;
        self.append_arithmetic("Mul")?;
        self.append_arithmetic("Add")?;

        self.lower_derivative(type_metadata, second)?;
        self.lower_derivative(proposed, first)?;
        self.append_arithmetic("Mul")?;
        self.append_arithmetic("Add")?;

        self.lower(type_metadata)?;
        self.lower_second_derivative(proposed, first, second)?;
        self.append_arithmetic("Mul")?;
        self.append_arithmetic("Add")
    }

    fn lower_laplace_call_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let slot = self.laplace_slot(expr_id, name, args)?;
        self.lower_derivative(args[0], wrt)?;
        self.append_laplace_derivative(slot)
    }

    fn lower_laplace_call_second_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let slot = self.laplace_slot(expr_id, name, args)?;
        self.lower_second_derivative(args[0], first, second)?;
        self.append_laplace_derivative(slot)
    }

    fn lower_zi_call_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        if !(4..=6).contains(&args.len()) {
            return Err(self.unsupported(format!(
                "analog operator {name} expects four to six operands, found {}",
                args.len()
            )));
        }
        let slot = self.zi_derivative_slot(expr_id)?;
        let (numerator, denominator) = self.lower_zi_call_definition(name, args)?;
        self.lower(args[3])?;
        self.lower_optional_zi_constant(args.get(5).copied(), 0.0)?;
        self.lower_mixed_derivative(args[0], axes)?;
        self.lower_optional_zi_constant(args.get(4).copied(), self.mir.default_transition)?;
        self.append_zi_state(
            ZiRuntimeLayout {
                filter_id: slot,
                numerator,
                denominator,
                direct_assignment: self.zi_site_is_direct(),
            },
            true,
        )
    }

    fn zi_derivative_slot(&self, expr_id: ExprId) -> JitResult<usize> {
        let Some(slot) = self.limits.canonical_zi_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator zi derivative expression {expr_id} filter slot"
            )));
        };
        validate_index(
            self.model.clone(),
            "ZiState derivative filter",
            slot,
            self.limits.zi_filter_count,
        )?;
        Ok(slot)
    }

    fn constant_number(&self, expr_id: ExprId) -> Option<f64> {
        let expression = self.expression(expr_id).ok()?;
        match &expression.kind {
            HirExprKind::Number { value, .. } => Some(*value),
            _ => None,
        }
    }

    fn lower_limit_call(&mut self, expr_id: ExprId, args: &[ExprId]) -> JitResult<()> {
        let (value, step) = match args {
            [value] => (*value, None),
            [value, step] => (*value, Some(*step)),
            _ => {
                return Err(self.unsupported(format!(
                    "system function $limit expects one or two operands, found {}",
                    args.len()
                )));
            }
        };
        let Some(slot) = self.limits.canonical_limit_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "system function $limit expression {expr_id} state slot"
            )));
        };
        self.lower(value)?;
        if let Some(step) = step {
            self.lower(step)?;
        } else {
            self.push(NativeOp::Const(0.7))?;
        }
        self.pop_binary("canonical $limit")?;
        self.ops.push(NativeOp::LimitState(slot));
        Ok(())
    }

    fn lower_table_model_call(&mut self, expr_id: ExprId, args: &[ExprId]) -> JitResult<()> {
        if args.len() < 2 {
            return Err(self.unsupported(format!(
                "system function $table_model expects at least two operands, found {}",
                args.len()
            )));
        }
        let Some(table_id) = self.limits.canonical_table_lookup_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "system function $table_model expression {expr_id} table slot"
            )));
        };
        validate_index(
            self.model.clone(),
            "TableLookup table",
            table_id,
            self.limits.lookup_table_count,
        )?;
        if let Some(grid) = self.table_grid(table_id) {
            let n = grid.controls.len();
            let Some(inputs) = args.get(..n) else {
                return Err(self.unsupported("$table_model missing inputs"));
            };
            for &input in inputs {
                self.lower(input)?;
            }
            return self.append_grid(table_id, n, 0);
        }
        self.lower(args[0])?;
        self.ops.push(NativeOp::TableLookup(table_id));
        Ok(())
    }

    fn lower_ddt_operator(
        &mut self,
        expr_id: ExprId,
        args: &[ExprId],
        _abstol: Option<ExprId>,
    ) -> JitResult<()> {
        if args.len() != 1 {
            return Err(self.unsupported(format!(
                "analog operator ddt expects one operand, found {}",
                args.len()
            )));
        }
        let Some(slot) = self.limits.canonical_ddt_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator ddt expression {expr_id} state slot (available canonical ddt slots: {:?})",
                self.limits.canonical_ddt_slots
            )));
        };
        self.lower(args[0])?;
        self.ops.push(NativeOp::DdtState(slot));
        Ok(())
    }

    fn lower_idt_operator(
        &mut self,
        expr_id: ExprId,
        args: &[ExprId],
        ic: Option<ExprId>,
        assert: Option<ExprId>,
        _abstol: Option<ExprId>,
    ) -> JitResult<()> {
        if assert.is_some_and(|expr| self.constant_number(expr) != Some(0.0)) {
            return Err(self.unsupported("analog operator idt assert argument"));
        }
        let (expr, ic) = match (args, ic) {
            ([expr], ic) => (*expr, ic),
            ([expr, ic], None) => (*expr, Some(*ic)),
            ([_, _], Some(_)) => {
                return Err(self.unsupported("analog operator idt duplicate initial condition"));
            }
            _ => {
                return Err(self.unsupported(format!(
                    "analog operator idt expects one or two operands, found {}",
                    args.len()
                )));
            }
        };
        let Some(slot) = self.limits.canonical_idt_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator idt expression {expr_id} state slot"
            )));
        };
        self.lower(expr)?;
        if let Some(ic) = ic {
            self.lower(ic)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        self.pop_binary("canonical idt")?;
        self.ops.push(NativeOp::IdtState(slot));
        Ok(())
    }

    fn lower_idtmod_call(&mut self, expr_id: ExprId, args: &[ExprId]) -> JitResult<()> {
        let (expr, ic, modulus, offset) = match args {
            [_] | [_, _] => return self.lower_idt_operator(expr_id, args, None, None, None),
            [expr, ic, modulus] => (*expr, Some(*ic), Some(*modulus), None),
            [expr, ic, modulus, offset] => (*expr, Some(*ic), Some(*modulus), Some(*offset)),
            _ => {
                return Err(self.unsupported(format!(
                    "analog operator idtmod expects three or four operands, found {}",
                    args.len()
                )));
            }
        };
        self.lower_idtmod_operator(expr_id, expr, ic, modulus, offset, None)
    }

    fn lower_idtmod_operator(
        &mut self,
        expr_id: ExprId,
        expr: ExprId,
        ic: Option<ExprId>,
        modulus: Option<ExprId>,
        offset: Option<ExprId>,
        _abstol: Option<ExprId>,
    ) -> JitResult<()> {
        let Some(modulus) = modulus else {
            if offset.is_some() {
                return Err(self.unsupported("analog operator idtmod offset without modulus"));
            }
            return self.lower_idt_operator(expr_id, &[expr], ic, None, None);
        };
        let Some(slot) = self.limits.canonical_idtmod_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator idtmod expression {expr_id} state slot"
            )));
        };
        self.lower(expr)?;
        if let Some(ic) = ic {
            self.lower(ic)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        self.lower(modulus)?;
        if let Some(offset) = offset {
            self.lower(offset)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        require_stack(
            self.model.clone(),
            self.entry_kind,
            "canonical idtmod",
            self.depth,
            4,
        )?;
        self.depth -= 3;
        self.ops.push(NativeOp::IdtModState(slot));
        Ok(())
    }

    fn lower_transition_call(&mut self, expr_id: ExprId, args: &[ExprId]) -> JitResult<()> {
        self.lower_transition_operator(expr_id, args, None)
    }

    fn lower_transition_operator(
        &mut self,
        expr_id: ExprId,
        args: &[ExprId],
        derivative: Option<&[CanonicalDerivativeAxis]>,
    ) -> JitResult<()> {
        // The fifth operand is `time_tol`, bound to the filter's canonical slot
        // at device construction. Only the four live operands enter the hot path.
        let (expr, delay, rise, fall) = match args {
            [expr] => (*expr, None, None, None),
            [expr, delay] => (*expr, Some(*delay), None, None),
            [expr, delay, rise] => (*expr, Some(*delay), Some(*rise), None),
            [expr, delay, rise, fall] | [expr, delay, rise, fall, _] => {
                (*expr, Some(*delay), Some(*rise), Some(*fall))
            }
            _ => {
                return Err(self.unsupported(format!(
                    "analog operator transition expects one to five operands, found {}",
                    args.len()
                )));
            }
        };
        let Some(slot) = self.limits.canonical_transition_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator transition expression {expr_id} filter slot"
            )));
        };
        self.lower(expr)?;
        if let Some(axes) = derivative {
            // Preserve the primal branch and apply its local gain to the
            // requested input derivative, at every order.
            self.lower_mixed_derivative(expr, axes)?;
        }
        if let Some(delay) = delay {
            self.lower(delay)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        if let Some(rise) = rise {
            self.lower(rise)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        if let Some(fall) = fall {
            self.lower(fall)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        require_stack(
            self.model.clone(),
            self.entry_kind,
            "canonical transition",
            self.depth,
            if derivative.is_some() { 5 } else { 4 },
        )?;
        self.depth -= if derivative.is_some() { 4 } else { 3 };
        self.ops.push(if derivative.is_some() {
            NativeOp::TransitionStateDerivative(slot)
        } else {
            NativeOp::TransitionState(slot)
        });
        Ok(())
    }

    fn lower_slew_call(&mut self, expr_id: ExprId, args: &[ExprId]) -> JitResult<()> {
        let (expr, max_rise, max_fall) = match args {
            [expr] => (*expr, None, None),
            [expr, max_rise] => (*expr, Some(*max_rise), None),
            [expr, max_rise, max_fall] => (*expr, Some(*max_rise), Some(*max_fall)),
            _ => {
                return Err(self.unsupported(format!(
                    "analog operator slew expects one to three operands, found {}",
                    args.len()
                )));
            }
        };
        self.lower_slew_operator(expr_id, expr, max_rise, max_fall)
    }

    fn lower_slew_operator(
        &mut self,
        expr_id: ExprId,
        expr: ExprId,
        max_rise: Option<ExprId>,
        max_fall: Option<ExprId>,
    ) -> JitResult<()> {
        if max_rise.is_none() && max_fall.is_none() {
            return self.lower(expr);
        }
        let Some(slot) = self.limits.canonical_slew_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator slew expression {expr_id} filter slot"
            )));
        };
        self.lower(expr)?;
        let max_rise = max_rise.ok_or_else(|| {
            self.unsupported("slew negative rate cannot be authored without a positive rate")
        })?;
        self.lower(max_rise)?;
        if let Some(max_fall) = max_fall {
            self.lower(max_fall)?;
        } else {
            self.lower(max_rise)?;
            self.append_unary(NativeOp::Neg)?;
        }
        require_stack(
            self.model.clone(),
            self.entry_kind,
            "canonical slew",
            self.depth,
            3,
        )?;
        self.depth -= 2;
        self.ops.push(NativeOp::SlewState(slot));
        Ok(())
    }

    fn lower_slew_derivative_operator(
        &mut self,
        expr_id: ExprId,
        expr: ExprId,
        max_rise: Option<ExprId>,
        max_fall: Option<ExprId>,
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        if max_rise.is_none() && max_fall.is_none() {
            return self.lower_mixed_derivative(expr, axes);
        }
        let Some(slot) = self.limits.canonical_slew_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator slew expression {expr_id} derivative filter slot"
            )));
        };
        let max_rise = max_rise.ok_or_else(|| {
            self.unsupported("slew negative rate cannot be authored without a positive rate")
        })?;
        self.lower(expr)?;
        self.lower_mixed_derivative(expr, axes)?;
        self.lower(max_rise)?;
        self.lower_mixed_derivative(max_rise, axes)?;
        if let Some(max_fall) = max_fall {
            self.lower(max_fall)?;
            self.lower_mixed_derivative(max_fall, axes)?;
        } else {
            self.lower(max_rise)?;
            self.append_unary(NativeOp::Neg)?;
            self.lower_mixed_derivative(max_rise, axes)?;
            self.append_unary(NativeOp::Neg)?;
        }
        require_stack(
            self.model.clone(),
            self.entry_kind,
            "canonical slew derivative",
            self.depth,
            6,
        )?;
        self.depth -= 5;
        self.ops.push(NativeOp::SlewStateDerivative(slot));
        Ok(())
    }

    fn lower_absdelay_call(&mut self, expr_id: ExprId, args: &[ExprId]) -> JitResult<()> {
        let (expr, delay, max_delay) = match args {
            [expr, delay] => (*expr, *delay, None),
            [expr, delay, max_delay] => (*expr, *delay, Some(*max_delay)),
            _ => {
                return Err(self.unsupported(format!(
                    "analog operator absdelay expects two or three operands, found {}",
                    args.len()
                )));
            }
        };
        self.lower_absdelay_operator(expr_id, expr, delay, max_delay)
    }

    fn lower_absdelay_operator(
        &mut self,
        expr_id: ExprId,
        expr: ExprId,
        delay: ExprId,
        max_delay: Option<ExprId>,
    ) -> JitResult<()> {
        let Some(slot) = self.limits.canonical_absdelay_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator absdelay expression {expr_id} buffer slot"
            )));
        };
        self.lower(expr)?;
        self.lower(delay)?;
        if let Some(max_delay) = max_delay {
            self.lower(max_delay)?;
            require_stack(
                self.model.clone(),
                self.entry_kind,
                "canonical absdelay with maxdelay",
                self.depth,
                3,
            )?;
            self.depth -= 2;
            self.ops.push(NativeOp::AbsDelayStateMax(slot));
        } else {
            self.pop_binary("canonical absdelay")?;
            self.ops.push(NativeOp::AbsDelayState(slot));
        }
        Ok(())
    }

    fn lower_absdelay_call_derivative(
        &mut self,
        expr_id: ExprId,
        name: &str,
        args: &[ExprId],
        axes: &[CanonicalDerivativeAxis],
    ) -> JitResult<()> {
        self.require_intrinsic_arity_range(name, args, 2, 3)?;
        let (expr, delay, max_delay) = (args[0], args[1], args.get(2).copied());
        if axes.len() > 1 {
            for &axis in axes {
                if !self.expr_derivative_is_zero(delay, axis)? {
                    return self.lower_algebra_derivative(expr_id, axes);
                }
            }
        }
        let Some(slot) = self.limits.canonical_absdelay_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator absdelay derivative expression {expr_id} buffer slot"
            )));
        };
        self.lower(expr)?;
        self.lower_mixed_derivative(expr, axes)?;
        self.lower(delay)?;
        // All timing partials were proved zero above for higher orders. The
        // history and interpolation coefficient belong to the primal site.
        if axes.len() > 1 {
            self.push(NativeOp::Const(0.0))?;
        } else {
            self.lower_mixed_derivative(delay, axes)?;
        }
        if let Some(max_delay) = max_delay {
            self.lower(max_delay)?;
            require_stack(
                self.model.clone(),
                self.entry_kind,
                "canonical absdelay derivative with maxdelay",
                self.depth,
                5,
            )?;
            self.depth -= 4;
            self.push_operator_derivative(
                FramedOperator::AbsDelayMax,
                slot,
                NativeOp::AbsDelayStateDerivativeMax(slot),
            );
        } else {
            require_stack(
                self.model.clone(),
                self.entry_kind,
                "canonical absdelay derivative",
                self.depth,
                4,
            )?;
            self.depth -= 3;
            self.push_operator_derivative(
                FramedOperator::AbsDelay,
                slot,
                NativeOp::AbsDelayStateDerivative(slot),
            );
        }
        Ok(())
    }

    /// All derivative orders use the primal's compiled realization. Both
    /// coefficient vectors and optional epsilon are already in that slot.
    /// Only the first operand is evaluated or differentiated at runtime.
    fn laplace_slot(&self, expr_id: ExprId, name: &str, args: &[ExprId]) -> JitResult<usize> {
        self.require_intrinsic_arity_range(name, args, 3, 4)?;
        let Some(slot) = self.limits.canonical_laplace_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator laplace expression {expr_id} filter slot"
            )));
        };
        validate_index(
            self.model.clone(),
            "LaplaceState filter",
            slot,
            self.limits.laplace_filter_count,
        )?;
        Ok(slot)
    }

    fn lower_zi_call(&mut self, expr_id: ExprId, args: &[ExprId]) -> JitResult<()> {
        if !(4..=6).contains(&args.len()) {
            return Err(self.unsupported(format!(
                "analog operator zi expects four to six operands, found {}",
                args.len()
            )));
        }
        let expression = self.expression(expr_id)?;
        let name = match &expression.kind {
            HirExprKind::Call { name, .. } => name.to_string(),
            _ => "zi".to_string(),
        };
        let (numerator, denominator) = self.lower_zi_call_definition(&name, args)?;
        self.lower(args[3])?;
        self.lower_optional_zi_constant(args.get(5).copied(), 0.0)?;
        self.lower(args[0])?;
        self.lower_optional_zi_constant(args.get(4).copied(), self.mir.default_transition)?;
        let slot = self.zi_derivative_slot(expr_id)?;
        self.append_zi_state(
            ZiRuntimeLayout {
                filter_id: slot,
                numerator,
                denominator,
                direct_assignment: self.zi_site_is_direct(),
            },
            false,
        )
    }

    fn lower_zi_call_definition(
        &mut self,
        name: &str,
        args: &[ExprId],
    ) -> JitResult<(
        crate::codegen::ZiPolynomialLayout,
        crate::codegen::ZiPolynomialLayout,
    )> {
        let normalized = normalize_intrinsic_name(name);
        let (numerator_roots, denominator_roots) = match normalized.as_str() {
            "zi_zp" => (true, true),
            "zi_zd" => (true, false),
            "zi_np" => (false, true),
            "zi_nd" => (false, false),
            _ => {
                return Err(self.unsupported(format!("unknown canonical Zi operator {name}")));
            }
        };
        let numerator = self.lower_zi_polynomial_arg(args[1], numerator_roots, numerator_roots)?;
        let denominator =
            self.lower_zi_polynomial_arg(args[2], denominator_roots, denominator_roots)?;
        Ok((numerator, denominator))
    }

    fn lower_zi_polynomial_arg(
        &mut self,
        argument: ExprId,
        roots: bool,
        allow_null: bool,
    ) -> JitResult<crate::codegen::ZiPolynomialLayout> {
        let expression = self.expression(argument)?;
        let elements = match &expression.kind {
            HirExprKind::NullArgument if allow_null => Vec::new(),
            HirExprKind::NullArgument => {
                return Err(JitError::InvalidCanonicalIr {
                    model: self.model.clone(),
                    detail: format!(
                        "Zi expression {argument} uses a null argument where the LRM does not authorize one"
                    )
                    .into(),
                });
            }
            HirExprKind::ArrayLiteral { elements, .. } => elements.clone(),
            _ => vec![argument],
        };
        self.lower_zi_polynomial_elements(&elements, roots)
    }

    fn lower_zi_polynomial_elements(
        &mut self,
        elements: &[ExprId],
        roots: bool,
    ) -> JitResult<crate::codegen::ZiPolynomialLayout> {
        if roots && !elements.len().is_multiple_of(2) {
            return Err(JitError::InvalidCanonicalIr {
                model: self.model.clone(),
                detail: format!(
                    "Zi pole/zero definition requires real/imaginary pairs, got {} scalar value(s)",
                    elements.len()
                )
                .into(),
            });
        }
        for element in elements {
            if matches!(self.expression(*element)?.kind, HirExprKind::NullArgument) {
                return Err(JitError::InvalidCanonicalIr {
                    model: self.model.clone(),
                    detail: "null values are not permitted inside a Zi vector literal".into(),
                });
            }
            self.lower(*element)?;
        }
        Ok(if roots {
            crate::codegen::ZiPolynomialLayout::Roots {
                len: elements.len() / 2,
            }
        } else {
            crate::codegen::ZiPolynomialLayout::Coefficients {
                len: elements.len(),
            }
        })
    }

    fn lower_optional_zi_constant(
        &mut self,
        expression: Option<ExprId>,
        default: f64,
    ) -> JitResult<()> {
        match expression {
            Some(expression)
                if matches!(self.expression(expression)?.kind, HirExprKind::NullArgument) =>
            {
                Err(JitError::InvalidCanonicalIr {
                    model: self.model.clone(),
                    detail: "Zi period/transition/t0 arguments may not be null".into(),
                })
            }
            Some(expression) => self.lower(expression),
            None => self.push(NativeOp::Const(default)),
        }
    }

    fn zi_site_is_direct(&self) -> bool {
        entry_kind_has_direct_zi_assignment(self.entry_kind)
    }

    fn append_zi_state(&mut self, layout: ZiRuntimeLayout, derivative: bool) -> JitResult<()> {
        let operands =
            layout
                .validate_operand_budget()
                .map_err(|error| JitError::InvalidCanonicalIr {
                    model: self.model.clone(),
                    detail: error.to_string().into(),
                })?;
        require_stack(
            self.model.clone(),
            self.entry_kind,
            "canonical Zi state",
            self.depth,
            operands,
        )?;
        self.depth -= operands - 1;
        self.ops.push(if derivative {
            NativeOp::ZiStateDerivative(layout)
        } else {
            NativeOp::ZiState(layout)
        });
        Ok(())
    }

    fn lower_cross_call(&mut self, expr_id: ExprId, args: &[ExprId]) -> JitResult<()> {
        let (expr, direction, time_tol, expr_tol, enable) = match args {
            [expr] => (*expr, None, None, None, None),
            [expr, direction] => (*expr, Some(*direction), None, None, None),
            [expr, direction, time_tol] => (*expr, Some(*direction), Some(*time_tol), None, None),
            [expr, direction, time_tol, expr_tol] => (
                *expr,
                Some(*direction),
                Some(*time_tol),
                Some(*expr_tol),
                None,
            ),
            [expr, direction, time_tol, expr_tol, enable] => (
                *expr,
                Some(*direction),
                Some(*time_tol),
                Some(*expr_tol),
                Some(*enable),
            ),
            _ => {
                return Err(self.unsupported(format!(
                    "analog operator cross expects one to five operands, found {}",
                    args.len()
                )));
            }
        };
        let direction = match direction {
            Some(id) if matches!(&self.expression(id)?.kind, HirExprKind::NullArgument) => None,
            direction => direction,
        };
        let time_tol = match time_tol {
            Some(id) if matches!(&self.expression(id)?.kind, HirExprKind::NullArgument) => None,
            time_tol => time_tol,
        };
        let expr_tol = match expr_tol {
            Some(id) if matches!(&self.expression(id)?.kind, HirExprKind::NullArgument) => None,
            expr_tol => expr_tol,
        };
        let enable = match enable {
            Some(id) if matches!(&self.expression(id)?.kind, HirExprKind::NullArgument) => None,
            enable => enable,
        };
        let Some(slot) = self.limits.canonical_cross_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator cross expression {expr_id} detector slot"
            )));
        };
        self.lower(expr)?;
        if let Some(direction) = direction {
            self.lower(direction)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        if let Some(time_tol) = time_tol {
            self.lower(time_tol)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        if let Some(expr_tol) = expr_tol {
            self.lower(expr_tol)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        if let Some(enable) = enable {
            self.lower(enable)?;
        } else {
            self.push(NativeOp::Const(1.0))?;
        }
        require_stack(
            self.model.clone(),
            self.entry_kind,
            "canonical cross",
            self.depth,
            5,
        )?;
        self.depth -= 4;
        self.ops.push(NativeOp::CrossState(slot));
        Ok(())
    }

    fn lower_last_crossing_call(&mut self, expr_id: ExprId, args: &[ExprId]) -> JitResult<()> {
        let (expr, direction) = match args {
            [expr] => (*expr, None),
            [expr, direction] => (*expr, Some(*direction)),
            _ => {
                return Err(self.unsupported(format!(
                    "analog operator last_crossing expects one or two operands, found {}",
                    args.len()
                )));
            }
        };
        let Some(slot) = self.limits.canonical_cross_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator last_crossing expression {expr_id} detector slot"
            )));
        };
        self.lower(expr)?;
        if let Some(direction) = direction {
            self.lower(direction)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        self.pop_binary("canonical last_crossing")?;
        self.ops.push(NativeOp::LastCrossingState(slot));
        Ok(())
    }

    fn lower_above_call(&mut self, expr_id: ExprId, args: &[ExprId]) -> JitResult<()> {
        let (expr, time_tol, expr_tol, enable) = match args {
            [expr] => (*expr, None, None, None),
            [expr, time_tol] => (*expr, Some(*time_tol), None, None),
            [expr, time_tol, expr_tol] => (*expr, Some(*time_tol), Some(*expr_tol), None),
            [expr, time_tol, expr_tol, enable] => {
                (*expr, Some(*time_tol), Some(*expr_tol), Some(*enable))
            }
            _ => {
                return Err(self.unsupported(format!(
                    "analog operator above expects one to four operands, found {}",
                    args.len()
                )));
            }
        };
        let time_tol = match time_tol {
            Some(id) if matches!(&self.expression(id)?.kind, HirExprKind::NullArgument) => None,
            time_tol => time_tol,
        };
        let expr_tol = match expr_tol {
            Some(id) if matches!(&self.expression(id)?.kind, HirExprKind::NullArgument) => None,
            expr_tol => expr_tol,
        };
        let enable = match enable {
            Some(id) if matches!(&self.expression(id)?.kind, HirExprKind::NullArgument) => None,
            enable => enable,
        };
        let Some(slot) = self.limits.canonical_above_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator above expression {expr_id} detector slot"
            )));
        };
        self.lower(expr)?;
        if let Some(time_tol) = time_tol {
            self.lower(time_tol)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        if let Some(expr_tol) = expr_tol {
            self.lower(expr_tol)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        if let Some(enable) = enable {
            self.lower(enable)?;
        } else {
            self.push(NativeOp::Const(1.0))?;
        }
        require_stack(
            self.model.clone(),
            self.entry_kind,
            "canonical above",
            self.depth,
            4,
        )?;
        self.depth -= 3;
        self.ops.push(NativeOp::AboveState(slot));
        Ok(())
    }

    fn lower_timer_call(&mut self, expr_id: ExprId, args: &[ExprId]) -> JitResult<()> {
        let (start, period, time_tol, enable) = match args {
            [start] => (*start, None, None, None),
            [start, period] => (*start, Some(*period), None, None),
            [start, period, time_tol] => (*start, Some(*period), Some(*time_tol), None),
            [start, period, time_tol, enable] => {
                (*start, Some(*period), Some(*time_tol), Some(*enable))
            }
            _ => {
                return Err(self.unsupported(format!(
                    "analog operator timer expects one to four operands, found {}",
                    args.len()
                )));
            }
        };
        let period = match period {
            Some(id) if matches!(&self.expression(id)?.kind, HirExprKind::NullArgument) => None,
            period => period,
        };
        let time_tol = match time_tol {
            Some(id) if matches!(&self.expression(id)?.kind, HirExprKind::NullArgument) => None,
            time_tol => time_tol,
        };
        let Some(slot) = self.limits.canonical_timer_slot(expr_id) else {
            return Err(self.unsupported(format!(
                "analog operator timer expression {expr_id} state slot"
            )));
        };
        self.lower(start)?;
        if let Some(period) = period {
            self.lower(period)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        if let Some(time_tol) = time_tol {
            self.lower(time_tol)?;
        } else {
            self.push(NativeOp::Const(0.0))?;
        }
        if let Some(enable) = enable {
            self.lower(enable)?;
        } else {
            self.push(NativeOp::Const(1.0))?;
        }
        require_stack(
            self.model.clone(),
            self.entry_kind,
            "canonical timer",
            self.depth,
            4,
        )?;
        self.depth -= 3;
        self.ops.push(NativeOp::TimerState(slot));
        Ok(())
    }

    fn lower_named_branch_access(&mut self, access: &AccessKind, name: &str) -> JitResult<()> {
        if is_flow_access(access) {
            if let Some(branch_unknown) = self.named_branch_unknown(name) {
                let mapping = self.map_canonical_branch_unknown(usize::from(branch_unknown.id))?;
                self.push(NativeOp::LoadBranchUnknown(mapping.runtime_index))?;
                if mapping.inverted {
                    return self.append_unary(NativeOp::Neg);
                }
                return Ok(());
            }
            return self.lower_prior_named_branch_current(name);
        }

        let branch = self.named_branch(name)?;
        let pos = self.lower_voltage_node_id(branch.pos_node)?;
        let neg = self.lower_voltage_node_id(branch.neg_node)?;
        self.push(NativeOp::LoadVoltage { pos, neg })
    }

    fn lower_prior_named_branch_current(&mut self, name: &str) -> JitResult<()> {
        let branch = self.named_branch(name)?;
        let prior_indices = self.prior_named_branch_current_indices(name, branch);
        let Some((first, rest)) = prior_indices.split_first() else {
            return Err(self.unsupported(format!("named branch current {name}")));
        };

        self.push_prior_current(*first)?;
        for index in rest {
            self.push_prior_current(*index)?;
            self.append_arithmetic("Add")?;
        }
        Ok(())
    }

    fn push_prior_current(&mut self, index: usize) -> JitResult<()> {
        if !self.prior_current_dependencies.contains(&index) {
            self.prior_current_dependencies.push(index);
        }
        self.push(NativeOp::LoadPriorCurrent(index))
    }

    fn prior_named_branch_current_indices(
        &self,
        name: &str,
        branch: &crate::canonical_ir::MirBranch,
    ) -> Vec<usize> {
        let equation_index = usize::from(self.equation_id);
        self.mir
            .equations
            .iter()
            .take(equation_index)
            .enumerate()
            .filter_map(|(index, equation)| {
                (equation.kind == crate::canonical_ir::MirEquationKind::Current
                    && self.equation_contributes_to_named_branch(equation, name, branch))
                .then_some(index)
            })
            .collect()
    }

    fn equation_contributes_to_named_branch(
        &self,
        equation: &crate::canonical_ir::MirEquation,
        name: &str,
        branch: &crate::canonical_ir::MirBranch,
    ) -> bool {
        if equation.branch.declared_name.as_deref() == Some(name) {
            return true;
        }

        equation.branch.pos_node == branch.pos_node
            && equation.branch.neg_node == branch.neg_node
            && self.unique_branch_name_for_endpoints(branch.pos_node, branch.neg_node) == Some(name)
    }

    fn unique_branch_name_for_endpoints(
        &self,
        pos_node: Option<crate::canonical_ir::NodeId>,
        neg_node: Option<crate::canonical_ir::NodeId>,
    ) -> Option<&str> {
        let mut matches = self
            .mir
            .branches
            .iter()
            .filter(|branch| branch.pos_node == pos_node && branch.neg_node == neg_node);
        let first = matches.next()?;
        matches.next().is_none().then_some(first.name.as_str())
    }

    fn lower_intrinsic_call(&mut self, name: &str, args: &[ExprId]) -> JitResult<()> {
        let normalized = normalize_intrinsic_name(name);
        match normalized.as_str() {
            "abs" | "fabs" => {
                self.require_intrinsic_arity(name, args, 1)?;
                self.lower(args[0])?;
                if lower_constant_abs(&mut self.ops) {
                    Ok(())
                } else {
                    self.append_unary(NativeOp::Abs)
                }
            }
            "sqrt" => {
                self.require_intrinsic_arity(name, args, 1)?;
                self.lower(args[0])?;
                if lower_constant_sqrt(&mut self.ops) {
                    Ok(())
                } else {
                    self.append_unary(NativeOp::Sqrt)
                }
            }
            "exp" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Exp),
            // LRM 2.4 section 4.3.2: `ln` is natural, `log` decimal.
            "ln" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Log),
            "log" | "log10" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Log10),
            "sin" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Sin),
            "cos" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Cos),
            "tan" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Tan),
            "sinh" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Sinh),
            "cosh" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Cosh),
            "tanh" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Tanh),
            "asinh" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Asinh),
            "acosh" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Acosh),
            "atanh" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Atanh),
            "expm1" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::ExpM1),
            "ln1p" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Ln1p),
            "limexp" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Limexp),
            "__rspice_limited_exp" => {
                self.lower_unary_math_intrinsic(name, args, UnaryMathOp::LimitedExp)
            }
            "asin" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Asin),
            "acos" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Acos),
            "atan" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Atan),
            "floor" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Floor),
            "ceil" => self.lower_unary_math_intrinsic(name, args, UnaryMathOp::Ceil),
            "pow" => self.lower_binary_math_intrinsic(name, args, BinaryMathOp::Pow),
            "atan2" => self.lower_binary_math_intrinsic(name, args, BinaryMathOp::Atan2),
            "hypot" => self.lower_binary_math_intrinsic(name, args, BinaryMathOp::Hypot),
            "min" => self.lower_extremum_intrinsic(name, args, ExtremumOp::Min),
            "max" => self.lower_extremum_intrinsic(name, args, ExtremumOp::Max),
            "temperature" => {
                self.require_intrinsic_arity(name, args, 0)?;
                self.push(NativeOp::LoadTemperature)
            }
            "vt" | "thermal_vt" => self.lower_thermal_voltage_intrinsic(
                name,
                args,
                NativeOp::LoadThermalVoltage,
                |this, temperature| this.lower(temperature),
            ),
            // `$realtime` is not spelled here. Semantic analysis rewrites it to
            // `$abstime / <module time unit>` while the unit is still in scope,
            // so the name never reaches a lowering route; an arm that answered
            // it would answer in seconds and silently drop the unit. It falls
            // through to the refusal below instead, which is what an
            // unrewritten `$realtime` would mean.
            "abstime" => {
                self.require_intrinsic_arity(name, args, 0)?;
                self.push(NativeOp::LoadTime)
            }
            "mfactor" => {
                self.require_intrinsic_arity(name, args, 0)?;
                self.push(NativeOp::LoadMfactor)
            }
            "simparam" => {
                self.lower_simparam_action(name, args, false, |this, fallback| this.lower(fallback))
            }
            "param_given" => self.lower_param_given_intrinsic(name, args),
            "port_connected" => self.lower_port_connected_intrinsic(name, args),
            "analysis" => self.lower_analysis_intrinsic(name, args),
            "white_noise" => self.lower_white_noise_intrinsic(name, args),
            "flicker_noise" => self.lower_flicker_noise_intrinsic(name, args),
            "noise_table" | "noise_table_log" => self.lower_noise_table_intrinsic(name, args),
            SYSTEM_CALL_INTRINSIC => {
                let Some((site, operands)) = args.split_first() else {
                    return Err(self.unsupported("a system-function call without its site"));
                };
                let site = self.system_site(*site)?;
                for &operand in operands {
                    self.lower(operand)?;
                }
                let count = u16::try_from(operands.len())
                    .map_err(|_| self.unsupported("a system-function call's operands"))?;
                if count == 0 {
                    self.push(NativeOp::SystemCall {
                        site,
                        operands: count,
                    })
                } else {
                    require_stack(
                        self.model.clone(),
                        self.entry_kind,
                        "system function",
                        self.depth,
                        operands.len(),
                    )?;
                    self.depth -= operands.len() - 1;
                    self.ops.push(NativeOp::SystemCall {
                        site,
                        operands: count,
                    });
                    Ok(())
                }
            }
            SYSTEM_OUTPUT_INTRINSIC => {
                let [site, index, fallback] = args else {
                    return Err(self.unsupported("a system-function output read's arguments"));
                };
                let site = self.system_site(*site)?;
                let index = self.system_site(*index)?;
                self.lower(*fallback)?;
                self.append_unary(NativeOp::SystemOutput { site, index })
            }
            _ => Err(self.unsupported(format!("intrinsic function '{name}'"))),
        }
    }

    /// A materialized system-function call's site or output index, which
    /// semantic analysis wrote as a literal.
    fn system_site(&self, expr_id: ExprId) -> JitResult<u32> {
        self.constant_number(expr_id)
            .filter(|value| *value >= 0.0 && value.fract() == 0.0 && *value <= f64::from(u32::MAX))
            .map(|value| value as u32)
            .ok_or_else(|| self.unsupported("a system-function site that is not a literal"))
    }

    fn lower_thermal_voltage_intrinsic(
        &mut self,
        name: &str,
        args: &[ExprId],
        default: NativeOp,
        lower_temperature: impl FnOnce(&mut Self, ExprId) -> JitResult<()>,
    ) -> JitResult<()> {
        self.require_intrinsic_arity_range(name, args, 0, 1)?;
        if args.is_empty() {
            return self.push(default);
        }

        lower_temperature(self, args[0])?;
        self.push(NativeOp::LoadThermalVoltagePerKelvin)?;
        self.append_arithmetic("Mul")
    }

    /// Lower the selected simulator value or model fallback. The derivative
    /// routes share this branch so every order follows the same availability.
    fn lower_simparam_action(
        &mut self,
        name: &str,
        args: &[ExprId],
        derivative: bool,
        lower_fallback: impl FnOnce(&mut Self, ExprId) -> JitResult<()>,
    ) -> JitResult<()> {
        self.require_intrinsic_arity_range(name, args, 1, 2)?;
        let query = self.string_literal_argument(name, args[0])?;
        let Some(parameter) = rspice_veriloga_runtime::SimulationParameter::from_name(query) else {
            return if let Some(fallback) = args.get(1) {
                lower_fallback(self, *fallback)
            } else {
                Err(self.unsupported(format!("simulation parameter '{query}' has no fallback")))
            };
        };
        if let Some(fallback) = args.get(1) {
            self.push(NativeOp::LoadSimParamPresent(parameter))?;
            self.push(if derivative {
                NativeOp::Const(0.0)
            } else {
                NativeOp::LoadSimParamValue(parameter)
            })?;
            lower_fallback(self, *fallback)?;
            self.append_ifelse()
        } else {
            self.push(NativeOp::LoadSimParamValue(parameter))?;
            if derivative {
                self.push(NativeOp::Const(0.0))?;
                self.append_checked_value()?;
            }
            Ok(())
        }
    }

    fn lower_param_given_intrinsic(&mut self, name: &str, args: &[ExprId]) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        let parameter_name = self.identifier_argument(name, args[0])?;
        let Some(parameter) = self
            .mir
            .parameters
            .iter()
            .find(|parameter| parameter.name == parameter_name)
        else {
            return Err(self.unsupported(format!(
                "intrinsic function '{name}' parameter {parameter_name}"
            )));
        };
        let index = usize::from(parameter.id);
        validate_index(
            self.model.clone(),
            "canonical $param_given parameter",
            index,
            self.limits.parameter_count,
        )?;
        self.push(NativeOp::LoadParamGiven(index))
    }

    fn lower_port_connected_intrinsic(&mut self, name: &str, args: &[ExprId]) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        let port_name = self.identifier_argument(name, args[0])?;
        let index = self.lower_terminal_node(port_name)?;
        self.push(NativeOp::LoadPortConnected(index))
    }

    /// `analysis(...)`, against a closed set of names.
    ///
    /// A name outside the set becomes a constant false here, where the
    /// generated backend keeps the query and asks the runtime. Both are
    /// defensible for a name no analysis will ever match; they stop agreeing
    /// the moment the runtime learns a name this table has not.
    fn lower_analysis_intrinsic(&mut self, name: &str, args: &[ExprId]) -> JitResult<()> {
        if args.is_empty() {
            return Err(self.unsupported(format!(
                "intrinsic function '{name}' expects at least one argument"
            )));
        }
        for (index, argument) in args.iter().copied().enumerate() {
            let analysis_name = self.string_literal_argument(name, argument)?;
            let analysis_id = rspice_veriloga_runtime::analysis_query_id(&analysis_name);
            if let Some(analysis_id) = analysis_id {
                self.push(NativeOp::Analysis(analysis_id))?;
            } else {
                self.push(NativeOp::Const(0.0))?;
            }
            if index > 0 {
                self.append_logical("Or")?;
            }
        }
        Ok(())
    }

    fn lower_white_noise_intrinsic(&mut self, name: &str, args: &[ExprId]) -> JitResult<()> {
        self.require_intrinsic_arity_range(name, args, 1, 2)?;
        self.push(NativeOp::Const(0.0))
    }

    fn lower_flicker_noise_intrinsic(&mut self, name: &str, args: &[ExprId]) -> JitResult<()> {
        self.require_intrinsic_arity_range(name, args, 2, 3)?;
        self.push(NativeOp::Const(0.0))
    }

    fn lower_noise_table_intrinsic(&mut self, name: &str, args: &[ExprId]) -> JitResult<()> {
        self.require_intrinsic_arity_range(name, args, 1, 2)?;
        self.push(NativeOp::Const(0.0))
    }

    fn lower_unary_math_intrinsic(
        &mut self,
        name: &str,
        args: &[ExprId],
        op: UnaryMathOp,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 1)?;
        self.lower(args[0])?;
        if lower_constant_unary_math(&mut self.ops, op) {
            Ok(())
        } else {
            self.append_unary(NativeOp::UnaryMath(op))
        }
    }

    fn lower_binary_math_intrinsic(
        &mut self,
        name: &str,
        args: &[ExprId],
        op: BinaryMathOp,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 2)?;
        self.lower(args[0])?;
        self.lower(args[1])?;
        self.pop_binary("canonical binary intrinsic")?;
        self.append_binary_math_op(op)
    }

    fn lower_extremum_intrinsic(
        &mut self,
        name: &str,
        args: &[ExprId],
        op: ExtremumOp,
    ) -> JitResult<()> {
        self.require_intrinsic_arity(name, args, 2)?;
        self.lower(args[0])?;
        self.lower(args[1])?;
        self.append_extremum(op)
    }

    fn require_intrinsic_arity(
        &self,
        name: &str,
        args: &[ExprId],
        expected: usize,
    ) -> JitResult<()> {
        if args.len() != expected {
            return Err(self.unsupported(format!(
                "intrinsic function '{name}' expects {expected} argument(s), found {}",
                args.len()
            )));
        }
        Ok(())
    }

    fn require_intrinsic_arity_range(
        &self,
        name: &str,
        args: &[ExprId],
        min: usize,
        max: usize,
    ) -> JitResult<()> {
        if args.len() < min || args.len() > max {
            return Err(self.unsupported(format!(
                "intrinsic function '{name}' expects between {min} and {max} argument(s), found {}",
                args.len()
            )));
        }
        Ok(())
    }

    fn identifier_argument(&self, name: &str, expr_id: ExprId) -> JitResult<&'a str> {
        let expression = self.expression(expr_id)?;
        match &expression.kind {
            HirExprKind::Identifier { name } => Ok(name.as_str()),
            _ => Err(self.unsupported(format!(
                "intrinsic function '{name}' requires identifier argument"
            ))),
        }
    }

    fn string_literal_argument(&self, name: &str, expr_id: ExprId) -> JitResult<&'a str> {
        let expression = self.expression(expr_id)?;
        match &expression.kind {
            HirExprKind::StringLiteral { value } => Ok(value.as_str()),
            _ => Err(self.unsupported(format!(
                "intrinsic function '{name}' requires string literal argument"
            ))),
        }
    }

    fn lower_identifier(&mut self, name: &str) -> JitResult<()> {
        match self.limits.identifier_slot(self.mir, name) {
            Some(NativeIdentifierSlot::Parameter(index)) => {
                validate_index(
                    self.model.clone(),
                    "canonical parameter",
                    index,
                    self.limits.parameter_count,
                )?;
                self.push(NativeOp::LoadParam(index))
            }
            Some(NativeIdentifierSlot::Variable(index)) => {
                validate_index(
                    self.model.clone(),
                    "canonical variable",
                    index,
                    self.limits.variable_count,
                )?;
                self.push(NativeOp::LoadVariable(index))
            }
            None => Err(self.unsupported(format!("identifier {name}"))),
        }
    }

    fn lower_packed_array_access(
        &mut self,
        array: &str,
        validity: Option<&str>,
        word: ExprId,
        packed: &crate::canonical_ir::hir::HirPackedArrayIndex,
    ) -> JitResult<()> {
        let Some((base, len, lower)) = self.resolve_array_variable_range(array)? else {
            return Err(self.unsupported("missing packed input array"));
        };
        let Some(validity) = validity else {
            return Err(self.unsupported("missing packed input validity"));
        };
        let Some((validity_base, validity_len, validity_lower)) =
            self.resolve_array_variable_range(validity)?
        else {
            return Err(self.unsupported("missing packed input validity array"));
        };
        if lower != 0
            || validity_lower != 0
            || len != validity_len
            || packed.layout.chunk_len() != Some(len)
        {
            return Err(self.unsupported("invalid packed input layout"));
        }
        for first in [base, validity_base] {
            validate_range(
                self.model.clone(),
                "canonical packed input range",
                first,
                len,
                self.limits.variable_count,
            )?;
        }
        self.lower(word)?;
        self.lower(packed.bit)?;
        self.ops.push(NativeOp::LoadPackedVariableDyn {
            base,
            validity_base,
            len,
            layout: packed.layout,
        });
        self.depth -= 1;
        Ok(())
    }

    fn lower_array_access(
        &mut self,
        array: &str,
        validity: Option<&str>,
        index: ExprId,
    ) -> JitResult<()> {
        let Some((base, len, lower)) = self.resolve_array_variable_range(array)? else {
            return Err(self.unsupported(format!("array access {array}")));
        };
        validate_range(
            self.model.clone(),
            "canonical array variable range",
            base,
            len,
            self.limits.variable_count,
        )?;
        self.lower(index)?;
        if let Some(validity) = validity {
            let Some((validity_base, validity_len, validity_lower)) =
                self.resolve_array_variable_range(validity)?
            else {
                return Err(self.unsupported("missing discrete validity array"));
            };
            if (len, lower) != (validity_len, validity_lower) {
                return Err(self.unsupported("discrete value and validity array shapes differ"));
            }
            validate_range(
                self.model.clone(),
                "canonical validity array range",
                validity_base,
                len,
                self.limits.variable_count,
            )?;
            self.ops.push(NativeOp::LoadDiscreteVariableDyn {
                base,
                validity_base,
                len,
                lower,
            });
            return Ok(());
        }
        if lower_constant_dynamic_variable_read(&mut self.ops, base, len, lower) {
            return Ok(());
        }
        self.ops
            .push(NativeOp::LoadVariableDyn { base, len, lower });
        Ok(())
    }

    fn resolve_array_variable_range(&self, array: &str) -> JitResult<Option<(usize, usize, i64)>> {
        let prefix = format!("{array}[");
        self.resolve_variable_range_with_affixes(array, &prefix, "]")
    }

    fn lower_array_access_derivative(
        &mut self,
        array: &str,
        index: ExprId,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let Some((base, len, lower)) = self.resolve_array_derivative_variable_range(array, wrt)?
        else {
            return self.push(NativeOp::Const(0.0));
        };
        validate_range(
            self.model.clone(),
            "canonical array derivative variable range",
            base,
            len,
            self.limits.variable_count,
        )?;
        self.lower(index)?;
        if lower_constant_dynamic_variable_read(&mut self.ops, base, len, lower) {
            return Ok(());
        }
        self.ops
            .push(NativeOp::LoadVariableDyn { base, len, lower });
        Ok(())
    }

    fn lower_array_access_second_derivative(
        &mut self,
        array: &str,
        index: ExprId,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<()> {
        let Some((base, len, lower)) =
            self.resolve_array_second_derivative_variable_range(array, first, second)?
        else {
            return self.push(NativeOp::Const(0.0));
        };
        validate_range(
            self.model.clone(),
            "canonical array second-derivative variable range",
            base,
            len,
            self.limits.variable_count,
        )?;
        self.lower(index)?;
        if lower_constant_dynamic_variable_read(&mut self.ops, base, len, lower) {
            return Ok(());
        }
        self.ops
            .push(NativeOp::LoadVariableDyn { base, len, lower });
        Ok(())
    }

    fn resolve_array_derivative_variable_range(
        &self,
        array: &str,
        wrt: CanonicalDerivativeAxis,
    ) -> JitResult<Option<(usize, usize, i64)>> {
        let prefix = format!("{array}[");
        let suffix = format!("]{}", wrt.shadow_suffix());
        self.resolve_variable_range_with_affixes(array, &prefix, &suffix)
    }

    fn resolve_array_second_derivative_variable_range(
        &self,
        array: &str,
        first: CanonicalDerivativeAxis,
        second: CanonicalDerivativeAxis,
    ) -> JitResult<Option<(usize, usize, i64)>> {
        let prefix = format!("{array}[");
        let suffix = format!("]{}{}", first.shadow_suffix(), second.shadow_suffix());
        self.resolve_variable_range_with_affixes(array, &prefix, &suffix)
    }

    fn resolve_variable_range_with_affixes(
        &self,
        array: &str,
        prefix: &str,
        suffix: &str,
    ) -> JitResult<Option<(usize, usize, i64)>> {
        if let Some(declaration) = self.mir.arrays.iter().find(|item| item.name == array) {
            let layout = declaration
                .layout()
                .ok_or_else(|| self.unsupported("invalid array coordinate layout"))?;
            let suffix = suffix.strip_prefix(']').expect("array name suffix");
            let array = self
                .limits
                .identifier_index()
                .and_then(|index| index.array_snapshots.iter().find(|(name, _)| name == array))
                .map_or(array, |(_, snapshot)| snapshot.as_str());
            let name = |offset| {
                format!(
                    "{}{}",
                    crate::array_index::element_name(array, &layout, offset),
                    suffix
                )
            };
            let first = name(0);
            // Use the original slot table to locate the run. The equation's
            // scalar index can separately redirect a literal first element.
            let Some(base) = self
                .limits
                .variable_names
                .iter()
                .position(|item| item == &first)
            else {
                return Ok(None);
            };
            let Some(cells) = self.limits.variable_names.get(base..base + layout.len()) else {
                return Err(self.unsupported("array exceeds runtime variable storage"));
            };
            if cells
                .iter()
                .enumerate()
                .any(|(offset, cell)| cell != &name(offset))
            {
                return Err(self.unsupported("array has non-contiguous runtime variable storage"));
            }
            return Ok(Some((base, layout.len(), declaration.lower)));
        }
        let mut slots = self
            .limits
            .variable_names
            .iter()
            .enumerate()
            .filter_map(|(slot, name)| {
                let text = name.as_str();
                let index = text
                    .strip_prefix(prefix)?
                    .strip_suffix(suffix)?
                    .parse::<i64>()
                    .ok()?;
                Some((index, slot))
            })
            .collect::<Vec<_>>();
        if slots.is_empty() {
            return Ok(None);
        }

        slots.sort_by_key(|(index, _)| *index);
        let lower = slots[0].0;
        let base = slots[0].1;
        for (offset, (logical_index, slot)) in slots.iter().enumerate() {
            let expected_index = lower + offset as i64;
            let expected_slot = base + offset;
            if *logical_index != expected_index || *slot != expected_slot {
                return Err(self.unsupported(format!(
                    "array access {array} with non-contiguous runtime storage"
                )));
            }
        }

        Ok(Some((base, slots.len(), lower)))
    }

    fn lower_branch_access(
        &mut self,
        access: &AccessKind,
        pos: &str,
        neg: Option<&str>,
    ) -> JitResult<()> {
        if !is_flow_access(access) {
            let pos = self.lower_voltage_node(pos)?;
            let neg = neg
                .map(|node| self.lower_voltage_node(node))
                .transpose()?
                .unwrap_or(VoltageNode::Ground);
            return self.push(NativeOp::LoadVoltage { pos, neg });
        }

        if let Some(mapping) = self.resolve_current_branch_runtime_mapping(pos, neg)? {
            self.push(NativeOp::LoadBranchUnknown(mapping.runtime_index))?;
            if mapping.inverted {
                return self.append_unary(NativeOp::Neg);
            }
            return Ok(());
        }

        let pos = self.lower_current_endpoint(pos)?;
        let neg = neg
            .map(|node| self.lower_current_endpoint(node))
            .transpose()?
            .unwrap_or(CURRENT_PAIR_GROUND);

        let Some(pair_index) = current_pair_index_optional(pos, neg, self.limits.terminal_count)
        else {
            if self.lower_prior_current_probe(pos, neg)? {
                return Ok(());
            }
            return Err(current_pair_unrepresentable(self.model.clone(), pos, neg));
        };

        if !self.limits.available_current_pairs.contains(&pair_index) {
            if self.lower_prior_current_probe(pos, neg)? {
                return Ok(());
            }
            return Err(JitError::unsupported_program_op(
                self.model.clone(),
                format!(
                    "canonical branch current terminal pair {} unavailable",
                    format_current_pair(pos, neg)
                ),
            ));
        }
        if !self.current_pair_dependencies.contains(&pair_index) {
            self.current_pair_dependencies.push(pair_index);
        }
        self.push(NativeOp::LoadCurrent(pair_index))
    }

    fn lower_prior_current_probe(&mut self, pos: usize, neg: usize) -> JitResult<bool> {
        let mut matched = 0usize;
        for probe in self
            .limits
            .prior_current_probes
            .iter()
            .filter(|probe| probe.pos == pos && probe.neg == neg)
        {
            self.push_prior_current(probe.current_index)?;
            if probe.inverted {
                self.append_unary(NativeOp::Neg)?;
            }
            if matched > 0 {
                self.append_arithmetic("Add")?;
            }
            matched += 1;
        }
        Ok(matched > 0)
    }

    fn map_canonical_branch_unknown(
        &self,
        canonical_index: usize,
    ) -> JitResult<BranchUnknownRuntimeMapping> {
        if self.limits.canonical_branch_unknown_map.is_empty() {
            validate_index(
                self.model.clone(),
                "canonical branch unknown",
                canonical_index,
                self.limits.branch_unknown_count,
            )?;
            return Ok(BranchUnknownRuntimeMapping {
                runtime_index: canonical_index,
                inverted: false,
            });
        }

        let mapping = self
            .limits
            .canonical_branch_unknown_map
            .get(canonical_index)
            .copied()
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: self.model.clone(),
                detail: format!(
                    "canonical branch unknown {canonical_index} is outside runtime branch map with {} entries",
                    self.limits.canonical_branch_unknown_map.len()
                )
                .into(),
            })?;
        validate_index(
            self.model.clone(),
            "canonical branch unknown runtime slot",
            mapping.runtime_index,
            self.limits.branch_unknown_count,
        )?;
        Ok(mapping)
    }

    fn resolve_current_branch_runtime_mapping(
        &self,
        pos: &str,
        neg: Option<&str>,
    ) -> JitResult<Option<BranchUnknownRuntimeMapping>> {
        if let Some((branch_unknown, reversed)) = self.resolve_current_branch_unknown(pos, neg)? {
            let mapping = self.map_canonical_branch_unknown(branch_unknown)?;
            return Ok(Some(BranchUnknownRuntimeMapping {
                runtime_index: mapping.runtime_index,
                inverted: mapping.inverted ^ reversed,
            }));
        }

        self.resolve_implicit_equation_branch_runtime_mapping(pos, neg)
    }

    fn resolve_implicit_equation_branch_runtime_mapping(
        &self,
        pos: &str,
        neg: Option<&str>,
    ) -> JitResult<Option<BranchUnknownRuntimeMapping>> {
        if !self.limits.canonical_branch_unknown_map.is_empty() {
            return Ok(None);
        }

        let pos = self.branch_endpoint(pos)?;
        let neg = neg
            .map(|node| self.branch_endpoint(node))
            .transpose()?
            .flatten();
        let equation_index = usize::from(self.equation_id);
        let Some(equation) = self.mir.equations.get(equation_index) else {
            return Ok(None);
        };
        if !matches!(
            equation.kind,
            MirEquationKind::Potential | MirEquationKind::Indirect
        ) {
            return Ok(None);
        }

        let same_direction = equation.branch.pos_node == pos && equation.branch.neg_node == neg;
        let opposite_direction = equation.branch.pos_node == neg && equation.branch.neg_node == pos;
        if !same_direction && !opposite_direction {
            return Ok(None);
        }

        let runtime_index = self
            .mir
            .equations
            .iter()
            .take(equation_index)
            .filter(|equation| {
                matches!(
                    equation.kind,
                    MirEquationKind::Potential | MirEquationKind::Indirect
                )
            })
            .count();
        validate_index(
            self.model.clone(),
            "implicit canonical branch unknown runtime slot",
            runtime_index,
            self.limits.branch_unknown_count,
        )?;
        Ok(Some(BranchUnknownRuntimeMapping {
            runtime_index,
            inverted: opposite_direction,
        }))
    }

    fn resolve_current_branch_unknown(
        &self,
        pos: &str,
        neg: Option<&str>,
    ) -> JitResult<Option<(usize, bool)>> {
        let pos = self.branch_endpoint(pos)?;
        let neg = neg
            .map(|node| self.branch_endpoint(node))
            .transpose()?
            .flatten();

        // A probe may appear in any equation, not only in the potential
        // contribution that introduced the unknown. Preserve MIR order so
        // duplicate conditional potential contributions select the same leader
        // unknown as canonical CFG lowering and the generated backend.
        Ok(self.mir.branch_unknowns.iter().find_map(|branch_unknown| {
            if branch_unknown.declared_name.is_some() {
                return None;
            }
            if branch_unknown.pos_node == pos && branch_unknown.neg_node == neg {
                Some((usize::from(branch_unknown.id), false))
            } else if branch_unknown.pos_node == neg && branch_unknown.neg_node == pos {
                Some((usize::from(branch_unknown.id), true))
            } else {
                None
            }
        }))
    }

    fn branch_endpoint(&self, name: &str) -> JitResult<Option<NodeId>> {
        if self.is_ground_node(name) {
            return Ok(None);
        }
        Ok(Some(self.node(name)?.id))
    }

    /// A derivative scale may itself depend on the direction, for example
    /// sqrt(max(1, abs(dx))) in tanh. Freeze the physical scale before AC
    /// replay changes dx, just as we freeze the primal of a ddx readback.
    fn lower_frozen_derivative(
        &mut self,
        emit: impl FnOnce(&mut Self) -> JitResult<()>,
    ) -> JitResult<()> {
        if !self.limits.dynamic_ddx {
            return emit(self);
        }
        self.push(NativeOp::Const(0.0))?;
        emit(self)?;
        self.append_checked_value()
    }

    fn lower_unary(&mut self, op: &str, operand: ExprId) -> JitResult<()> {
        if op == FROZEN_DERIVATIVE_UNARY {
            return self.lower_frozen_derivative(|this| this.lower(operand));
        }
        self.lower(operand)?;
        match op {
            "Pos" => Ok(()),
            "ToInteger" => self.append_unary(NativeOp::IntegerCast),
            "Neg" => {
                if lower_constant_neg(&mut self.ops) {
                    Ok(())
                } else {
                    self.append_unary(NativeOp::Neg)
                }
            }
            "Not" => {
                if lower_constant_logical_not(&mut self.ops) {
                    Ok(())
                } else {
                    self.append_unary(NativeOp::Logical(LogicalOp::Not))
                }
            }
            "BitNot" => {
                self.push(NativeOp::Const(-1.0))?;
                self.append_integer_binary("BitXor")
            }
            _ => Err(self.unsupported(format!("unary operator {op}"))),
        }
    }

    fn lower_binary(&mut self, op: &str, left: ExprId, right: ExprId) -> JitResult<()> {
        self.lower(left)?;
        self.lower(right)?;
        match op {
            "CheckedValue" => self.append_checked_value(),
            "DiscreteValue" => {
                self.pop_binary("discrete value")?;
                self.ops.push(NativeOp::DiscreteValue);
                Ok(())
            }
            "Add" | "Sub" | "Mul" | "Div" => self.append_arithmetic(op),
            "Pow" | "Mod" => self.append_binary_math(op),
            "Eq" | "Ne" | "Lt" | "Le" | "Gt" | "Ge" => self.append_compare(op),
            "And" | "Or" => self.append_logical(op),
            "BitAnd" | "BitOr" | "BitXor" | "Shl" | "Shr" | "IntAdd" | "IntSub" | "IntMul"
            | "IntDiv" | "IntMod" | "IntPow" => self.append_integer_binary(op),
            _ => Err(self.unsupported(format!("binary operator {op}"))),
        }
    }

    fn append_checked_value(&mut self) -> JitResult<()> {
        self.pop_binary("checked derivative")?;
        self.ops.push(NativeOp::CheckedValue);
        Ok(())
    }

    fn append_arithmetic(&mut self, op: &str) -> JitResult<()> {
        self.pop_binary("canonical arithmetic")?;
        let instruction = match op {
            "Add" => Instruction::Add,
            "Sub" => Instruction::Sub,
            "Mul" => Instruction::Mul,
            "Div" => Instruction::Div,
            _ => unreachable!("append_arithmetic only accepts arithmetic operators"),
        };
        if lower_constant_binary_arithmetic(&mut self.ops, &instruction)
            || lower_constant_rhs_arithmetic(&mut self.ops, &instruction)
            || lower_constant_lhs_identity_arithmetic(&mut self.ops, &instruction)
            || lower_constant_lhs_commutative_arithmetic(&mut self.ops, &instruction)
            || lower_constant_lhs_noncommutative_arithmetic(&mut self.ops, &instruction)
            || lower_duplicate_nonfaulting_context_square(&mut self.ops, &instruction)
        {
            return Ok(());
        }
        self.ops.push(arithmetic_op(&instruction));
        Ok(())
    }

    fn append_binary_math(&mut self, op: &str) -> JitResult<()> {
        self.pop_binary("canonical binary math")?;
        let op = match op {
            "Pow" => BinaryMathOp::Pow,
            "Mod" => BinaryMathOp::Mod,
            _ => unreachable!("append_binary_math only accepts binary math operators"),
        };
        self.append_binary_math_op(op)
    }

    fn append_binary_math_op(&mut self, op: BinaryMathOp) -> JitResult<()> {
        if lower_constant_binary_math(&mut self.ops, op)
            || (op == BinaryMathOp::Pow && lower_constant_square_power(&mut self.ops))
            || (op == BinaryMathOp::Pow && lower_constant_identity_power(&mut self.ops))
            || (op == BinaryMathOp::Pow && lower_constant_reciprocal_power(&mut self.ops))
        {
            return Ok(());
        }
        self.ops.push(NativeOp::BinaryMath(op));
        Ok(())
    }

    fn append_extremum(&mut self, op: ExtremumOp) -> JitResult<()> {
        self.pop_binary("canonical extremum")?;
        if lower_constant_binary_extremum(&mut self.ops, op)
            || lower_constant_rhs_extremum(&mut self.ops, op)
            || lower_constant_lhs_extremum(&mut self.ops, op)
        {
            return Ok(());
        }
        self.ops.push(NativeOp::Extremum(op));
        Ok(())
    }

    fn append_compare(&mut self, op: &str) -> JitResult<()> {
        self.pop_binary("canonical comparison")?;
        let op = match op {
            "Gt" => CompareOp::Gt,
            "Lt" => CompareOp::Lt,
            "Ge" => CompareOp::Ge,
            "Le" => CompareOp::Le,
            "Eq" => CompareOp::Eq,
            "Ne" => CompareOp::Ne,
            _ => unreachable!("append_compare only accepts comparison operators"),
        };
        if lower_constant_binary_compare(&mut self.ops, op)
            || (!self.limits.dynamic_ddx
                && (lower_constant_rhs_compare(&mut self.ops, op)
                    || lower_constant_lhs_compare(&mut self.ops, op)))
        {
            return Ok(());
        }
        self.ops.push(NativeOp::Compare(op));
        Ok(())
    }

    fn append_logical(&mut self, op: &str) -> JitResult<()> {
        self.pop_binary("canonical logical")?;
        let op = match op {
            "And" => LogicalOp::And,
            "Or" => LogicalOp::Or,
            _ => unreachable!("append_logical only accepts logical operators"),
        };
        if lower_constant_binary_logical(&mut self.ops, op)
            || lower_dominating_constant_lhs_logical(&mut self.ops, op)
            || lower_constant_rhs_logical(&mut self.ops, op)
            || lower_constant_lhs_logical(&mut self.ops, op)
        {
            return Ok(());
        }
        self.ops.push(NativeOp::Logical(op));
        Ok(())
    }

    fn append_integer_binary(&mut self, op: &str) -> JitResult<()> {
        self.pop_binary("canonical integer binary")?;
        let op = match op {
            "Shl" => IntegerBinaryOp::Shl,
            "Shr" => IntegerBinaryOp::Shr,
            "BitAnd" => IntegerBinaryOp::BitAnd,
            "BitOr" => IntegerBinaryOp::BitOr,
            "BitXor" => IntegerBinaryOp::BitXor,
            "IntAdd" => IntegerBinaryOp::Arithmetic(IntegerArithmeticOperation::Add),
            "IntSub" => IntegerBinaryOp::Arithmetic(IntegerArithmeticOperation::Sub),
            "IntMul" => IntegerBinaryOp::Arithmetic(IntegerArithmeticOperation::Mul),
            "IntDiv" => IntegerBinaryOp::Arithmetic(IntegerArithmeticOperation::Div),
            "IntMod" => IntegerBinaryOp::Arithmetic(IntegerArithmeticOperation::Mod),
            "IntPow" => IntegerBinaryOp::Arithmetic(IntegerArithmeticOperation::Pow),
            _ => unreachable!("append_integer_binary only accepts integer operators"),
        };
        if lower_constant_integer_binary(&mut self.ops, op)
            || lower_constant_rhs_integer_shift(&mut self.ops, op)
            || lower_constant_rhs_integer_bitwise(&mut self.ops, op)
            || lower_constant_lhs_integer_bitwise(&mut self.ops, op)
        {
            return Ok(());
        }
        self.ops.push(NativeOp::IntegerBinary(op));
        Ok(())
    }

    /// See the free [`push_operator_derivative`].
    fn push_operator_derivative(&mut self, operator: FramedOperator, slot: usize, op: NativeOp) {
        push_operator_derivative(
            &mut self.ops,
            self.depth,
            &mut self.max_stack_depth,
            &self.limits,
            operator,
            slot,
            op,
        );
    }

    /// A Laplace filter's derivative of the input derivative on the stack.
    fn append_laplace_derivative(&mut self, slot: usize) -> JitResult<()> {
        if self.limits.framed_column().is_some() {
            require_stack(
                self.model.clone(),
                self.entry_kind,
                "canonical Laplace derivative",
                self.depth,
                1,
            )?;
            self.push_operator_derivative(
                FramedOperator::Laplace,
                slot,
                NativeOp::LaplaceStateDerivative(slot),
            );
            return Ok(());
        }
        self.append_unary(NativeOp::LaplaceStateDerivative(slot))
    }

    fn append_unary(&mut self, op: NativeOp) -> JitResult<()> {
        require_stack(
            self.model.clone(),
            self.entry_kind,
            "canonical unary",
            self.depth,
            1,
        )?;
        if lower_unary_composition(&mut self.ops, op) {
            return Ok(());
        }
        self.ops.push(op);
        Ok(())
    }

    /// Lower the arms of a right-nested chain whose derivative `lower_branch`
    /// takes, as lowering each arm's else-branch in turn would: each arm's
    /// condition and differentiated then-branch, until the chain from an arm
    /// on has a zero derivative (`zero`, from [`chain_suffix_is_zero`]), which
    /// becomes the else-branch constant zero. Returns how many arms were
    /// opened; when that is all of them, the caller lowers the last
    /// else-branch.
    fn lower_chain_arms(
        &mut self,
        arms: &[[ExprId; 3]],
        zero: &[bool],
        mut lower_branch: impl FnMut(&mut Self, ExprId) -> JitResult<()>,
    ) -> JitResult<usize> {
        for (index, [_, condition, then_expr]) in arms.iter().enumerate() {
            // The chain from the first arm on is the expression itself, which
            // the caller has already found non-zero.
            if index > 0 && zero[index] {
                self.push(NativeOp::Const(0.0))?;
                return Ok(index);
            }
            self.lower(*condition)?;
            lower_branch(self, *then_expr)?;
        }
        Ok(arms.len())
    }

    fn append_ifelse(&mut self) -> JitResult<()> {
        require_stack(
            self.model.clone(),
            self.entry_kind,
            "canonical ifelse",
            self.depth,
            3,
        )?;
        self.depth -= 2;
        if lower_constant_ifelse(&mut self.ops) {
            return Ok(());
        }
        self.ops.push(NativeOp::IfElse);
        Ok(())
    }

    fn pop_binary(&mut self, op_name: &'static str) -> JitResult<()> {
        pop_binary_stack(self.model.clone(), self.entry_kind, op_name, self.depth)?;
        self.depth -= 1;
        Ok(())
    }

    fn push(&mut self, op: NativeOp) -> JitResult<()> {
        self.ops.push(op);
        push_stack(&mut self.depth, &mut self.max_stack_depth);
        Ok(())
    }

    fn expression(&self, expr_id: ExprId) -> JitResult<&'a crate::canonical_ir::HirExpression> {
        self.mir
            .expressions
            .get(usize::from(expr_id))
            .filter(|expression| expression.id == expr_id)
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: self.model.clone(),
                detail: format!("canonical expression {expr_id} is outside MIR arena").into(),
            })
    }

    fn lower_voltage_node(&self, name: &str) -> JitResult<VoltageNode> {
        if self.is_ground_node(name) {
            return Ok(VoltageNode::Ground);
        }
        let node = self.node(name)?;
        self.lower_voltage_node_id(Some(node.id))
    }

    fn lower_voltage_node_id(&self, node_id: Option<NodeId>) -> JitResult<VoltageNode> {
        let Some(node_id) = node_id else {
            return Ok(VoltageNode::Ground);
        };
        let node = self.node_by_id(node_id)?;
        let node_index = usize::from(node.id);
        if node.is_external {
            validate_index(
                self.model.clone(),
                "canonical voltage terminal",
                node_index,
                self.limits.terminal_count,
            )?;
            return Ok(VoltageNode::Terminal(node_index));
        }

        let external_count = self.external_node_count();
        let internal_index =
            node_index
                .checked_sub(external_count)
                .ok_or_else(|| JitError::InvalidCanonicalIr {
                    model: self.model.clone(),
                    detail: format!(
                        "canonical internal node {} appears before external nodes",
                        node.name
                    )
                    .into(),
                })?;
        validate_index(
            self.model.clone(),
            "canonical internal voltage",
            internal_index,
            self.limits.internal_node_count,
        )?;
        Ok(VoltageNode::Internal(internal_index))
    }

    fn named_branch(&self, name: &str) -> JitResult<&'a crate::canonical_ir::MirBranch> {
        self.mir
            .branches
            .iter()
            .find(|branch| branch.name.as_str() == name)
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: self.model.clone(),
                detail: format!("canonical branch {name} is outside MIR branch table").into(),
            })
    }

    fn named_branch_unknown(
        &self,
        name: &str,
    ) -> Option<&'a crate::canonical_ir::MirBranchUnknown> {
        self.mir
            .branch_unknowns
            .iter()
            .find(|branch_unknown| branch_unknown.declared_name.as_deref() == Some(name))
    }

    fn lower_terminal_node(&self, name: &str) -> JitResult<usize> {
        let node = self.node(name)?;
        let node_index = usize::from(node.id);
        if !node.is_external {
            return Err(self.unsupported(format!("branch current internal node {name}")));
        }
        validate_index(
            self.model.clone(),
            "canonical current terminal",
            node_index,
            self.limits.terminal_count,
        )?;
        Ok(node_index)
    }

    fn lower_current_endpoint(&self, name: &str) -> JitResult<usize> {
        if self.is_ground_node(name) {
            return Ok(CURRENT_PAIR_GROUND);
        }
        let node = self.node(name)?;
        let node_index = usize::from(node.id);
        if node.is_external {
            validate_index(
                self.model.clone(),
                "canonical current terminal",
                node_index,
                self.limits.terminal_count,
            )?;
            return Ok(node_index);
        }

        let external_count = self.external_node_count();
        let internal_index =
            node_index
                .checked_sub(external_count)
                .ok_or_else(|| JitError::InvalidCanonicalIr {
                    model: self.model.clone(),
                    detail: format!(
                        "canonical internal current node {} appears before external nodes",
                        node.name
                    )
                    .into(),
                })?;
        validate_index(
            self.model.clone(),
            "canonical current internal node",
            internal_index,
            self.limits.internal_node_count,
        )?;
        Ok(self.limits.terminal_count + internal_index)
    }

    fn node(&self, name: &str) -> JitResult<&'a crate::canonical_ir::MirNode> {
        self.mir
            .nodes
            .iter()
            .find(|node| node.name.as_str() == name)
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: self.model.clone(),
                detail: format!("canonical node {name} is outside MIR node arena").into(),
            })
    }

    fn node_by_id(&self, node_id: NodeId) -> JitResult<&'a crate::canonical_ir::MirNode> {
        self.mir
            .nodes
            .get(usize::from(node_id))
            .filter(|node| node.id == node_id)
            .ok_or_else(|| JitError::InvalidCanonicalIr {
                model: self.model.clone(),
                detail: format!("canonical node {node_id} is outside MIR node arena").into(),
            })
    }

    fn is_ground_node(&self, name: &str) -> bool {
        name == "0"
            || self
                .mir
                .ground_nodes
                .iter()
                .any(|node| node.as_str() == name)
    }

    fn external_node_count(&self) -> usize {
        self.mir
            .nodes
            .iter()
            .filter(|node| node.is_external)
            .count()
    }

    fn unsupported(&self, detail: impl Into<String>) -> JitError {
        JitError::unsupported_program_op(
            self.model.clone(),
            format!("expression {}", detail.into()),
        )
    }
}

/// Simulator and connectivity queries do not depend on node potentials or
/// branch currents. Thermal voltage with an explicit argument is handled
/// separately because that argument may depend on either electrical axis.
///
/// `$realtime` is absent for the reason it is absent from the intrinsic
/// lowering: semantic analysis has already rewritten it into `$abstime` over
/// the module time unit, so the name never reaches this classifier.
fn electrically_independent_query(name: &str) -> bool {
    matches!(
        name,
        "temperature"
            | "abstime"
            | "mfactor"
            | "param_given"
            | "port_connected"
            | "analysis"
            | SYSTEM_CALL_INTRINSIC
            | SYSTEM_OUTPUT_INTRINSIC
    )
}

/// [`crate::analog_tasks::SYSTEM_CALL`] and [`crate::analog_tasks::SYSTEM_OUTPUT`]
/// as [`normalize_intrinsic_name`] spells them. Neither varies with the
/// solution.
const SYSTEM_CALL_INTRINSIC: &str = "rspice@system_call";
const SYSTEM_OUTPUT_INTRINSIC: &str = "rspice@system_output";

fn normalize_intrinsic_name(name: &str) -> String {
    name.strip_prefix('$').unwrap_or(name).to_ascii_lowercase()
}

fn is_flow_access(access: &AccessKind) -> bool {
    *access == AccessKind::Flow
}

fn expression_kind_name(kind: &HirExprKind) -> &'static str {
    match kind {
        HirExprKind::Number { .. } => "number",
        HirExprKind::NullArgument => "null argument",
        HirExprKind::StringLiteral { .. } => "string literal",
        HirExprKind::Identifier { .. } => "identifier",
        HirExprKind::SystemFunction { .. } => "system function",
        HirExprKind::Binary { .. } => "binary",
        HirExprKind::Unary { .. } => "unary",
        HirExprKind::ArrayIndex { .. } => "array-index",
        HirExprKind::Conditional { .. } => "conditional",
        HirExprKind::Call { .. } => "call",
        HirExprKind::BranchAccess { .. } => "branch access",
        HirExprKind::NamedBranchAccess { .. } => "named branch access",
        HirExprKind::ArrayAccess { .. } => "array access",
        HirExprKind::ArrayLiteral { .. } => "array literal",
        HirExprKind::AnalogOperator { .. } => "analog operator",
        HirExprKind::NoiseSource { .. } => "noise source",
    }
}

fn limiter_argument_name(argument: HirLimiterArgument) -> &'static str {
    match argument {
        HirLimiterArgument::Proposed => "proposed",
        HirLimiterArgument::Previous => "previous",
    }
}

fn push_stack(depth: &mut usize, max_stack_depth: &mut usize) {
    *depth += 1;
    *max_stack_depth = (*max_stack_depth).max(*depth);
}

fn validate_entry_instruction(
    model: SmolStr,
    entry_kind: EntryKind,
    instruction: &Instruction,
) -> JitResult<()> {
    if matches!(entry_kind, EntryKind::StaticCondition)
        && !is_static_condition_instruction(instruction)
    {
        return Err(JitError::unsupported_program_op(
            model,
            format!("StaticCondition {}", instruction_name(instruction)),
        ));
    }

    if matches!(entry_kind, EntryKind::ParameterDefault)
        && !is_parameter_default_instruction(instruction)
    {
        return Err(JitError::unsupported_program_op(
            model,
            format!("ParameterDefault {}", instruction_name(instruction)),
        ));
    }

    Ok(())
}

fn validate_entry_ops(model: SmolStr, entry_kind: EntryKind, ops: &[NativeOp]) -> JitResult<()> {
    for op in ops {
        let allowed = match entry_kind {
            EntryKind::ParameterDefault => is_parameter_default_op(op),
            EntryKind::StaticCondition => is_static_condition_op(op),
            EntryKind::Assignment
            | EntryKind::StampValue
            | EntryKind::Jacobian
            | EntryKind::ReactiveJacobian => true,
        };

        if !allowed {
            return Err(JitError::unsupported_program_op(
                model,
                format!("{entry_kind:?} {}", native_op_name(op)),
            ));
        }
    }

    Ok(())
}

fn is_parameter_default_op(op: &NativeOp) -> bool {
    matches!(
        op,
        NativeOp::Const(_)
            | NativeOp::SaveTop
            | NativeOp::Recall(_)
            | NativeOp::LoadParam(_)
            | NativeOp::LoadParamGiven(_)
            | NativeOp::LoadPortConnected(_)
            | NativeOp::LoadTemperature
            | NativeOp::LoadThermalVoltage
            | NativeOp::LoadThermalVoltagePerKelvin
            | NativeOp::LoadMfactor
            | NativeOp::LoadSimParamValue(_)
            | NativeOp::LoadSimParamPresent(_)
            | NativeOp::Add
            | NativeOp::Sub
            | NativeOp::Mul
            | NativeOp::Div
            | NativeOp::AddConst(_)
            | NativeOp::SubConst(_)
            | NativeOp::MulConst(_)
            | NativeOp::DivConst(_)
            | NativeOp::SubFromConst(_)
            | NativeOp::DivFromConst(_)
            | NativeOp::Neg
            | NativeOp::Abs
            | NativeOp::Square
            | NativeOp::Sqrt
            | NativeOp::Compare(_)
            | NativeOp::CompareConst(_, _)
            | NativeOp::Logical(_)
            | NativeOp::LogicalConst(_, _)
            | NativeOp::IfElse
            | NativeOp::Extremum(_)
            | NativeOp::ExtremumConst(_, _)
            | NativeOp::ExtremumConstLhs(_, _)
            | NativeOp::UnaryMath(_)
            | NativeOp::BinaryMath(_)
            | NativeOp::ProductRatio
            | NativeOp::SumProductsDiv(_)
            | NativeOp::CheckedArrayIndex { .. }
            | NativeOp::IntegerCast
            | NativeOp::CheckedValue
            | NativeOp::CheckedTangent
            | NativeOp::DiscreteValue
            | NativeOp::IntegerBinary(_)
            | NativeOp::IntegerShiftConst(_, _)
            | NativeOp::IntegerBinaryConst(_, _)
    )
}

fn is_static_condition_op(op: &NativeOp) -> bool {
    is_parameter_default_op(op)
        || matches!(
            op,
            NativeOp::LoadVariable(_) | NativeOp::LoadVariableDyn { .. } | NativeOp::Analysis(_)
        )
}

pub(crate) fn native_op_name(op: &NativeOp) -> &'static str {
    match op {
        NativeOp::AnalogTasksEnabled => "AnalogTasksEnabled",
        NativeOp::AnalogTaskGuard => "AnalogTaskGuard",
        NativeOp::AnalogFinish(_) => "AnalogFinish",
        NativeOp::AnalogOutput { .. } => "AnalogOutput",
        NativeOp::RecordAnalogCounter => "RecordAnalogCounter",
        NativeOp::SystemCall { .. } => "SystemCall",
        NativeOp::SystemOutput { .. } => "SystemOutput",
        NativeOp::Const(_) => "Const",
        NativeOp::LoadParam(_) => "LoadParam",
        NativeOp::LoadParamGiven(_) => "LoadParamGiven",
        NativeOp::LoadPortConnected(_) => "LoadPortConnected",
        NativeOp::LoadVoltage { .. } => "LoadVoltage",
        NativeOp::LoadCurrent(_) => "LoadCurrent",
        NativeOp::LoadPriorCurrent(_) => "LoadPriorCurrent",
        NativeOp::LoadInternalVoltage(_) => "LoadInternalVoltage",
        NativeOp::LoadVariable(_) => "LoadVariable",
        NativeOp::LoadFixedGuard(_) => "LoadFixedGuard",
        NativeOp::LoadVariableDyn { .. } => "LoadVariableDyn",
        NativeOp::LoadDiscreteVariableDyn { .. } => "LoadDiscreteVariableDyn",
        NativeOp::LoadPackedVariableDyn { .. } => "LoadPackedVariableDyn",
        NativeOp::LoadBranchUnknown(_) => "LoadBranchUnknown",
        NativeOp::LoadTemperature => "LoadTemperature",
        NativeOp::LoadThermalVoltage => "LoadThermalVoltage",
        NativeOp::LoadThermalVoltagePerKelvin => "LoadThermalVoltagePerKelvin",
        NativeOp::LoadTime => "LoadTime",
        NativeOp::Analysis(_) => "Analysis",
        NativeOp::LoadMfactor => "LoadMfactor",
        NativeOp::LoadSimParamValue(_) => "LoadSimParamValue",
        NativeOp::LoadSimParamPresent(_) => "LoadSimParamPresent",
        NativeOp::Add => "Add",
        NativeOp::Sub => "Sub",
        NativeOp::Mul => "Mul",
        NativeOp::Div => "Div",
        NativeOp::AddConst(_) => "AddConst",
        NativeOp::SubConst(_) => "SubConst",
        NativeOp::MulConst(_) => "MulConst",
        NativeOp::DivConst(_) => "DivConst",
        NativeOp::SubFromConst(_) => "SubFromConst",
        NativeOp::DivFromConst(_) => "DivFromConst",
        NativeOp::Neg => "Neg",
        NativeOp::Abs => "Abs",
        NativeOp::Square => "Square",
        NativeOp::Sqrt => "Sqrt",
        NativeOp::Compare(_) => "Compare",
        NativeOp::CompareConst(_, _) => "CompareConst",
        NativeOp::Logical(_) => "Logical",
        NativeOp::LogicalConst(_, _) => "LogicalConst",
        NativeOp::IfElse => "IfElse",
        NativeOp::Extremum(_) => "Extremum",
        NativeOp::ExtremumConst(_, _) => "ExtremumConst",
        NativeOp::ExtremumConstLhs(_, _) => "ExtremumConstLhs",
        NativeOp::UnaryMath(_) => "UnaryMath",
        NativeOp::BinaryMath(_) => "BinaryMath",
        NativeOp::ProductRatio => "ProductRatio",
        NativeOp::SumProductsDiv(_) => "SumProductsDiv",
        NativeOp::TangentProduct(_) => "TangentProduct",
        NativeOp::TangentCompare(_) => "TangentCompare",
        NativeOp::SaveTop => "SaveTop",
        NativeOp::Recall(_) => "Recall",
        NativeOp::CheckedValue => "CheckedValue",
        NativeOp::CheckedTangent => "CheckedTangent",
        NativeOp::DiscreteValue => "DiscreteValue",
        NativeOp::CheckedArrayIndex { .. } => "CheckedArrayIndex",
        NativeOp::IntegerCast => "IntegerCast",
        NativeOp::IntegerBinary(_) => "IntegerBinary",
        NativeOp::IntegerShiftConst(_, _) => "IntegerShiftConst",
        NativeOp::IntegerBinaryConst(_, _) => "IntegerBinaryConst",
        NativeOp::TableLookup(_) => "TableLookup",
        NativeOp::TableGrid { .. } => "TableGrid",
        NativeOp::TableDerivativeApply(..) => "TableDerivativeApply",
        NativeOp::LimitState(_) => "LimitState",
        NativeOp::LimiterPrevious(_) => "LimiterPrevious",
        NativeOp::LimiterStore(_) => "LimiterStore",
        NativeOp::LaplaceState(_) => "LaplaceState",
        NativeOp::LaplaceStateDerivative(_) => "LaplaceStateDerivative",
        NativeOp::ZiState(_) => "ZiState",
        NativeOp::ZiStateDerivative(_) => "ZiStateDerivative",
        NativeOp::TimerState(_) => "TimerState",
        NativeOp::TransitionState(_) => "TransitionState",
        NativeOp::TransitionStateDerivative(_) => "TransitionStateDerivative",
        NativeOp::SlewState(_) => "SlewState",
        NativeOp::SlewStateDerivative(_) => "SlewStateDerivative",
        NativeOp::AbsDelayState(_) => "AbsDelayState",
        NativeOp::AbsDelayStateMax(_) => "AbsDelayStateMax",
        NativeOp::AbsDelayStateDerivative(_) => "AbsDelayStateDerivative",
        NativeOp::AbsDelayStateDerivativeMax(_) => "AbsDelayStateDerivativeMax",
        NativeOp::AbsDelayStateMixedDerivative(_) => "AbsDelayStateMixedDerivative",
        NativeOp::AbsDelayStateMixedDerivativeMax(_) => "AbsDelayStateMixedDerivativeMax",
        NativeOp::CrossState(_) => "CrossState",
        NativeOp::AboveState(_) => "AboveState",
        NativeOp::LastCrossingState(_) => "LastCrossingState",
        NativeOp::WhiteNoise => "WhiteNoise",
        NativeOp::FlickerNoise => "FlickerNoise",
        NativeOp::DdtState(_) => "DdtState",
        NativeOp::DdtDerivativeState(_) => "DdtDerivativeState",
        NativeOp::IdtState(_) => "IdtState",
        NativeOp::IdtJacobian => "IdtJacobian",
        NativeOp::IdtModState(_) => "IdtModState",
        NativeOp::IdtDerivativeState(_) => "IdtDerivativeState",
        NativeOp::IdtModDerivativeState(_) => "IdtModDerivativeState",
        NativeOp::FramedDerivative { .. } => "FramedDerivative",
        NativeOp::LoadPreludeSlot(_) => "LoadPreludeSlot",
        NativeOp::LoadEvaluationState(_) => "LoadEvaluationState",
        NativeOp::LoadEvaluationStateDyn => "LoadEvaluationStateDyn",
        NativeOp::StorePreludeSlot(_) => "StorePreludeSlot",
        NativeOp::StoreVariable(_) => "StoreVariable",
        NativeOp::SpiceCall(_) => "SpiceCall",
    }
}

fn is_parameter_default_instruction(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::PushConst(_)
            | Instruction::StoreLocal(_)
            | Instruction::LoadLocal(_)
            | Instruction::PushParam(_)
            | Instruction::PushParamGiven(_)
            | Instruction::PushPortConnected(_)
            | Instruction::PushTemperature
            | Instruction::PushVt
            | Instruction::PushVtPerKelvin
            | Instruction::PushMfactor
            | Instruction::PushSimParamValue(_)
            | Instruction::PushSimParamPresent(_)
            | Instruction::Add
            | Instruction::Sub
            | Instruction::Mul
            | Instruction::Div
            | Instruction::Pow
            | Instruction::FnPow
            | Instruction::Atan2
            | Instruction::Hypot
            | Instruction::SumProductsDiv(_)
            | Instruction::Mod
            | Instruction::RemainderQuotient
            | Instruction::ExpTail
            | Instruction::Shl
            | Instruction::Shr
            | Instruction::BitAnd
            | Instruction::BitOr
            | Instruction::IntegerArithmetic(_)
            | Instruction::BitXor
            | Instruction::Neg
            | Instruction::Abs
            | Instruction::Sqrt
            | Instruction::Gt
            | Instruction::Lt
            | Instruction::Ge
            | Instruction::Le
            | Instruction::Eq
            | Instruction::Ne
            | Instruction::And
            | Instruction::Or
            | Instruction::Not
            | Instruction::IfElse
            | Instruction::Min
            | Instruction::Max
            | Instruction::Exp
            | Instruction::Log
            | Instruction::Log10
            | Instruction::Sin
            | Instruction::Cos
            | Instruction::Tan
            | Instruction::Sinh
            | Instruction::Cosh
            | Instruction::Tanh
            | Instruction::Limexp
            | Instruction::LimitedExp
            | Instruction::Asin
            | Instruction::Acos
            | Instruction::Atan
            | Instruction::Asinh
            | Instruction::Acosh
            | Instruction::Atanh
            | Instruction::ExpM1
            | Instruction::Ln1p
            | Instruction::Floor
            | Instruction::Ceil
    )
}

fn is_static_condition_instruction(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::PushConst(_)
            | Instruction::StoreLocal(_)
            | Instruction::LoadLocal(_)
            | Instruction::PushParam(_)
            | Instruction::PushParamGiven(_)
            | Instruction::PushPortConnected(_)
            | Instruction::PushVariable(_)
            | Instruction::PushVariableDyn(_)
            | Instruction::PushTemperature
            | Instruction::PushVt
            | Instruction::PushVtPerKelvin
            | Instruction::PushSimParamValue(_)
            | Instruction::PushSimParamPresent(_)
            | Instruction::PushMfactor
            | Instruction::Analysis(_)
            | Instruction::Add
            | Instruction::Sub
            | Instruction::Mul
            | Instruction::Div
            | Instruction::Pow
            | Instruction::Mod
            | Instruction::RemainderQuotient
            | Instruction::ExpTail
            | Instruction::Shl
            | Instruction::Shr
            | Instruction::BitAnd
            | Instruction::BitOr
            | Instruction::IntegerArithmetic(_)
            | Instruction::BitXor
            | Instruction::Neg
            | Instruction::Abs
            | Instruction::Sqrt
            | Instruction::Exp
            | Instruction::Log
            | Instruction::Log10
            | Instruction::Sin
            | Instruction::Cos
            | Instruction::Tan
            | Instruction::Sinh
            | Instruction::Cosh
            | Instruction::Tanh
            | Instruction::Min
            | Instruction::Max
            | Instruction::Limexp
            | Instruction::LimitedExp
            | Instruction::Asin
            | Instruction::Acos
            | Instruction::Atan
            | Instruction::Asinh
            | Instruction::Acosh
            | Instruction::Atanh
            | Instruction::ExpM1
            | Instruction::Ln1p
            | Instruction::Atan2
            | Instruction::Hypot
            | Instruction::SumProductsDiv(_)
            | Instruction::Floor
            | Instruction::Ceil
            | Instruction::FnPow
            | Instruction::Gt
            | Instruction::Lt
            | Instruction::Ge
            | Instruction::Le
            | Instruction::Eq
            | Instruction::Ne
            | Instruction::And
            | Instruction::Or
            | Instruction::Not
            | Instruction::IfElse
    )
}

fn pop_binary_stack(
    model: SmolStr,
    entry_kind: EntryKind,
    op: &'static str,
    depth: usize,
) -> JitResult<()> {
    require_stack(model, entry_kind, op, depth, 2)
}

/// For a right-nested chain of `arms` ending in `tail`, whether the chain
/// from each arm on has a zero derivative (`is_zero` of every then-branch from
/// there and of `tail`), the tail's own last: one pass from the innermost arm
/// out, where asking each arm's else-branch in turn would walk the chain once
/// per arm.
fn chain_suffix_is_zero(
    arms: &[[ExprId; 3]],
    tail: ExprId,
    mut is_zero: impl FnMut(ExprId) -> JitResult<bool>,
) -> JitResult<Vec<bool>> {
    let mut zero = vec![false; arms.len() + 1];
    zero[arms.len()] = is_zero(tail)?;
    for (index, [_, _, then_expr]) in arms.iter().enumerate().rev() {
        zero[index] = zero[index + 1] && is_zero(*then_expr)?;
    }
    Ok(zero)
}

fn require_stack(
    model: SmolStr,
    entry_kind: EntryKind,
    op: &'static str,
    depth: usize,
    required: usize,
) -> JitResult<()> {
    if depth < required {
        return Err(stack_error(
            model,
            entry_kind,
            format!("{op} requires stack depth {required}, found {depth}"),
        ));
    }

    Ok(())
}

fn validate_index(model: SmolStr, op: &'static str, index: usize, len: usize) -> JitResult<()> {
    if index >= len {
        return Err(JitError::unsupported_program_op(
            model,
            format!("{op} {index}"),
        ));
    }

    Ok(())
}

fn validate_range(
    model: SmolStr,
    op: &'static str,
    base: usize,
    len: usize,
    limit: usize,
) -> JitResult<()> {
    let Some(end) = base.checked_add(len) else {
        return Err(JitError::unsupported_program_op(
            model,
            format!("{op} base {base} length {len} overflows"),
        ));
    };
    if len == 0 || end > limit {
        return Err(JitError::unsupported_program_op(
            model,
            format!("{op} {base}..{end} outside storage length {limit}"),
        ));
    }

    Ok(())
}

fn lower_constant_square_power(ops: &mut Vec<NativeOp>) -> bool {
    let Some(last) = ops.last_mut() else {
        return false;
    };
    if matches!(*last, NativeOp::Const(value) if value.to_bits() == 2.0_f64.to_bits()) {
        *last = NativeOp::Square;
        true
    } else {
        false
    }
}

fn lower_constant_identity_power(ops: &mut Vec<NativeOp>) -> bool {
    let Some(NativeOp::Const(value)) = ops.last() else {
        return false;
    };
    if value.to_bits() != 1.0_f64.to_bits() {
        return false;
    }

    ops.pop();
    true
}

fn lower_constant_reciprocal_power(ops: &mut Vec<NativeOp>) -> bool {
    let Some(NativeOp::Const(value)) = ops.last() else {
        return false;
    };
    if value.to_bits() != (-1.0_f64).to_bits() {
        return false;
    }

    ops.pop();
    ops.push(NativeOp::DivFromConst(1.0));
    true
}

fn lower_constant_binary_math(ops: &mut Vec<NativeOp>, op: BinaryMathOp) -> bool {
    if ops.len() < 2 {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let rhs_index = ops.len() - 1;
    let (NativeOp::Const(left), NativeOp::Const(right)) = (ops[lhs_index], ops[rhs_index]) else {
        return false;
    };
    ops.truncate(lhs_index);
    ops.push(NativeOp::Const(constant_binary_math(op, left, right)));
    true
}

fn lower_constant_integer_binary(ops: &mut Vec<NativeOp>, op: IntegerBinaryOp) -> bool {
    if ops.len() < 2 {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let rhs_index = ops.len() - 1;
    let (NativeOp::Const(left), NativeOp::Const(right)) = (ops[lhs_index], ops[rhs_index]) else {
        return false;
    };
    let Some(value) = constant_integer_binary(op, left, right) else {
        return false;
    };
    ops.truncate(lhs_index);
    ops.push(NativeOp::Const(value));
    true
}

fn lower_constant_rhs_integer_shift(ops: &mut Vec<NativeOp>, op: IntegerBinaryOp) -> bool {
    if !matches!(op, IntegerBinaryOp::Shl | IntegerBinaryOp::Shr) {
        return false;
    }
    let Some(NativeOp::Const(value)) = ops.last().copied() else {
        return false;
    };
    let Some(count) = constant_shift_count(value) else {
        return false;
    };
    ops.pop();
    ops.push(NativeOp::IntegerShiftConst(op, count));
    true
}

fn lower_constant_rhs_integer_bitwise(ops: &mut Vec<NativeOp>, op: IntegerBinaryOp) -> bool {
    if !matches!(
        op,
        IntegerBinaryOp::BitAnd | IntegerBinaryOp::BitOr | IntegerBinaryOp::BitXor
    ) {
        return false;
    }
    let Some(NativeOp::Const(value)) = ops.last().copied() else {
        return false;
    };
    let Ok(rhs) = real_to_integer(value) else {
        return false;
    };
    let rhs = i64::from(rhs);

    ops.pop();
    push_integer_bitwise_const_op(ops, op, rhs);
    true
}

fn lower_constant_lhs_integer_bitwise(ops: &mut Vec<NativeOp>, op: IntegerBinaryOp) -> bool {
    if !matches!(
        op,
        IntegerBinaryOp::BitAnd | IntegerBinaryOp::BitOr | IntegerBinaryOp::BitXor
    ) || ops.len() < 2
    {
        return false;
    }

    let rhs_index = ops.len() - 1;
    if !is_independent_value_push(&ops[rhs_index]) {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let NativeOp::Const(value) = ops[lhs_index] else {
        return false;
    };
    let Ok(value) = real_to_integer(value) else {
        return false;
    };
    ops.remove(lhs_index);
    push_integer_bitwise_const_op(ops, op, i64::from(value));
    true
}

fn push_integer_bitwise_const_op(ops: &mut Vec<NativeOp>, op: IntegerBinaryOp, value: i64) {
    match (op, value) {
        (IntegerBinaryOp::BitAnd, -1)
        | (IntegerBinaryOp::BitOr, 0)
        | (IntegerBinaryOp::BitXor, 0) => ops.push(NativeOp::IntegerCast),
        _ => ops.push(NativeOp::IntegerBinaryConst(op, value)),
    }
}

fn lower_constant_unary_math(ops: &mut Vec<NativeOp>, op: UnaryMathOp) -> bool {
    let Some(NativeOp::Const(value)) = ops.last_mut() else {
        return false;
    };
    *value = constant_unary_math(op, *value);
    true
}

fn lower_constant_dynamic_variable_read(
    ops: &mut Vec<NativeOp>,
    base: usize,
    len: usize,
    lower: i64,
) -> bool {
    let Some(NativeOp::Const(raw_index)) = ops.last_mut() else {
        return false;
    };
    let Some(slot) = constant_dynamic_variable_slot(*raw_index, base, len, lower) else {
        return false;
    };
    *ops.last_mut().expect("constant index op still present") = NativeOp::LoadVariable(slot);
    true
}

fn lower_constant_neg(ops: &mut Vec<NativeOp>) -> bool {
    let Some(NativeOp::Const(value)) = ops.last_mut() else {
        return false;
    };
    *value = f64::from_bits(value.to_bits() ^ 0x8000_0000_0000_0000);
    true
}

fn lower_constant_abs(ops: &mut Vec<NativeOp>) -> bool {
    let Some(NativeOp::Const(value)) = ops.last_mut() else {
        return false;
    };
    *value = f64::from_bits(value.to_bits() & 0x7fff_ffff_ffff_ffff);
    true
}

fn lower_constant_sqrt(ops: &mut Vec<NativeOp>) -> bool {
    let Some(NativeOp::Const(value)) = ops.last_mut() else {
        return false;
    };
    if value.is_nan() || *value < 0.0 {
        return false;
    }
    *value = value.sqrt();
    true
}

fn lower_unary_composition(ops: &mut Vec<NativeOp>, op: NativeOp) -> bool {
    match op {
        NativeOp::Neg => {
            if matches!(ops.last(), Some(NativeOp::Neg)) {
                ops.pop();
                true
            } else {
                false
            }
        }
        NativeOp::Abs => match ops.last_mut() {
            Some(last @ NativeOp::Neg) => {
                *last = NativeOp::Abs;
                true
            }
            Some(NativeOp::Abs) => true,
            _ => false,
        },
        _ => false,
    }
}

fn lower_constant_rhs_arithmetic(ops: &mut Vec<NativeOp>, instruction: &Instruction) -> bool {
    let Some(NativeOp::Const(value)) = ops.last().copied() else {
        return false;
    };
    let is_identity_rhs = match instruction {
        Instruction::Sub => value.to_bits() == 0.0_f64.to_bits(),
        Instruction::Mul | Instruction::Div => value.to_bits() == 1.0_f64.to_bits(),
        _ => false,
    };
    if is_identity_rhs {
        ops.pop();
        return true;
    }
    let op = match instruction {
        Instruction::Add => NativeOp::AddConst(value),
        Instruction::Sub => NativeOp::SubConst(value),
        Instruction::Mul => NativeOp::MulConst(value),
        Instruction::Div => NativeOp::DivConst(value),
        _ => return false,
    };
    ops.pop();
    ops.push(op);
    true
}

fn lower_constant_binary_arithmetic(ops: &mut Vec<NativeOp>, instruction: &Instruction) -> bool {
    if ops.len() < 2 {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let rhs_index = ops.len() - 1;
    let (NativeOp::Const(left), NativeOp::Const(right)) = (ops[lhs_index], ops[rhs_index]) else {
        return false;
    };
    let value = match instruction {
        Instruction::Add => left + right,
        Instruction::Sub => left - right,
        Instruction::Mul => left * right,
        Instruction::Div => left / right,
        _ => return false,
    };
    ops.truncate(lhs_index);
    ops.push(NativeOp::Const(value));
    true
}

fn lower_constant_lhs_noncommutative_arithmetic(
    ops: &mut Vec<NativeOp>,
    instruction: &Instruction,
) -> bool {
    if ops.len() < 2 {
        return false;
    }
    let rhs_index = ops.len() - 1;
    if !is_independent_value_push(&ops[rhs_index]) {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let NativeOp::Const(value) = ops[lhs_index] else {
        return false;
    };
    let op = match instruction {
        Instruction::Sub => NativeOp::SubFromConst(value),
        Instruction::Div => NativeOp::DivFromConst(value),
        _ => return false,
    };
    ops.remove(lhs_index);
    ops.push(op);
    true
}

fn lower_constant_lhs_commutative_arithmetic(
    ops: &mut Vec<NativeOp>,
    instruction: &Instruction,
) -> bool {
    if ops.len() < 2 {
        return false;
    }
    let rhs_index = ops.len() - 1;
    if !is_independent_value_push(&ops[rhs_index]) {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let NativeOp::Const(value) = ops[lhs_index] else {
        return false;
    };
    let op = match instruction {
        Instruction::Add if value.is_finite() => NativeOp::AddConst(value),
        Instruction::Mul if value.is_finite() && value != 0.0 => NativeOp::MulConst(value),
        _ => return false,
    };
    ops.remove(lhs_index);
    ops.push(op);
    true
}

fn lower_constant_lhs_identity_arithmetic(
    ops: &mut Vec<NativeOp>,
    instruction: &Instruction,
) -> bool {
    if !matches!(instruction, Instruction::Mul) || ops.len() < 2 {
        return false;
    }
    let rhs_index = ops.len() - 1;
    if !is_independent_value_push(&ops[rhs_index]) {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let NativeOp::Const(value) = ops[lhs_index] else {
        return false;
    };
    if value.to_bits() != 1.0_f64.to_bits() {
        return false;
    }
    ops.remove(lhs_index);
    true
}

fn lower_duplicate_nonfaulting_context_square(
    ops: &mut Vec<NativeOp>,
    instruction: &Instruction,
) -> bool {
    if !matches!(instruction, Instruction::Mul) || ops.len() < 2 {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let rhs_index = ops.len() - 1;
    let lhs = ops[lhs_index];
    let rhs = ops[rhs_index];
    if lhs != rhs || !is_nonfaulting_context_value_push(&lhs) {
        return false;
    }

    ops.truncate(rhs_index);
    ops.push(NativeOp::Square);
    true
}

fn lower_constant_binary_compare(ops: &mut Vec<NativeOp>, op: CompareOp) -> bool {
    if ops.len() < 2 {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let rhs_index = ops.len() - 1;
    let (NativeOp::Const(left), NativeOp::Const(right)) = (ops[lhs_index], ops[rhs_index]) else {
        return false;
    };
    let value = if constant_compare(op, left, right) {
        1.0
    } else {
        0.0
    };
    ops.truncate(lhs_index);
    ops.push(NativeOp::Const(value));
    true
}

fn lower_constant_rhs_compare(ops: &mut Vec<NativeOp>, op: CompareOp) -> bool {
    let Some(NativeOp::Const(value)) = ops.last().copied() else {
        return false;
    };
    ops.pop();
    ops.push(NativeOp::CompareConst(op, value));
    true
}

fn lower_constant_lhs_compare(ops: &mut Vec<NativeOp>, op: CompareOp) -> bool {
    if ops.len() < 2 {
        return false;
    }
    let rhs_index = ops.len() - 1;
    if !is_independent_value_push(&ops[rhs_index]) {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let NativeOp::Const(value) = ops[lhs_index] else {
        return false;
    };
    ops.remove(lhs_index);
    ops.push(NativeOp::CompareConst(flip_compare_op(op), value));
    true
}

fn lower_constant_binary_logical(ops: &mut Vec<NativeOp>, op: LogicalOp) -> bool {
    if ops.len() < 2 {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let rhs_index = ops.len() - 1;
    let (NativeOp::Const(left), NativeOp::Const(right)) = (ops[lhs_index], ops[rhs_index]) else {
        return false;
    };
    let value = if constant_logical(op, left, right) {
        1.0
    } else {
        0.0
    };
    ops.truncate(lhs_index);
    ops.push(NativeOp::Const(value));
    true
}

fn lower_constant_rhs_extremum(ops: &mut Vec<NativeOp>, op: ExtremumOp) -> bool {
    let Some(NativeOp::Const(value)) = ops.last().copied() else {
        return false;
    };
    ops.pop();
    ops.push(NativeOp::ExtremumConst(op, value));
    true
}

fn lower_constant_lhs_extremum(ops: &mut Vec<NativeOp>, op: ExtremumOp) -> bool {
    if ops.len() < 2 {
        return false;
    }
    let rhs_index = ops.len() - 1;
    if !is_independent_value_push(&ops[rhs_index]) {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let NativeOp::Const(value) = ops[lhs_index] else {
        return false;
    };
    ops.remove(lhs_index);
    ops.push(NativeOp::ExtremumConstLhs(op, value));
    true
}

fn lower_constant_binary_extremum(ops: &mut Vec<NativeOp>, op: ExtremumOp) -> bool {
    let (lhs_index, rhs_index) = match ops.len().checked_sub(2) {
        Some(lhs_index) => (lhs_index, lhs_index + 1),
        None => return false,
    };
    let (NativeOp::Const(left), NativeOp::Const(right)) = (ops[lhs_index], ops[rhs_index]) else {
        return false;
    };
    ops.truncate(lhs_index);
    ops.push(NativeOp::Const(constant_extremum(op, left, right)));
    true
}

fn lower_constant_rhs_logical(ops: &mut Vec<NativeOp>, op: LogicalOp) -> bool {
    let Some(NativeOp::Const(value)) = ops.last().copied() else {
        return false;
    };
    ops.pop();
    ops.push(NativeOp::LogicalConst(op, constant_truthy(value)));
    true
}

fn lower_constant_lhs_logical(ops: &mut Vec<NativeOp>, op: LogicalOp) -> bool {
    if ops.len() < 2 {
        return false;
    }
    let rhs_index = ops.len() - 1;
    if !is_independent_value_push(&ops[rhs_index]) {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let NativeOp::Const(value) = ops[lhs_index] else {
        return false;
    };
    ops.remove(lhs_index);
    ops.push(NativeOp::LogicalConst(op, constant_truthy(value)));
    true
}

fn lower_dominating_constant_lhs_logical(ops: &mut Vec<NativeOp>, op: LogicalOp) -> bool {
    if ops.len() < 2 {
        return false;
    }
    let rhs_index = ops.len() - 1;
    if !is_nonfaulting_context_value_push(&ops[rhs_index]) {
        return false;
    }

    let lhs_index = ops.len() - 2;
    let NativeOp::Const(value) = ops[lhs_index] else {
        return false;
    };
    let lhs_truthy = constant_truthy(value);
    let result = match (op, lhs_truthy) {
        (LogicalOp::And, false) => false,
        (LogicalOp::Or, true) => true,
        _ => return false,
    };

    ops.truncate(lhs_index);
    ops.push(NativeOp::Const(if result { 1.0 } else { 0.0 }));
    true
}

fn lower_constant_logical_not(ops: &mut Vec<NativeOp>) -> bool {
    let Some(NativeOp::Const(value)) = ops.last_mut() else {
        return false;
    };
    *value = if *value == 0.0 { 1.0 } else { 0.0 };
    true
}

fn lower_constant_ifelse(ops: &mut Vec<NativeOp>) -> bool {
    let (condition, then_value, else_value) = match ops.as_slice() {
        [
            ..,
            NativeOp::Const(condition),
            NativeOp::Const(then_value),
            NativeOp::Const(else_value),
        ] => (*condition, *then_value, *else_value),
        _ => return false,
    };
    let selected = if constant_truthy(condition) {
        then_value
    } else {
        else_value
    };
    ops.truncate(ops.len() - 3);
    ops.push(NativeOp::Const(selected));
    true
}

fn constant_truthy(value: f64) -> bool {
    value != 0.0
}

pub(crate) fn constant_compare(op: CompareOp, left: f64, right: f64) -> bool {
    match op {
        CompareOp::Gt => left > right,
        CompareOp::Lt => left < right,
        CompareOp::Ge => left >= right,
        CompareOp::Le => left <= right,
        CompareOp::Eq => left == right,
        CompareOp::Ne => left != right,
    }
}

fn constant_logical(op: LogicalOp, left: f64, right: f64) -> bool {
    match op {
        LogicalOp::And => constant_truthy(left) && constant_truthy(right),
        LogicalOp::Or => constant_truthy(left) || constant_truthy(right),
        LogicalOp::Not => unreachable!("binary logical lowering only accepts and/or"),
    }
}

pub(crate) fn constant_extremum(op: ExtremumOp, left: f64, right: f64) -> f64 {
    match op {
        ExtremumOp::Min => rspice_veriloga_runtime::rspice_min(left, right),
        ExtremumOp::Max => rspice_veriloga_runtime::rspice_max(left, right),
    }
}

pub(crate) fn constant_integer_binary(op: IntegerBinaryOp, left: f64, right: f64) -> Option<f64> {
    integer_binary(runtime_integer_operation(op), left, right).ok()
}

fn constant_shift_count(value: f64) -> Option<u8> {
    u8::try_from(shift_count(value).ok()?).ok()
}

pub(crate) fn runtime_integer_operation(op: IntegerBinaryOp) -> RuntimeIntegerBinaryOperation {
    match op {
        IntegerBinaryOp::Shl => RuntimeIntegerBinaryOperation::Shl,
        IntegerBinaryOp::Shr => RuntimeIntegerBinaryOperation::Shr,
        IntegerBinaryOp::BitAnd => RuntimeIntegerBinaryOperation::BitAnd,
        IntegerBinaryOp::BitOr => RuntimeIntegerBinaryOperation::BitOr,
        IntegerBinaryOp::BitXor => RuntimeIntegerBinaryOperation::BitXor,
        IntegerBinaryOp::Arithmetic(op) => RuntimeIntegerBinaryOperation::Arithmetic(op),
    }
}

pub(crate) fn constant_dynamic_variable_slot(
    raw_index: f64,
    base: usize,
    len: usize,
    lower: i64,
) -> Option<usize> {
    checked_array_slot(raw_index, base, len, lower).ok()
}

fn is_independent_value_push(op: &NativeOp) -> bool {
    !matches!(op, NativeOp::Const(_)) && native_op_stack_effect(op) == (0, 1)
}

fn is_nonfaulting_context_value_push(op: &NativeOp) -> bool {
    matches!(
        op,
        NativeOp::LoadTemperature
            | NativeOp::LoadThermalVoltage
            | NativeOp::LoadThermalVoltagePerKelvin
            | NativeOp::LoadTime
            | NativeOp::Analysis(_)
            | NativeOp::LoadMfactor
    )
}

fn compute_native_max_stack_depth(
    model: SmolStr,
    entry_kind: EntryKind,
    ops: &[NativeOp],
) -> JitResult<usize> {
    let mut depth = 0usize;
    let mut max_stack_depth = 0usize;

    for op in ops {
        let (pops, pushes) = native_op_stack_effect(op);
        if depth < pops {
            return Err(stack_error(
                model.clone(),
                entry_kind,
                format!("optimized native op {op:?} requires stack depth {pops}, found {depth}"),
            ));
        }
        depth = depth - pops + pushes;
        max_stack_depth = max_stack_depth.max(depth);
    }

    if depth != 1 {
        return Err(stack_error(
            model,
            entry_kind,
            format!("optimized native stack depth {depth}, expected 1"),
        ));
    }

    Ok(max_stack_depth)
}

pub(crate) fn native_op_stack_effect(op: &NativeOp) -> (usize, usize) {
    match op {
        NativeOp::SaveTop => (1, 1),
        NativeOp::Recall(_) => (0, 1),
        NativeOp::RecordAnalogCounter => (4, 1),
        NativeOp::SystemCall { operands, .. } => (usize::from(*operands), 1),
        NativeOp::TableGrid { dimensions, .. } => (usize::from(*dimensions), 1),
        NativeOp::SystemOutput { .. } => (1, 1),
        NativeOp::AnalogTasksEnabled => (0, 1),
        NativeOp::AnalogTaskGuard | NativeOp::AnalogFinish(_) => (1, 1),
        NativeOp::AnalogOutput { arguments, .. } => (*arguments, 1),
        NativeOp::Const(_)
        | NativeOp::LoadParam(_)
        | NativeOp::LoadParamGiven(_)
        | NativeOp::LoadPortConnected(_)
        | NativeOp::LoadVoltage { .. }
        | NativeOp::LoadCurrent(_)
        | NativeOp::LoadPriorCurrent(_)
        | NativeOp::LoadInternalVoltage(_)
        | NativeOp::LoadVariable(_)
        | NativeOp::LoadFixedGuard(_)
        | NativeOp::LoadBranchUnknown(_)
        | NativeOp::LoadTemperature
        | NativeOp::LoadThermalVoltage
        | NativeOp::LoadThermalVoltagePerKelvin
        | NativeOp::LoadTime
        | NativeOp::Analysis(_)
        | NativeOp::LoadMfactor
        | NativeOp::LoadSimParamValue(_)
        | NativeOp::LoadSimParamPresent(_)
        | NativeOp::LoadPreludeSlot(_)
        | NativeOp::LoadEvaluationState(_) => (0, 1),

        NativeOp::LoadVariableDyn { .. }
        | NativeOp::LoadDiscreteVariableDyn { .. }
        | NativeOp::LoadEvaluationStateDyn
        | NativeOp::CheckedArrayIndex { .. }
        | NativeOp::AddConst(_)
        | NativeOp::SubConst(_)
        | NativeOp::MulConst(_)
        | NativeOp::DivConst(_)
        | NativeOp::SubFromConst(_)
        | NativeOp::DivFromConst(_)
        | NativeOp::CompareConst(_, _)
        | NativeOp::ExtremumConst(_, _)
        | NativeOp::ExtremumConstLhs(_, _)
        | NativeOp::LogicalConst(_, _)
        | NativeOp::IntegerCast
        | NativeOp::IntegerShiftConst(_, _)
        | NativeOp::IntegerBinaryConst(_, _)
        | NativeOp::Neg
        | NativeOp::Abs
        | NativeOp::Square
        | NativeOp::Sqrt
        | NativeOp::Logical(LogicalOp::Not)
        | NativeOp::UnaryMath(_)
        | NativeOp::TableLookup(_)
        | NativeOp::LimiterPrevious(_)
        | NativeOp::LaplaceState(_)
        | NativeOp::LaplaceStateDerivative(_)
        | NativeOp::WhiteNoise
        | NativeOp::DdtState(_)
        | NativeOp::IdtJacobian
        | NativeOp::StorePreludeSlot(_)
        | NativeOp::StoreVariable(_) => (1, 1),

        NativeOp::ZiState(layout) | NativeOp::ZiStateDerivative(layout) => {
            (layout.operand_count(), 1)
        }

        NativeOp::LoadPackedVariableDyn { .. }
        | NativeOp::Add
        | NativeOp::Sub
        | NativeOp::Mul
        | NativeOp::Div
        | NativeOp::Compare(_)
        | NativeOp::TangentCompare(_)
        | NativeOp::Logical(LogicalOp::And | LogicalOp::Or)
        | NativeOp::Extremum(_)
        | NativeOp::BinaryMath(_)
        | NativeOp::CheckedValue
        | NativeOp::CheckedTangent
        | NativeOp::DiscreteValue
        | NativeOp::IntegerBinary(_)
        | NativeOp::TableDerivativeApply(..)
        | NativeOp::LimiterStore(_)
        | NativeOp::LimitState(_)
        | NativeOp::AbsDelayState(_)
        | NativeOp::LastCrossingState(_)
        | NativeOp::FlickerNoise
        | NativeOp::IdtState(_)
        | NativeOp::DdtDerivativeState(_) => (2, 1),

        NativeOp::SlewState(_)
        | NativeOp::IdtDerivativeState(_)
        | NativeOp::AbsDelayStateMax(_)
        | NativeOp::IfElse => (3, 1),
        NativeOp::TransitionState(_)
        | NativeOp::TimerState(_)
        | NativeOp::AboveState(_)
        | NativeOp::AbsDelayStateMixedDerivative(_)
        | NativeOp::AbsDelayStateDerivative(_)
        | NativeOp::IdtModState(_)
        | NativeOp::ProductRatio => (4, 1),
        NativeOp::SumProductsDiv(terms) => (terms.saturating_mul(2).saturating_add(1), 1),
        NativeOp::TangentProduct(product) => (product.operands(), 1),
        NativeOp::TransitionStateDerivative(_)
        | NativeOp::AbsDelayStateMixedDerivativeMax(_)
        | NativeOp::AbsDelayStateDerivativeMax(_)
        | NativeOp::CrossState(_) => (5, 1),
        NativeOp::SlewStateDerivative(_) | NativeOp::IdtModDerivativeState(_) => (6, 1),
        NativeOp::FramedDerivative { operator, .. } => (operator.operands() + 1, 1),
        NativeOp::SpiceCall(call) => (call.arity(), 1),
    }
}

fn stack_error(model: SmolStr, entry_kind: EntryKind, detail: String) -> JitError {
    JitError::InvalidCanonicalIr {
        model,
        detail: format!("{entry_kind:?} expression stack invalid: {detail}").into(),
    }
}

fn lower_voltage_node(
    model: SmolStr,
    node: usize,
    terminal_count: usize,
    internal_node_count: usize,
) -> JitResult<VoltageNode> {
    if node == crate::expr_converter::GROUND_NODE {
        return Ok(VoltageNode::Ground);
    }

    if node < terminal_count {
        return Ok(VoltageNode::Terminal(node));
    }

    let internal_index = node - terminal_count;
    if internal_index < internal_node_count {
        return Ok(VoltageNode::Internal(internal_index));
    }

    Err(JitError::unsupported_program_op(
        model,
        format!("PushVoltage unified node {node}"),
    ))
}

#[cfg(test)]
fn current_pair_index(
    model: SmolStr,
    pos: usize,
    neg: usize,
    terminal_count: usize,
) -> JitResult<usize> {
    current_pair_index_optional(pos, neg, terminal_count)
        .ok_or_else(|| current_pair_unrepresentable(model, pos, neg))
}

fn current_pair_index_optional(pos: usize, neg: usize, terminal_count: usize) -> Option<usize> {
    terminal_pair_current_index(pos, neg, terminal_count)
}

fn current_pair_unrepresentable(model: SmolStr, pos: usize, neg: usize) -> JitError {
    JitError::unsupported_program_op(
        model,
        format!(
            "PushCurrent terminal pair {}",
            format_current_pair(pos, neg)
        ),
    )
}

fn lower_prior_current_probe(
    ops: &mut Vec<NativeOp>,
    depth: &mut usize,
    max_stack_depth: &mut usize,
    prior_current_dependencies: &mut Vec<usize>,
    probes: &[PriorCurrentProbe],
    pos: usize,
    neg: usize,
) -> JitResult<bool> {
    let mut matched = 0usize;
    for probe in probes
        .iter()
        .filter(|probe| probe.pos == pos && probe.neg == neg)
    {
        if !prior_current_dependencies.contains(&probe.current_index) {
            prior_current_dependencies.push(probe.current_index);
        }
        ops.push(NativeOp::LoadPriorCurrent(probe.current_index));
        push_stack(depth, max_stack_depth);
        if probe.inverted {
            ops.push(NativeOp::Neg);
        }
        if matched > 0 {
            *depth -= 1;
            ops.push(NativeOp::Add);
        }
        matched += 1;
    }
    Ok(matched > 0)
}

fn branch_voltage_derivative(pos: Option<NodeId>, neg: Option<NodeId>, wrt: NodeId) -> f64 {
    let mut value = 0.0;
    if pos == Some(wrt) {
        value += 1.0;
    }
    if neg == Some(wrt) {
        value -= 1.0;
    }
    value
}

pub(crate) fn format_current_pair(pos: usize, neg: usize) -> String {
    format!(
        "{},{}",
        format_current_endpoint(pos),
        format_current_endpoint(neg)
    )
}

fn format_current_endpoint(endpoint: usize) -> String {
    if endpoint == CURRENT_PAIR_GROUND {
        "ground".to_string()
    } else {
        endpoint.to_string()
    }
}

fn instruction_name(instruction: &Instruction) -> &'static str {
    match instruction {
        Instruction::PushConst(_) => "PushConst",
        Instruction::SystemCall { .. } => "SystemCall",
        Instruction::SystemOutput { .. } => "SystemOutput",
        Instruction::PushParam(_) => "PushParam",
        Instruction::PushParamGiven(_) => "PushParamGiven",
        Instruction::PushBranchCurrent(_) => "PushBranchCurrent",
        Instruction::PushVoltage(_, _) => "PushVoltage",
        Instruction::PushCurrent(_, _) => "PushCurrent",
        Instruction::PushInternalVoltage(_) => "PushInternalVoltage",
        Instruction::PushVariable(_) => "PushVariable",
        Instruction::PushVariableDyn(_) => "PushVariableDyn",
        Instruction::PushDiscreteVariableDyn(_) => "PushDiscreteVariableDyn",
        Instruction::PushPackedVariableDyn(_) => "PushPackedVariableDyn",
        Instruction::PushTemperature => "PushTemperature",
        Instruction::PushVt => "PushVt",
        Instruction::PushVtPerKelvin => "PushVtPerKelvin",
        Instruction::PushTime => "PushTime",
        Instruction::PushMfactor => "PushMfactor",
        Instruction::PushSimParamValue(_) => "PushSimParamValue",
        Instruction::PushSimParamPresent(_) => "PushSimParamPresent",
        Instruction::PushPortConnected(_) => "PushPortConnected",
        Instruction::ZiState(_) => "ZiState",
        Instruction::ZiStateDerivative(_) => "ZiStateDerivative",
        Instruction::Add => "Add",
        Instruction::Sub => "Sub",
        Instruction::Mul => "Mul",
        Instruction::Div => "Div",
        Instruction::Pow => "Pow",
        Instruction::Mod => "Mod",
        Instruction::RemainderQuotient => "RemainderQuotient",
        Instruction::ExpTail => "ExpTail",
        Instruction::Shl => "Shl",
        Instruction::Shr => "Shr",
        Instruction::BitAnd => "BitAnd",
        Instruction::BitOr => "BitOr",
        Instruction::BitXor => "BitXor",
        Instruction::CheckedValue => "CheckedValue",
        Instruction::ArrayIndex { .. } => "ArrayIndex",
        Instruction::DiscreteValue => "DiscreteValue",
        Instruction::IntegerArithmetic(_) => "IntegerArithmetic",
        Instruction::Neg => "Neg",
        Instruction::Abs => "Abs",
        Instruction::Sqrt => "Sqrt",
        Instruction::Exp => "Exp",
        Instruction::Log => "Log",
        Instruction::Log10 => "Log10",
        Instruction::Sin => "Sin",
        Instruction::Cos => "Cos",
        Instruction::Tan => "Tan",
        Instruction::Sinh => "Sinh",
        Instruction::Cosh => "Cosh",
        Instruction::Tanh => "Tanh",
        Instruction::Min => "Min",
        Instruction::Max => "Max",
        Instruction::Limexp => "Limexp",
        Instruction::LimitedExp => "LimitedExp",
        Instruction::Asin => "Asin",
        Instruction::Acos => "Acos",
        Instruction::Atan => "Atan",
        Instruction::Asinh => "Asinh",
        Instruction::Acosh => "Acosh",
        Instruction::Atanh => "Atanh",
        Instruction::ExpM1 => "ExpM1",
        Instruction::Ln1p => "Ln1p",
        Instruction::Atan2 => "Atan2",
        Instruction::Hypot => "Hypot",
        Instruction::TangentProduct(_) => "TangentProduct",
        Instruction::SumProductsDiv(_) => "SumProductsDiv",
        Instruction::Floor => "Floor",
        Instruction::Ceil => "Ceil",
        Instruction::FnPow => "FnPow",
        Instruction::Gt => "Gt",
        Instruction::Lt => "Lt",
        Instruction::Ge => "Ge",
        Instruction::Le => "Le",
        Instruction::Eq => "Eq",
        Instruction::Ne => "Ne",
        Instruction::And => "And",
        Instruction::Or => "Or",
        Instruction::Not => "Not",
        Instruction::DdtState(_) => "DdtState",
        Instruction::IdtState(_) => "IdtState",
        Instruction::IdtModState(_) => "IdtModState",
        Instruction::IdtDerivativeState(_) => "IdtDerivativeState",
        Instruction::IdtModDerivativeState(_) => "IdtModDerivativeState",
        Instruction::DdtDerivativeState(_) => "DdtDerivativeState",
        Instruction::RowIntegratedDdt => "RowIntegratedDdt",
        Instruction::RowIntegratedDdtDerivative => "RowIntegratedDdtDerivative",
        Instruction::StoreLocal(_) => "StoreLocal",
        Instruction::LoadLocal(_) => "LoadLocal",
        Instruction::JumpBack(_) => "JumpBack",
        Instruction::IdtJacobian => "IdtJacobian",
        Instruction::TableDerivativeApply(_) => "TableDerivativeApply",
        Instruction::TableHigherDerivativeApply(..) => "TableHigherDerivativeApply",
        Instruction::LimitState(_) => "LimitState",
        Instruction::NamedLimiterPrevious(_) => "NamedLimiterPrevious",
        Instruction::NamedLimiterStore(_) => "NamedLimiterStore",
        Instruction::TableLookup(_) => "TableLookup",
        Instruction::TableGrid { .. } => "TableGrid",
        Instruction::AbsDelayState(_) => "AbsDelayState",
        Instruction::AbsDelayStateMax(_) => "AbsDelayStateMax",
        Instruction::AbsDelayStateDerivative(_) => "AbsDelayStateDerivative",
        Instruction::AbsDelayStateDerivativeMax(_) => "AbsDelayStateDerivativeMax",
        Instruction::AbsDelayStateMixedDerivative(_) => "AbsDelayStateMixedDerivative",
        Instruction::AbsDelayStateMixedDerivativeMax(_) => "AbsDelayStateMixedDerivativeMax",
        Instruction::TransitionState(_) => "TransitionState",
        Instruction::TransitionStateDerivative(_) => "TransitionStateDerivative",
        Instruction::SlewState(_) => "SlewState",
        Instruction::SlewStateDerivative(_) => "SlewStateDerivative",
        Instruction::CrossState(_) => "CrossState",
        Instruction::LastCrossingState(_) => "LastCrossingState",
        Instruction::WhiteNoise => "WhiteNoise",
        Instruction::FlickerNoise => "FlickerNoise",
        Instruction::Analysis(_) => "Analysis",
        Instruction::AboveState(_) => "AboveState",
        Instruction::TimerState(_) => "TimerState",
        Instruction::LaplaceState(_) => "LaplaceState",
        Instruction::IfElse => "IfElse",
        Instruction::JumpIfFalse(_) => "JumpIfFalse",
        Instruction::Jump(_) => "Jump",
        Instruction::LaplaceStateDerivative(_) => "LaplaceStateDerivative",
    }
}

fn compare_op(instruction: &Instruction) -> CompareOp {
    match instruction {
        Instruction::Gt => CompareOp::Gt,
        Instruction::Lt => CompareOp::Lt,
        Instruction::Ge => CompareOp::Ge,
        Instruction::Le => CompareOp::Le,
        Instruction::Eq => CompareOp::Eq,
        Instruction::Ne => CompareOp::Ne,
        _ => unreachable!("comparison lowering only accepts ordered comparison instructions"),
    }
}

fn flip_compare_op(op: CompareOp) -> CompareOp {
    match op {
        CompareOp::Gt => CompareOp::Lt,
        CompareOp::Lt => CompareOp::Gt,
        CompareOp::Ge => CompareOp::Le,
        CompareOp::Le => CompareOp::Ge,
        CompareOp::Eq => CompareOp::Eq,
        CompareOp::Ne => CompareOp::Ne,
    }
}

fn logical_op(instruction: &Instruction) -> LogicalOp {
    match instruction {
        Instruction::And => LogicalOp::And,
        Instruction::Or => LogicalOp::Or,
        _ => unreachable!("logical lowering only accepts binary logical instructions"),
    }
}

fn extremum_op(instruction: &Instruction) -> ExtremumOp {
    match instruction {
        Instruction::Min => ExtremumOp::Min,
        Instruction::Max => ExtremumOp::Max,
        _ => unreachable!("extremum lowering only accepts min/max instructions"),
    }
}

fn arithmetic_op(instruction: &Instruction) -> NativeOp {
    match instruction {
        Instruction::Add => NativeOp::Add,
        Instruction::Sub => NativeOp::Sub,
        Instruction::Mul => NativeOp::Mul,
        Instruction::Div => NativeOp::Div,
        _ => unreachable!("arithmetic lowering only accepts add/sub/mul/div instructions"),
    }
}

fn integer_binary_op(instruction: &Instruction) -> IntegerBinaryOp {
    match instruction {
        Instruction::Shl => IntegerBinaryOp::Shl,
        Instruction::Shr => IntegerBinaryOp::Shr,
        Instruction::BitAnd => IntegerBinaryOp::BitAnd,
        Instruction::BitOr => IntegerBinaryOp::BitOr,
        Instruction::BitXor => IntegerBinaryOp::BitXor,
        Instruction::IntegerArithmetic(op) => IntegerBinaryOp::Arithmetic(*op),
        _ => unreachable!("integer binary lowering only accepts supported integer instructions"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{
        BinaryExpr, BinaryOp, BranchAccess, CallExpr, Expression, NoiseSource, NumberLit,
        PortDirection,
    };
    use crate::canonical_ir::{CanonicalMetadata, HirExprKind, HirModel, MirModel};
    use crate::semantic::{
        AnalyzedContribution, AnalyzedModule, AnalyzedPort, AnalyzedRegion, SymbolTable,
    };
    use crate::source::Span;
    use crate::types::ValueType;
    use crate::{CompilerOptions, VerilogACompiler};
    use std::collections::HashMap;

    #[test]
    fn structured_bytecode_conditionals_preserve_nested_expression_order() {
        use Instruction::{IfElse, Jump, JumpIfFalse, PushConst as C};
        let input = [
            C(1.0),
            JumpIfFalse(6),
            C(0.0),
            JumpIfFalse(2),
            C(2.0),
            Jump(1),
            C(3.0),
            Jump(1),
            C(4.0),
        ];
        assert!(matches!(
            postfix_bytecode(&input).unwrap().as_ref(),
            [C(1.0), C(0.0), C(2.0), C(3.0), IfElse, C(4.0), IfElse]
        ));
        for invalid in [
            vec![Jump(0)],
            vec![JumpIfFalse(usize::MAX)],
            vec![C(0.0), JumpIfFalse(1), C(2.0)],
            vec![C(0.0), JumpIfFalse(2), C(1.0), Jump(usize::MAX)],
            // Inner conditional extends beyond the enclosing true arm.
            vec![
                C(1.0),
                JumpIfFalse(4),
                C(1.0),
                JumpIfFalse(4),
                C(2.0),
                Jump(3),
                C(3.0),
                Jump(1),
                C(4.0),
            ],
        ] {
            assert!(postfix_bytecode(&invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn shared_assignment_values_stay_linear_through_the_postfix_lift() {
        use Instruction::{Add, LoadLocal, PushVariable, StoreLocal};

        let mut instructions = vec![PushVariable(0)];
        for slot in 0..48 {
            instructions.extend([StoreLocal(slot), LoadLocal(slot), LoadLocal(slot), Add]);
        }
        let program = NativeProgram::from_bytecode(
            "shared",
            EntryKind::Assignment,
            &BytecodeProgram { instructions },
            limits(1, 0),
        )
        .unwrap();
        assert_eq!(program.ops().len(), 1 + 3 * 48);
        let ssa = crate::jit::ssa::Program::lower_executable(&program).unwrap();
        assert_eq!(ssa.instructions().len(), 49);
        for sum in &ssa.instructions()[1..] {
            assert_eq!(sum.operands()[0], sum.operands()[1]);
        }
    }

    #[test]
    fn a_saved_operator_evaluates_one_candidate_and_reuses_its_value() {
        use Instruction::{Add, DdtState, LoadLocal, PushVariable, StoreLocal};
        let code = BytecodeProgram {
            instructions: vec![
                PushVariable(0),
                DdtState(0),
                StoreLocal(0),
                LoadLocal(0),
                LoadLocal(0),
                Add,
            ],
        };
        let program =
            NativeProgram::from_bytecode("shared", EntryKind::StampValue, &code, limits(1, 0))
                .unwrap();
        let ssa = crate::jit::ssa::Program::lower_executable(&program).unwrap();
        let ops = ssa.instructions();
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[1].op(), NativeOp::DdtState(0));
        assert_eq!(ops[2].operands()[0], ops[2].operands()[1]);
        assert!(postfix_bytecode(&[DdtState(0), StoreLocal(0), LoadLocal(0)]).is_err());
    }

    #[test]
    fn a_saved_value_cannot_escape_its_conditional_arm() {
        use Instruction::{Jump, JumpIfFalse, LoadLocal, PushConst, StoreLocal};
        let invalid = [
            PushConst(1.0),
            JumpIfFalse(4),
            PushConst(2.0),
            StoreLocal(0),
            LoadLocal(0),
            Jump(1),
            LoadLocal(0),
        ];
        assert!(postfix_bytecode(&invalid).is_err());
        assert!(postfix_bytecode(&[LoadLocal(0)]).is_err());
        assert!(postfix_bytecode(&[StoreLocal(0), LoadLocal(0)]).is_err());
    }

    fn limits(terminal_count: usize, internal_node_count: usize) -> NativeLoweringLimits<'static> {
        NativeLoweringLimits::new(terminal_count, internal_node_count, 8, 8, 8)
            .with_lookup_table_count(8)
    }

    fn assert_f64_matches(actual: f64, expected: f64, context: &str) {
        if expected.is_nan() {
            assert!(
                actual.is_nan(),
                "{context}: expected NaN, got {actual:?} ({:#x})",
                actual.to_bits()
            );
        } else {
            assert_eq!(actual.to_bits(), expected.to_bits(), "{context}");
        }
    }

    #[test]
    fn native_program_dependency_metadata_accepts_matching_loads() {
        let program = NativeProgram {
            ops: vec![
                NativeOp::LoadCurrent(4),
                NativeOp::LoadCurrent(4),
                NativeOp::LoadPriorCurrent(1),
                NativeOp::LoadPriorCurrent(2),
                NativeOp::LoadPriorCurrent(1),
                NativeOp::LoadBranchUnknown(3),
                NativeOp::LoadBranchUnknown(3),
            ],
            max_stack_depth: 5,
            current_pair_dependencies: vec![4],
            prior_current_dependencies: vec![1, 2],
            analog_occurrence_source: None,
            branch_unknown_dependencies: vec![3],
        };

        program
            .validate_dependency_metadata()
            .expect("matching metadata must pass");
    }

    #[test]
    fn native_program_dependency_metadata_rejects_missing_current_load() {
        let program = NativeProgram {
            ops: vec![NativeOp::LoadCurrent(4)],
            max_stack_depth: 1,
            current_pair_dependencies: Vec::new(),
            prior_current_dependencies: Vec::new(),
            analog_occurrence_source: None,
            branch_unknown_dependencies: Vec::new(),
        };

        let err = program
            .validate_dependency_metadata()
            .expect_err("missing current dependency must fail native compile");
        let msg = err.to_string();
        assert!(msg.contains("current-pair dependency metadata mismatch"));
        assert!(msg.contains("recorded []"));
        assert!(msg.contains("op stream requires [4]"));
        assert!(msg.contains("no interpreter fallback"));
    }

    #[test]
    fn native_program_dependency_metadata_rejects_stale_prior_current_load() {
        let program = NativeProgram {
            ops: vec![NativeOp::Const(1.0)],
            max_stack_depth: 1,
            current_pair_dependencies: Vec::new(),
            prior_current_dependencies: vec![0],
            analog_occurrence_source: None,
            branch_unknown_dependencies: Vec::new(),
        };

        let err = program
            .validate_dependency_metadata()
            .expect_err("stale prior-current dependency must fail native compile");
        let msg = err.to_string();
        assert!(msg.contains("prior-current dependency metadata mismatch"));
        assert!(msg.contains("recorded [0]"));
        assert!(msg.contains("op stream requires []"));
        assert!(msg.contains("no interpreter fallback"));
    }

    #[test]
    fn native_program_dependency_metadata_rejects_missing_branch_unknown_load() {
        let program = NativeProgram {
            ops: vec![NativeOp::LoadBranchUnknown(2)],
            max_stack_depth: 1,
            current_pair_dependencies: Vec::new(),
            prior_current_dependencies: Vec::new(),
            analog_occurrence_source: None,
            branch_unknown_dependencies: Vec::new(),
        };

        let err = program
            .validate_dependency_metadata()
            .expect_err("missing branch-unknown dependency must fail native compile");
        let msg = err.to_string();
        assert!(msg.contains("branch-unknown dependency metadata mismatch"));
        assert!(msg.contains("recorded []"));
        assert!(msg.contains("op stream requires [2]"));
        assert!(msg.contains("no interpreter fallback"));
    }

    fn analyzed_two_terminal_hir(module_name: &str, expression: Expression) -> HirModel {
        let span = Span::dummy();
        // One struct cloned into both lowerings, which is how the analyzer
        // itself records an unguarded contribution: the shared site is what
        // pairs the two copies.
        let contribution = AnalyzedContribution {
            equation_abstol: None,
            branch: "p,n".into(),
            declared_branch: None,
            is_current: true,
            indirect: false,
            expression,
            site: crate::semantic::AnalogSiteId(0),
            expression_guard: crate::semantic::AnalogSiteGuard::None,
            expr_type: ValueType::Real,
            span,
            members: Vec::new(),
        };
        let analyzed = AnalyzedModule {
            elaboration_warnings: Vec::new(),
            coupled_laplace_sites: Default::default(),
            physical_nodes: Default::default(),
            hierarchical_connections: false,
            name: module_name.into(),
            default_transition: 1.0e-9,
            default_discipline: None,
            qualified_disciplines: None,
            noise_process_count: 0,
            ac_stimuli: Default::default(),
            noise_file_error: None,
            table_resources: None,
            noise_branches: Default::default(),
            ports: vec![
                AnalyzedPort {
                    name: "p".into(),
                    direction: PortDirection::Inout,
                    discipline: "electrical".into(),
                    nature_potential: Some("voltage".into()),
                    nature_flow: Some("current".into()),
                    supply_sensitivity: None,
                    ground_sensitivity: None,
                    coerced_from_input: false,
                    floating_output: false,
                },
                AnalyzedPort {
                    name: "n".into(),
                    direction: PortDirection::Inout,
                    discipline: "electrical".into(),
                    nature_potential: Some("voltage".into()),
                    nature_flow: Some("current".into()),
                    supply_sensitivity: None,
                    ground_sensitivity: None,
                    coerced_from_input: false,
                    floating_output: false,
                },
            ],
            formal_ports: ["p", "n"]
                .into_iter()
                .enumerate()
                .map(|(lane, name)| crate::semantic::AnalyzedFormalPort {
                    name: name.into(),
                    domain: crate::disciplines::Domain::Continuous,
                    bounds: None,
                    lanes: vec![lane],
                })
                .collect(),
            parameters: Vec::new(),
            parameter_locals: Default::default(),
            param_aliases: Vec::new(),
            variables: Vec::new(),
            event_state_variables: Vec::new(),
            analog_system_calls: Vec::new(),
            placed_variables: Default::default(),
            switch_branch_variables: Vec::new(),
            private_switches: Vec::new(),
            branches: Vec::new(),
            contributions: vec![contribution.clone()],
            statements: Vec::new(),
            prologue_statements: Vec::new(),
            body: vec![AnalyzedRegion::Contribution(contribution)],
            analog_site_count: 1,
            internal_nodes: Vec::new(),
            connected_tolerances: Default::default(),
            ground_nodes: Vec::new(),
            external_leaves: Vec::new(),
            hoisted_ports: Vec::new(),
            node_aliases: Vec::new(),
            arrays: HashMap::new(),
            symbol_table: SymbolTable::new(),
            digital: Default::default(),
            discrete_inputs: Vec::new(),
            discrete_reads: Vec::new(),
            discrete_bindings: Default::default(),
            discrete_selections: Vec::new(),
            discrete_edges: Vec::new(),
            analog_drivers: Vec::new(),
            discrete_event_reads: Vec::new(),
            discrete_event_captures: Vec::new(),
        };
        let metadata = CanonicalMetadata::for_source("fixture", module_name);
        HirModel::from_analyzed_module(&metadata, &analyzed)
    }

    fn analyzed_two_terminal_mir(module_name: &str, expression: Expression) -> MirModel {
        let hir = analyzed_two_terminal_hir(module_name, expression);
        MirModel::from_hir(&hir).expect("lower explicit canonical HIR to MIR")
    }

    fn number(value: f64, raw: &str) -> Expression {
        Expression::Number(NumberLit {
            value,
            raw: raw.into(),
            span: Span::dummy(),
        })
    }

    fn voltage_expr() -> Expression {
        Expression::BranchAccess(BranchAccess::Nodes {
            pos_indices: Vec::new(),
            neg_indices: Vec::new(),
            access: "V".into(),
            kind: Some(AccessKind::Potential),
            pos: "p".into(),
            neg: Some("n".into()),
            span: Span::dummy(),
        })
    }

    fn intrinsic_call(name: &str, args: Vec<Expression>) -> Expression {
        Expression::Call(CallExpr {
            resolved_builtin: false,
            name: name.into(),
            args,
            span: Span::dummy(),
        })
    }

    fn unary_math_count(program: &NativeProgram, expected: UnaryMathOp) -> usize {
        program
            .ops()
            .iter()
            .filter(|op| matches!(op, NativeOp::UnaryMath(op) if *op == expected))
            .count()
    }

    fn explicit_noise_sources_mir() -> MirModel {
        let span = Span::dummy();
        analyzed_two_terminal_mir(
            "mir_explicit_noise_sources",
            Expression::Binary(BinaryExpr {
                op: BinaryOp::Add,
                left: Box::new(Expression::Binary(BinaryExpr {
                    op: BinaryOp::Add,
                    left: Box::new(Expression::NoiseSource(NoiseSource::White {
                        process_id: Some(0),
                        power: Box::new(number(1.0, "1.0")),
                        name: Some("white".into()),
                        span,
                    })),
                    right: Box::new(Expression::NoiseSource(NoiseSource::Flicker {
                        process_id: Some(1),
                        power: Box::new(number(2.0, "2.0")),
                        exponent: Box::new(number(1.0, "1.0")),
                        name: Some("flicker".into()),
                        span,
                    })),
                    span,
                })),
                right: Box::new(Expression::NoiseSource(NoiseSource::Table {
                    process_id: Some(2),
                    data: vec![number(1.0, "1.0"), number(1.0e-18, "1.0e-18")],
                    log_interp: false,
                    name: Some("table".into()),
                    span,
                })),
                span,
            }),
        )
    }

    #[test]
    fn lowers_supported_stack_program_to_native_expr_ops() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushVoltage(0, 1),
                Instruction::PushParam(0),
                Instruction::Div,
                Instruction::PushConst(2.0),
                Instruction::Mul,
            ],
        };

        let lowered =
            NativeProgram::from_bytecode("res", EntryKind::StampValue, &program, limits(2, 0))
                .expect("lower supported program");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::LoadParam(0),
                NativeOp::Div,
                NativeOp::MulConst(2.0),
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_simple_mir_equation_expression_to_native_program() {
        let source = r#"
module mir_res(p, n);
  inout p, n;
  electrical p, n;
  parameter real r = 2.0;
  analog begin
    I(p, n) <+ V(p, n) / r;
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_res",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 1, 0, 0),
        )
        .expect("lower MIR equation to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::LoadParam(0),
                NativeOp::Div,
            ]
        );
        assert_eq!(program.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_typed_named_limiter_with_previous_state_and_candidate_publish() {
        let source = r#"
module native_typed_limit(p, n);
  inout p, n;
  electrical p, n;
  analog function real trunc_ev;
    input proposed, previous, upper;
    real proposed, previous, upper;
    begin
      if (proposed > previous + upper)
        trunc_ev = previous + upper;
      else
        trunc_ev = proposed;
    end
  endfunction
  analog I(p, n) <+ $limit(V(p, n), "trunc_ev", "typed", -1.0, 0.7);
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile named limiter canonical IR");
        let equation = &artifact.mir.equations[0];
        let limiter = artifact
            .mir
            .expressions
            .iter()
            .find(|expression| {
                matches!(
                    expression.kind,
                    HirExprKind::AnalogOperator {
                        op: HirAnalogOperator::Limit { .. }
                    }
                )
            })
            .expect("named limiter MIR expression");
        let bytecode = BytecodeProgram {
            instructions: vec![
                Instruction::PushConst(0.0),
                Instruction::PushConst(0.7),
                Instruction::LimitState(3),
            ],
        };
        let slots = canonical_state_slots_for_expression(
            "native_typed_limit".into(),
            &artifact.mir,
            equation.expression.id,
            &bytecode,
            CanonicalStateOperator::Limit,
        )
        .expect("map named limiter to compiled state slot");
        assert_eq!(slots, vec![(limiter.id, 3)]);

        let program = NativeProgram::from_mir_equation(
            "native_typed_limit",
            EntryKind::StampValue,
            &artifact.mir,
            equation.id,
            NativeLoweringLimits::new(2, 0, 0, 0, 0).with_canonical_limit_slots(&slots),
        )
        .expect("lower named limiter MIR to native ops");

        assert!(
            program.ops().contains(&NativeOp::LimiterPrevious(3)),
            "candidate must read the previous Newton value: {:?}",
            program.ops()
        );
        assert_eq!(
            program.ops().last(),
            Some(&NativeOp::LimiterStore(3)),
            "candidate publication must be the final limiter operation"
        );
        assert!(
            !program
                .ops()
                .iter()
                .any(|op| matches!(op, NativeOp::LimitState(_))),
            "a named limiter candidate is not a legacy step limit"
        );
    }

    #[test]
    fn named_limiter_jacobian_uses_oriented_proposed_expression() {
        let source = r#"
module native_affine_limit(p, n);
  inout p, n;
  electrical p, n;
  analog function real force_value;
    input proposed, previous, forced;
    real proposed, previous, forced;
    begin
      force_value = forced;
    end
  endfunction
  analog I(p, n) <+ $limit(V(p, n), "force_value", "typed", -1.0, 0.1);
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile affine named limiter canonical IR");
        let equation = &artifact.mir.equations[0];

        let positive = NativeProgram::from_mir_derivative(
            "native_affine_limit",
            EntryKind::Jacobian,
            &artifact.mir,
            equation.id,
            CanonicalDerivativeAxis::Node(NodeId::new(0)),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower positive-node limiter Jacobian");
        let negative = NativeProgram::from_mir_derivative(
            "native_affine_limit",
            EntryKind::Jacobian,
            &artifact.mir,
            equation.id,
            CanonicalDerivativeAxis::Node(NodeId::new(1)),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower negative-node limiter Jacobian");

        assert_eq!(positive.ops(), &[NativeOp::Const(-1.0)]);
        assert_eq!(negative.ops(), &[NativeOp::Const(1.0)]);
        assert!(
            positive
                .ops()
                .iter()
                .all(|op| !matches!(op, NativeOp::LimiterPrevious(_) | NativeOp::LimiterStore(_)))
        );
    }

    #[test]
    fn mir_parameter_default_rejects_branch_unknown_load() {
        let source = r#"
module mir_parameter_default_branch_unknown(p, n);
  inout p, n;
  electrical p, n;
  branch (p, n) probe;
  analog begin
    V(probe) <+ I(probe);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");
        let equation_id = crate::canonical_ir::EquationId::new(0);
        let root = artifact.mir.equations[0].expression.id;

        let error = NativeProgram::from_mir_expression_for_equation(
            "mir_parameter_default_branch_unknown",
            EntryKind::ParameterDefault,
            &artifact.mir,
            equation_id,
            root,
            NativeLoweringLimits::new(2, 0, 0, 0, 1),
        )
        .expect_err("parameter defaults must not read branch-current unknowns");
        let msg = error.to_string();
        assert!(
            msg.contains("ParameterDefault LoadBranchUnknown"),
            "got: {msg}"
        );
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn mir_static_condition_rejects_current_solver_unknown() {
        let source = r#"
module mir_static_condition_current_pair(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ I(p, n);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");
        let equation_id = crate::canonical_ir::EquationId::new(0);
        let root = artifact.mir.equations[0].expression.id;
        let available = [
            current_pair_index("mir_static_condition_current_pair".into(), 0, 1, 2)
                .expect("terminal current pair exists"),
        ];

        let error = NativeProgram::from_mir_expression_for_equation(
            "mir_static_condition_current_pair",
            EntryKind::StaticCondition,
            &artifact.mir,
            equation_id,
            root,
            NativeLoweringLimits::new(2, 1, 0, 0, 0).with_available_current_pairs(&available),
        )
        .expect_err("static conditions must not read terminal-pair currents");
        let msg = error.to_string();
        assert!(msg.contains("StaticCondition LoadVoltage"), "got: {msg}");
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowers_canonical_tan_tanh_derivatives_without_duplicate_helper_calls() {
        let cases = [
            ("tan", UnaryMathOp::Cos, 1usize),
            ("tanh", UnaryMathOp::Cosh, 1usize),
        ];

        for (name, helper, helper_count) in cases {
            let model_name = format!("mir_{name}_derivative");
            let mir =
                analyzed_two_terminal_mir(&model_name, intrinsic_call(name, vec![voltage_expr()]));
            let root = mir.equations[0].expression.id;

            let program = NativeProgram::from_mir_expression_derivative(
                model_name,
                EntryKind::Jacobian,
                &mir,
                crate::canonical_ir::EquationId::new(0),
                root,
                CanonicalDerivativeAxis::Node(NodeId::from(0)),
                NativeLoweringLimits::new(2, 0, 0, 0, 0),
            )
            .expect("lower canonical unary derivative");

            assert_eq!(unary_math_count(&program, helper), helper_count, "{name}");
            assert!(
                program
                    .ops()
                    .iter()
                    .any(|op| matches!(op, NativeOp::Square)),
                "{name} derivative should square the single helper result"
            );
        }
    }

    #[test]
    fn lowers_canonical_slew_dynamic_rate_derivative_when_input_derivative_is_zero() {
        let source = r#"
module mir_slew_dynamic_rate(p, n);
  inout p, n;
  electrical p, n;
  analog I(p, n) <+ slew(
      $abstime > 0.0 ? 10.0 : 0.0,
      1.0 + 0.25 * V(p, n),
      -(1.0 + 0.25 * V(p, n))
  );
endmodule
"#;
        let artifact = VerilogACompiler::default()
            .compile_canonical_ir(source)
            .expect("compile canonical slew IR");
        let root = artifact.mir.equations[0].expression.id;
        let slots = [(root, 0)];
        let program = NativeProgram::from_mir_expression_derivative(
            "mir_slew_dynamic_rate",
            EntryKind::Jacobian,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            root,
            CanonicalDerivativeAxis::Node(NodeId::from(0)),
            NativeLoweringLimits::new(2, 0, 0, 0, 0).with_canonical_slew_slots(&slots),
        )
        .expect("lower dynamic-rate slew derivative");

        assert!(
            matches!(program.ops().last(), Some(NativeOp::SlewStateDerivative(0))),
            "root={:#?}; lowered ops: {:#?}",
            artifact.mir.expressions[usize::from(root)].kind,
            program.ops()
        );
        assert!(
            program
                .ops()
                .iter()
                .any(|op| matches!(op, NativeOp::Const(value) if *value == 0.25)),
            "dynamic positive-rate derivative must remain in {:#?}",
            program.ops()
        );
    }

    #[test]
    fn lowers_canonical_tan_tanh_second_derivatives_without_duplicate_helper_calls() {
        let cases = [
            ("tan", UnaryMathOp::Cos, 2usize, UnaryMathOp::Tan, 1usize),
            ("tanh", UnaryMathOp::Cosh, 2usize, UnaryMathOp::Tanh, 1usize),
        ];

        for (name, primary_helper, primary_count, secondary_helper, secondary_count) in cases {
            let model_name = format!("mir_{name}_second_derivative");
            let mir =
                analyzed_two_terminal_mir(&model_name, intrinsic_call(name, vec![voltage_expr()]));
            let root = mir.equations[0].expression.id;

            let program = NativeProgram::from_mir_expression_second_derivative(
                model_name,
                EntryKind::Jacobian,
                &mir,
                crate::canonical_ir::EquationId::new(0),
                root,
                CanonicalDerivativeAxis::Node(NodeId::from(0)),
                CanonicalDerivativeAxis::Node(NodeId::from(0)),
                NativeLoweringLimits::new(2, 0, 0, 0, 0),
            )
            .expect("lower canonical unary second derivative");

            assert_eq!(
                unary_math_count(&program, primary_helper),
                primary_count,
                "{name} primary helper count"
            );
            assert_eq!(
                unary_math_count(&program, secondary_helper),
                secondary_count,
                "{name} secondary helper count"
            );
            assert_eq!(
                program
                    .ops()
                    .iter()
                    .filter(|op| matches!(op, NativeOp::Square))
                    .count(),
                2,
                "{name} second derivative should square each reused helper result"
            );
        }
    }

    #[test]
    fn lowers_canonical_unary_compositions_without_redundant_ops() {
        let source = r#"
module mir_unary_composition(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ abs(-V(p, n));
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_unary_composition",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower canonical unary composition to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::Abs,
            ]
        );
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_canonical_constant_sqrt_to_literal() {
        let source = r#"
module mir_constant_sqrt(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ sqrt(49.0);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_constant_sqrt",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower canonical constant sqrt to native program");

        assert_eq!(program.ops(), &[NativeOp::Const(7.0)]);
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_canonical_constant_ifelse_to_selected_literal() {
        let source = r#"
module mir_constant_ifelse(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ (1.0e-15 ? 7.0 : -0.0);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_constant_ifelse",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower canonical constant ifelse to native program");

        match program.ops() {
            [NativeOp::Const(value)] => assert_eq!(value.to_bits(), 7.0_f64.to_bits()),
            ops => panic!("expected folded ifelse literal, got {ops:?}"),
        }
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_canonical_constant_min_to_literal() {
        let source = r#"
module mir_constant_min(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ min(5.0, -2.0);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_constant_min",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower canonical constant min to native program");

        assert_eq!(program.ops(), &[NativeOp::Const(-2.0)]);
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_canonical_constant_rhs_shift_without_extra_stack_slot() {
        let span = Span::dummy();
        let mir = analyzed_two_terminal_mir(
            "mir_shift_const_count",
            Expression::Binary(BinaryExpr {
                op: BinaryOp::Shl,
                left: Box::new(Expression::BranchAccess(BranchAccess::Nodes {
                    pos_indices: Vec::new(),
                    neg_indices: Vec::new(),
                    access: "V".into(),
                    kind: Some(AccessKind::Potential),
                    pos: "p".into(),
                    neg: Some("n".into()),
                    span,
                })),
                right: Box::new(number(2.0, "2.0")),
                span,
            }),
        );

        let program = NativeProgram::from_mir_equation(
            "mir_shift_const_count",
            EntryKind::StampValue,
            &mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("canonical constant RHS shift lowers to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::IntegerShiftConst(IntegerBinaryOp::Shl, 2),
            ]
        );
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_canonical_potential_branch_current_unknown_to_native_program() {
        let source = r#"
module mir_potential_branch_current(p, n);
  inout p, n;
  electrical p, n;
  parameter real r = 2.0;
  analog begin
    V(p, n) <+ I(p, n) * r;
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_potential_branch_current",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 1, 0, 1),
        )
        .expect("lower canonical potential branch current to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadBranchUnknown(0),
                NativeOp::LoadParam(0),
                NativeOp::Mul,
            ]
        );
        assert_eq!(program.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_reversed_canonical_potential_branch_current_unknown_with_sign_flip() {
        let source = r#"
module mir_reversed_potential_branch_current(p, n);
  inout p, n;
  electrical p, n;
  parameter real r = 2.0;
  analog begin
    V(p, n) <+ I(n, p) * r;
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_reversed_potential_branch_current",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 1, 0, 1),
        )
        .expect("lower reversed canonical potential branch current to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadBranchUnknown(0),
                NativeOp::Neg,
                NativeOp::LoadParam(0),
                NativeOp::Mul,
            ]
        );
        assert_eq!(program.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_canonical_idtmod_without_modulus_as_idt_state() {
        let source = r#"
module mir_idtmod_nomod(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ idtmod(1.0, 0.5);
  end
endmodule
"#;
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(source).expect("compile bytecode model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile canonical IR");
        let equation_id = crate::canonical_ir::EquationId::new(0);
        let bytecode_program = &model.stamp_programs[0].value_program;
        let idt_slots = canonical_state_slots_for_equation(
            "mir_idtmod_nomod".into(),
            &artifact.mir,
            equation_id,
            bytecode_program,
            CanonicalStateOperator::Idt,
        )
        .expect("map modulus-free idtmod to bytecode idt slot");
        let idtmod_slots = canonical_state_slots_for_equation(
            "mir_idtmod_nomod".into(),
            &artifact.mir,
            equation_id,
            bytecode_program,
            CanonicalStateOperator::IdtMod,
        )
        .expect("modulus-free idtmod is not an idtmod state slot");

        assert_eq!(idt_slots.len(), 1);
        assert!(idtmod_slots.is_empty());

        let program = NativeProgram::from_mir_equation(
            "mir_idtmod_nomod",
            EntryKind::StampValue,
            &artifact.mir,
            equation_id,
            NativeLoweringLimits::new(2, 0, 0, 0, 0)
                .with_canonical_idt_slots(&idt_slots)
                .with_canonical_idtmod_slots(&idtmod_slots),
        )
        .expect("lower canonical idtmod without modulus as idt state");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::Const(1.0),
                NativeOp::Const(0.5),
                NativeOp::IdtState(0),
            ]
        );
        assert_eq!(program.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_canonical_named_branch_voltage_to_native_program() {
        let source = r#"
module mir_named_branch_voltage(p, n);
  inout p, n;
  electrical p, n;
  branch (p, n) probe;
  parameter real r = 2.0;
  analog begin
    I(p, n) <+ V(probe) / r;
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_named_branch_voltage",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 1, 0, 0),
        )
        .expect("lower canonical named branch voltage to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::LoadParam(0),
                NativeOp::Div,
            ]
        );
        assert_eq!(program.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_canonical_custom_potential_node_access_to_native_voltage() {
        let source = r#"
`include "disciplines.vams"
module mir_custom_potential_node(p, n);
  inout p, n;
  electrical p, n;
  thermal t;
  analog begin
    I(p, n) <+ Temp(t);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_custom_potential_node",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 1, 0, 0, 0),
        )
        .expect("lower canonical custom potential node access to native program");

        assert_eq!(
            program.ops(),
            &[NativeOp::LoadVoltage {
                pos: VoltageNode::Internal(0),
                neg: VoltageNode::Ground,
            }]
        );
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_canonical_custom_potential_named_branch_to_native_voltage() {
        let source = r#"
`include "disciplines.vams"
module mir_custom_potential_named_branch(p, n);
  inout p, n;
  electrical p, n;
  thermal t;
  branch (t) th;
  analog begin
    I(p, n) <+ Temp(th);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_custom_potential_named_branch",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 1, 0, 0, 0),
        )
        .expect("lower canonical custom potential named branch to native program");

        assert_eq!(
            program.ops(),
            &[NativeOp::LoadVoltage {
                pos: VoltageNode::Internal(0),
                neg: VoltageNode::Ground,
            }]
        );
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_canonical_named_potential_branch_current_to_native_program() {
        let source = r#"
module mir_named_potential_branch_current(p, n);
  inout p, n;
  electrical p, n;
  branch (p, n) probe;
  parameter real r = 2.0;
  analog begin
    V(probe) <+ I(probe) * r;
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_named_potential_branch_current",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 1, 0, 1),
        )
        .expect("lower canonical named potential branch current to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadBranchUnknown(0),
                NativeOp::LoadParam(0),
                NativeOp::Mul,
            ]
        );
        assert_eq!(program.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_canonical_single_ended_potential_current_probe_to_branch_unknown() {
        let source = r#"
module mir_single_ended_potential_current(p);
  inout p;
  electrical p;
  parameter real r = 2.0;
  analog begin
    V(p) <+ I(p) * r;
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_single_ended_potential_current",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(1, 0, 1, 0, 1),
        )
        .expect("lower canonical single-ended potential branch current to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadBranchUnknown(0),
                NativeOp::LoadParam(0),
                NativeOp::Mul,
            ]
        );
        assert_eq!(program.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_canonical_explicit_ground_potential_current_probe_to_branch_unknown() {
        let source = r#"
module mir_explicit_ground_potential_current(p);
  inout p;
  electrical p;
  parameter real r = 2.0;
  analog begin
    V(p) <+ I(p, 0) * r;
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_explicit_ground_potential_current",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(1, 0, 1, 0, 1),
        )
        .expect("lower canonical explicit-ground potential branch current to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadBranchUnknown(0),
                NativeOp::LoadParam(0),
                NativeOp::Mul,
            ]
        );
        assert_eq!(program.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_canonical_named_branch_current_from_solver_unknown() {
        let source = r#"
module mir_named_branch_current_probe(p, n);
  inout p, n;
  electrical p, n, sense_node;
  branch (sense_node) sense;
  analog begin
    I(sense) <+ V(p, n);
    I(p, n) <+ 2.0 * I(sense);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_named_branch_current_probe",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(1),
            NativeLoweringLimits::new(2, 2, 0, 0, 0),
        )
        .expect("lower canonical named branch current from prior contribution");

        assert!(program.ops().iter().any(|op| matches!(
            op,
            NativeOp::LoadVoltage {
                pos: VoltageNode::Internal(1),
                neg: VoltageNode::Ground
            }
        )));
        assert!(program.current_pair_dependencies().is_empty());
        assert!(program.prior_current_dependencies().is_empty());
    }

    #[test]
    fn lowers_canonical_named_branch_current_sums_in_its_solver_equation() {
        let source = r#"
module mir_named_branch_current_sum(p, n);
  inout p, n;
  electrical p, n, sense_node;
  branch (sense_node) sense;
  analog begin
    I(sense) <+ 1.0;
    I(sense) <+ V(p, n);
    I(p, n) <+ I(sense);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_named_branch_current_sum",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(2),
            NativeLoweringLimits::new(2, 2, 0, 0, 0),
        )
        .expect("lower canonical named branch current sum from prior contributions");

        assert!(program.ops().iter().any(|op| matches!(
            op,
            NativeOp::LoadVoltage {
                pos: VoltageNode::Internal(1),
                neg: VoltageNode::Ground
            }
        )));
        assert!(program.current_pair_dependencies().is_empty());
        assert!(program.prior_current_dependencies().is_empty());
    }

    #[test]
    fn lowers_canonical_large_signal_noise_sources_to_native_zero_ops() {
        let source = r#"
module mir_noise_sources(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ white_noise($temperature, "thermal")
      + flicker_noise(2.0, 1.0, "flicker")
      + noise_table_log('{1.0, 2.0e-18, 10.0, 4.0e-18}, "table");
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_noise_sources",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower canonical noise sources to native large-signal zero ops");

        assert_eq!(program.ops(), &[NativeOp::Const(0.0)]);
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_explicit_canonical_noise_source_nodes_to_native_zero_ops() {
        let mir = explicit_noise_sources_mir();

        let program = NativeProgram::from_mir_equation(
            "mir_explicit_noise_sources",
            EntryKind::StampValue,
            &mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower explicit canonical noise source nodes to native large-signal zero ops");

        assert_eq!(program.ops(), &[NativeOp::Const(0.0)]);
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn mir_equation_lowering_rejects_unsupported_canonical_expression_without_fallback() {
        let source = r#"
module mir_unsupported(p, n);
  inout p, n;
  electrical p, n;
  real x;
  analog begin
    x = 1.0;
    I(p, n) <+ x;
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let error = NativeProgram::from_mir_equation(
            "mir_unsupported",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect_err("unsupported MIR variable identifier must hard-fail");

        assert!(
            error
                .to_string()
                .contains("native JIT does not support canonical op expression identifier x"),
            "{error}"
        );
    }

    #[test]
    fn lowers_canonical_intrinsic_calls_to_native_program() {
        let source = r#"
module mir_intrinsics(p, n);
  inout p, n;
  electrical p, n;
  parameter real r = 2.0;
  analog begin
    I(p, n) <+ sqrt(abs(V(p, n))) + max(r, 1.0);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_intrinsics",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 1, 0, 0),
        )
        .expect("lower canonical intrinsics to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::Abs,
                NativeOp::Sqrt,
                NativeOp::LoadParam(0),
                NativeOp::ExtremumConst(ExtremumOp::Max, 1.0),
                NativeOp::Add,
            ]
        );
        assert_eq!(program.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_canonical_limexp_call_to_native_program() {
        let source = r#"
module mir_limexp(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ limexp(V(p, n));
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_limexp",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower canonical limexp to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::UnaryMath(UnaryMathOp::Limexp),
            ]
        );
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_explicit_limited_exp_intrinsic_to_native_program() {
        let source = "module mir_limited_exp(p,n);
           inout p,n; electrical p,n;
           analog I(p,n)<+__rspice_limited_exp(V(p,n));
           endmodule";
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_limited_exp",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower explicit limited exp to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::UnaryMath(UnaryMathOp::LimitedExp),
            ]
        );
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_canonical_binary_intrinsic_calls_to_native_program() {
        let source = r#"
module mir_pow(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ pow(V(p, n), 2.0);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_pow",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower canonical binary intrinsic to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::Square,
            ]
        );
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_canonical_duplicate_context_mul_as_square() {
        let source = r#"
module mir_context_square(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ $temperature * $temperature;
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_context_square",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower duplicate canonical context multiply to native square");

        assert_eq!(
            program.ops(),
            &[NativeOp::LoadTemperature, NativeOp::Square]
        );
        assert_eq!(
            program.max_stack_depth(),
            1,
            "duplicate context multiply should not allocate a second XMM stack slot"
        );
    }

    #[test]
    fn lowers_canonical_identity_power_to_native_base_expression() {
        let source = r#"
module mir_identity_pow(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ pow(V(p, n), 1.0);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_identity_pow",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower canonical identity power to native program");

        assert_eq!(
            program.ops(),
            &[NativeOp::LoadVoltage {
                pos: VoltageNode::Terminal(0),
                neg: VoltageNode::Terminal(1),
            }]
        );
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_canonical_reciprocal_power_to_native_div_from_const() {
        let source = r#"
module mir_reciprocal_pow(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ pow(V(p, n), -1.0);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_reciprocal_pow",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower canonical reciprocal power to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::DivFromConst(1.0),
            ]
        );
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_canonical_hypot_intrinsic_to_native_program() {
        let source = r#"
module mir_hypot(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ hypot(V(p, n), 2.0);
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_hypot",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower canonical hypot to native program");

        assert_eq!(
            program.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::Const(2.0),
                NativeOp::BinaryMath(BinaryMathOp::Hypot),
            ]
        );
        assert_eq!(program.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_canonical_constant_lhs_commutative_arithmetic_without_extra_stack_slot() {
        let cases = [
            (
                "add",
                r#"
module mir_lhs_add(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ 10.0 + V(p, n);
  end
endmodule
"#,
                NativeOp::AddConst(10.0),
            ),
            (
                "mul",
                r#"
module mir_lhs_mul(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ -3.5 * V(p, n);
  end
endmodule
"#,
                NativeOp::MulConst(-3.5),
            ),
        ];

        for (case, source, expected) in cases {
            let artifact = VerilogACompiler::new(CompilerOptions::default())
                .compile_canonical_ir(source)
                .expect("compile canonical IR");

            let program = NativeProgram::from_mir_equation(
                format!("mir_lhs_{case}"),
                EntryKind::StampValue,
                &artifact.mir,
                crate::canonical_ir::EquationId::new(0),
                NativeLoweringLimits::new(2, 0, 0, 0, 0),
            )
            .expect("lower canonical constant-LHS commutative arithmetic");

            assert_eq!(
                program.ops(),
                &[
                    NativeOp::LoadVoltage {
                        pos: VoltageNode::Terminal(0),
                        neg: VoltageNode::Terminal(1),
                    },
                    expected,
                ],
                "{case}"
            );
            assert_eq!(program.max_stack_depth(), 1, "{case}");
        }
    }

    #[test]
    fn lowers_canonical_constant_lhs_bitwise_without_extra_stack_slot() {
        let cases = [
            (
                "bitand",
                BinaryOp::BitAnd,
                "6.25",
                6.25,
                NativeOp::IntegerBinaryConst(IntegerBinaryOp::BitAnd, 6),
            ),
            (
                "bitor-negative",
                BinaryOp::BitOr,
                "-1.0",
                -1.0,
                NativeOp::IntegerBinaryConst(IntegerBinaryOp::BitOr, -1),
            ),
            (
                "bitxor-nonzero",
                BinaryOp::BitXor,
                "7.0",
                7.0,
                NativeOp::IntegerBinaryConst(IntegerBinaryOp::BitXor, 7),
            ),
        ];

        for (case, op, raw, literal, expected) in cases {
            let mir = analyzed_two_terminal_mir(
                &format!("mir_lhs_{case}"),
                Expression::Binary(BinaryExpr {
                    op,
                    left: Box::new(number(literal, raw)),
                    right: Box::new(voltage_expr()),
                    span: Span::dummy(),
                }),
            );

            let program = NativeProgram::from_mir_equation(
                format!("mir_lhs_{case}"),
                EntryKind::StampValue,
                &mir,
                crate::canonical_ir::EquationId::new(0),
                NativeLoweringLimits::new(2, 0, 0, 0, 0),
            )
            .expect("lower canonical constant-LHS bitwise op");

            assert_eq!(
                program.ops(),
                &[
                    NativeOp::LoadVoltage {
                        pos: VoltageNode::Terminal(0),
                        neg: VoltageNode::Terminal(1),
                    },
                    expected,
                ],
                "{case}"
            );
            assert_eq!(program.max_stack_depth(), 1, "{case}");
        }
    }

    #[test]
    fn lowers_canonical_constant_lhs_bitwise_identities_as_integer_cast() {
        let cases = [
            ("bitand-all-ones", BinaryOp::BitAnd, "-1.0", -1.0),
            ("bitor-zero", BinaryOp::BitOr, "0.0", 0.0),
            ("bitxor-zero", BinaryOp::BitXor, "-0.0", -0.0),
        ];

        for (case, op, raw, literal) in cases {
            let mir = analyzed_two_terminal_mir(
                &format!("mir_lhs_{case}"),
                Expression::Binary(BinaryExpr {
                    op,
                    left: Box::new(number(literal, raw)),
                    right: Box::new(voltage_expr()),
                    span: Span::dummy(),
                }),
            );

            let program = NativeProgram::from_mir_equation(
                format!("mir_lhs_{case}"),
                EntryKind::StampValue,
                &mir,
                crate::canonical_ir::EquationId::new(0),
                NativeLoweringLimits::new(2, 0, 0, 0, 0),
            )
            .expect("lower canonical constant-LHS bitwise identity");

            assert_eq!(
                program.ops(),
                &[
                    NativeOp::LoadVoltage {
                        pos: VoltageNode::Terminal(0),
                        neg: VoltageNode::Terminal(1),
                    },
                    NativeOp::IntegerCast,
                ],
                "{case}"
            );
            assert_eq!(program.max_stack_depth(), 1, "{case}");
        }
    }

    #[test]
    fn lowers_constant_rhs_arithmetic_without_extra_stack_slot() {
        let cases = [
            (Instruction::Add, NativeOp::AddConst(4.0)),
            (Instruction::Sub, NativeOp::SubConst(4.0)),
            (Instruction::Mul, NativeOp::MulConst(4.0)),
            (Instruction::Div, NativeOp::DivConst(4.0)),
        ];

        for (instruction, expected) in cases {
            let instruction_name = format!("{instruction:?}");
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(4.0),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-rhs",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant RHS arithmetic has a direct native lowering");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{instruction_name} should not allocate a second XMM stack slot for RHS constants"
            );
            assert_eq!(lowered.ops(), &[NativeOp::LoadTemperature, expected]);
        }
    }

    #[test]
    fn lowers_duplicate_nonfaulting_context_mul_as_square() {
        let cases = [
            (
                "temperature",
                Instruction::PushTemperature,
                NativeOp::LoadTemperature,
            ),
            ("time", Instruction::PushTime, NativeOp::LoadTime),
            ("mfactor", Instruction::PushMfactor, NativeOp::LoadMfactor),
        ];

        for (name, instruction, expected_load) in cases {
            let program = BytecodeProgram {
                instructions: vec![instruction.clone(), instruction, Instruction::Mul],
            };

            let lowered =
                NativeProgram::from_bytecode(name, EntryKind::Assignment, &program, limits(0, 0))
                    .expect("duplicate nonfaulting context multiply should become a square");

            assert_eq!(lowered.ops(), &[expected_load, NativeOp::Square], "{name}");
            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{name} should not allocate a second XMM stack slot for duplicate context loads"
            );
        }
    }

    #[test]
    fn keeps_duplicate_storage_backed_mul_explicit() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushParam(0),
                Instruction::PushParam(0),
                Instruction::Mul,
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "duplicate-param-mul",
            EntryKind::Assignment,
            &program,
            limits(1, 0),
        )
        .expect("storage-backed duplicate multiply should remain explicit");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadParam(0),
                NativeOp::LoadParam(0),
                NativeOp::Mul
            ]
        );
        assert_eq!(
            lowered.max_stack_depth(),
            2,
            "storage-backed loads keep the existing hard-fail check shape"
        );
    }

    #[test]
    fn keeps_positive_zero_rhs_add_to_preserve_signed_zero() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(0.0),
                Instruction::Add,
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "literal-rhs-add-zero",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect("positive RHS zero addition should remain explicit");

        assert_eq!(lowered.max_stack_depth(), 1);
        assert_eq!(
            lowered.ops(),
            &[NativeOp::LoadTemperature, NativeOp::AddConst(0.0)]
        );
    }

    #[test]
    fn drops_rhs_arithmetic_identities_without_runtime_ops() {
        let cases = [
            ("sub-positive-zero", Instruction::Sub, 0.0),
            ("mul-one", Instruction::Mul, 1.0),
            ("div-one", Instruction::Div, 1.0),
        ];

        for (name, instruction, literal) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(literal),
                    instruction.clone(),
                ],
            };

            let lowered =
                NativeProgram::from_bytecode(name, EntryKind::Assignment, &program, limits(0, 0))
                    .expect("RHS arithmetic identity should lower away");

            assert_eq!(lowered.max_stack_depth(), 1, "{name}");
            assert_eq!(lowered.ops(), &[NativeOp::LoadTemperature], "{name}");
        }
    }

    #[test]
    fn keeps_rhs_arithmetic_non_identities_as_runtime_ops() {
        let cases = [
            ("sub-negative-zero", Instruction::Sub, -0.0),
            ("mul-negative-one", Instruction::Mul, -1.0),
            ("div-negative-one", Instruction::Div, -1.0),
        ];

        for (name, instruction, literal) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(literal),
                    instruction.clone(),
                ],
            };

            let lowered =
                NativeProgram::from_bytecode(name, EntryKind::Assignment, &program, limits(0, 0))
                    .expect("non-identity RHS arithmetic literal should remain explicit");

            assert_eq!(lowered.max_stack_depth(), 1, "{name}");
            let [NativeOp::LoadTemperature, op] = lowered.ops() else {
                panic!("{name}: expected load plus explicit constant op, got {lowered:?}");
            };
            let value = match (instruction, *op) {
                (Instruction::Sub, NativeOp::SubConst(value))
                | (Instruction::Mul, NativeOp::MulConst(value))
                | (Instruction::Div, NativeOp::DivConst(value)) => value,
                _ => panic!("{name}: unexpected native op {op:?}"),
            };
            assert_eq!(value.to_bits(), literal.to_bits(), "{name}");
        }
    }

    #[test]
    fn drops_lhs_multiplicative_identity_without_runtime_op() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushConst(1.0),
                Instruction::PushTemperature,
                Instruction::Mul,
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "literal-lhs-mul-one",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect("LHS multiplicative identity should lower away");

        assert_eq!(lowered.max_stack_depth(), 1);
        assert_eq!(lowered.ops(), &[NativeOp::LoadTemperature]);
    }

    #[test]
    fn lowers_constant_lhs_commutative_arithmetic_without_extra_stack_slot() {
        let cases = [
            (Instruction::Add, NativeOp::AddConst(10.0)),
            (Instruction::Mul, NativeOp::MulConst(-3.5)),
        ];

        for (instruction, expected) in cases {
            let instruction_name = format!("{instruction:?}");
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(match expected {
                        NativeOp::AddConst(value) | NativeOp::MulConst(value) => value,
                        _ => unreachable!("test only uses constant arithmetic ops"),
                    }),
                    Instruction::PushTemperature,
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-lhs-commutative-arithmetic",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant LHS commutative arithmetic has a direct native lowering");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{instruction_name} should not allocate a second XMM stack slot for LHS constants"
            );
            assert_eq!(lowered.ops(), &[NativeOp::LoadTemperature, expected]);
        }
    }

    #[test]
    fn keeps_unsafe_constant_lhs_commutative_arithmetic_explicit() {
        let cases = [
            (
                "add-qnan",
                Instruction::Add,
                f64::from_bits(0x7ff8_0000_0000_1111),
            ),
            ("add-infinity", Instruction::Add, f64::INFINITY),
            ("mul-positive-zero", Instruction::Mul, 0.0),
            ("mul-negative-zero", Instruction::Mul, -0.0),
            ("mul-infinity", Instruction::Mul, f64::INFINITY),
        ];

        for (case, instruction, literal) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(literal),
                    Instruction::PushTemperature,
                    instruction.clone(),
                ],
            };

            let lowered =
                NativeProgram::from_bytecode(case, EntryKind::Assignment, &program, limits(0, 0))
                    .expect("conservative LHS literal should keep explicit arithmetic");

            assert_eq!(lowered.max_stack_depth(), 2, "{case}");
            let [NativeOp::Const(value), NativeOp::LoadTemperature, op] = lowered.ops() else {
                panic!("{case}: expected explicit constant arithmetic, got {lowered:?}");
            };
            assert_eq!(value.to_bits(), literal.to_bits(), "{case}");
            assert_eq!(*op, arithmetic_op(&instruction), "{case}");
        }
    }

    #[test]
    fn folds_constant_binary_arithmetic_to_exact_literal() {
        let cases = [
            (
                "add finite",
                Instruction::Add,
                3.25_f64,
                4.5_f64,
                (3.25_f64 + 4.5_f64).to_bits(),
            ),
            (
                "sub finite",
                Instruction::Sub,
                3.25_f64,
                4.5_f64,
                (3.25_f64 - 4.5_f64).to_bits(),
            ),
            (
                "mul signed zero",
                Instruction::Mul,
                -0.0_f64,
                4.5_f64,
                (-0.0_f64 * 4.5_f64).to_bits(),
            ),
            (
                "div negative zero",
                Instruction::Div,
                10.0_f64,
                -0.0_f64,
                (10.0_f64 / -0.0_f64).to_bits(),
            ),
            (
                "mul unordered",
                Instruction::Mul,
                f64::from_bits(0x7ff8_0000_0000_0003),
                4.5_f64,
                (f64::from_bits(0x7ff8_0000_0000_0003) * 4.5_f64).to_bits(),
            ),
        ];

        for (case, instruction, left, right, expected_bits) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(left),
                    Instruction::PushConst(right),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-binary-arithmetic",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant binary arithmetic folds to exact literal");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should not allocate an arithmetic stack slot"
            );
            match lowered.ops() {
                [NativeOp::Const(value)] => {
                    assert_f64_matches(*value, f64::from_bits(expected_bits), case);
                }
                ops => panic!("{case} lowered to unexpected ops: {ops:?}"),
            }
        }
    }

    #[test]
    fn lowers_constant_lhs_noncommutative_arithmetic_without_extra_stack_slot() {
        let cases = [
            (Instruction::Sub, NativeOp::SubFromConst(10.0)),
            (Instruction::Div, NativeOp::DivFromConst(10.0)),
        ];

        for (instruction, expected) in cases {
            let instruction_name = format!("{instruction:?}");
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(10.0),
                    Instruction::PushTemperature,
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-lhs-arithmetic",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant LHS arithmetic has a direct native lowering");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{instruction_name} should not allocate a second XMM stack slot for LHS constants"
            );
            assert!(
                !lowered.ops().iter().any(
                    |op| matches!(op, NativeOp::Const(value) if value.to_bits() == 10.0_f64.to_bits())
                ),
                "{instruction_name} should consume the LHS literal in the arithmetic op"
            );
            assert_eq!(lowered.ops(), &[NativeOp::LoadTemperature, expected]);
        }
    }

    #[test]
    fn lowers_thermal_voltage_context_read() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushVt],
        };

        let lowered =
            NativeProgram::from_bytecode("vt", EntryKind::StampValue, &program, limits(0, 0))
                .expect("thermal voltage is a native context read");

        assert_eq!(lowered.max_stack_depth(), 1);
        assert_eq!(lowered.ops(), &[NativeOp::LoadThermalVoltage]);
        assert!(lowered.current_pair_dependencies().is_empty());
    }

    #[test]
    fn lowers_sqrt_as_native_unary_op() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushVoltage(0, 1), Instruction::Sqrt],
        };

        let lowered =
            NativeProgram::from_bytecode("sqrt", EntryKind::StampValue, &program, limits(2, 0))
                .expect("sqrt has a direct native x64 lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadVoltage {
                    pos: VoltageNode::Terminal(0),
                    neg: VoltageNode::Terminal(1),
                },
                NativeOp::Sqrt,
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 1);
    }

    #[test]
    fn folds_safe_constant_sqrt_to_exact_literal() {
        let cases = [
            ("finite-square", 49.0_f64.to_bits()),
            ("finite-nonsquare", 2.0_f64.to_bits()),
            ("positive-zero", 0.0_f64.to_bits()),
            ("negative-zero", (-0.0_f64).to_bits()),
            ("positive-infinity", f64::INFINITY.to_bits()),
        ];

        for (case, input_bits) in cases {
            let input = f64::from_bits(input_bits);
            let program = BytecodeProgram {
                instructions: vec![Instruction::PushConst(input), Instruction::Sqrt],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-sqrt",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("safe constant sqrt should fold to exact literal");

            assert_eq!(lowered.max_stack_depth(), 1, "{case}");
            match lowered.ops() {
                [NativeOp::Const(value)] => {
                    assert_eq!(value.to_bits(), input.sqrt().to_bits(), "{case}");
                }
                ops => panic!("{case}: expected folded sqrt literal, got {ops:?}"),
            }
        }
    }

    #[test]
    fn keeps_unsafe_constant_sqrt_as_runtime_op() {
        let cases = [
            ("negative-finite", (-1.0_f64).to_bits()),
            ("quiet-nan", 0x7ff8_0000_0000_0007),
            ("signaling-nan", 0x7ff0_0000_0000_0007),
        ];

        for (case, input_bits) in cases {
            let input = f64::from_bits(input_bits);
            let program = BytecodeProgram {
                instructions: vec![Instruction::PushConst(input), Instruction::Sqrt],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-sqrt-runtime",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("unsafe constant sqrt should keep runtime op");

            assert_eq!(lowered.max_stack_depth(), 1, "{case}");
            match lowered.ops() {
                [NativeOp::Const(value), NativeOp::Sqrt] => {
                    assert_eq!(value.to_bits(), input_bits, "{case}");
                }
                ops => panic!("{case}: expected literal plus runtime sqrt, got {ops:?}"),
            }
        }
    }

    #[test]
    fn lowers_abs_as_native_unary_op() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushTemperature, Instruction::Abs],
        };

        let lowered =
            NativeProgram::from_bytecode("abs", EntryKind::Assignment, &program, limits(0, 0))
                .expect("abs has a direct native x64 lowering");

        assert_eq!(lowered.ops(), &[NativeOp::LoadTemperature, NativeOp::Abs]);
        assert_eq!(lowered.max_stack_depth(), 1);
    }

    #[test]
    fn drops_exact_unary_composition_runtime_ops() {
        let cases = [
            (
                "double-neg",
                vec![
                    Instruction::PushTemperature,
                    Instruction::Neg,
                    Instruction::Neg,
                ],
                vec![NativeOp::LoadTemperature],
            ),
            (
                "double-abs",
                vec![
                    Instruction::PushTemperature,
                    Instruction::Abs,
                    Instruction::Abs,
                ],
                vec![NativeOp::LoadTemperature, NativeOp::Abs],
            ),
            (
                "abs-after-neg",
                vec![
                    Instruction::PushTemperature,
                    Instruction::Neg,
                    Instruction::Abs,
                ],
                vec![NativeOp::LoadTemperature, NativeOp::Abs],
            ),
        ];

        for (name, instructions, expected_ops) in cases {
            let program = BytecodeProgram { instructions };

            let lowered =
                NativeProgram::from_bytecode(name, EntryKind::Assignment, &program, limits(0, 0))
                    .expect("exact unary compositions should lower without redundant runtime ops");

            assert_eq!(lowered.max_stack_depth(), 1, "{name}");
            assert_eq!(lowered.ops(), expected_ops.as_slice(), "{name}");
        }
    }

    #[test]
    fn folds_constant_unary_ops_to_exact_literals() {
        let cases = [
            (
                "neg negative literal",
                Instruction::Neg,
                (-3.5_f64).to_bits(),
                3.5_f64.to_bits(),
            ),
            (
                "neg negative zero",
                Instruction::Neg,
                (-0.0_f64).to_bits(),
                0.0_f64.to_bits(),
            ),
            (
                "neg positive nan",
                Instruction::Neg,
                0x7ff8_0000_0000_0001,
                0xfff8_0000_0000_0001,
            ),
            (
                "abs negative literal",
                Instruction::Abs,
                (-3.5_f64).to_bits(),
                3.5_f64.to_bits(),
            ),
            (
                "abs negative zero",
                Instruction::Abs,
                (-0.0_f64).to_bits(),
                0.0_f64.to_bits(),
            ),
            (
                "abs negative nan",
                Instruction::Abs,
                0xfff8_0000_0000_0001,
                0x7ff8_0000_0000_0001,
            ),
        ];

        for (case, instruction, input_bits, expected_bits) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(f64::from_bits(input_bits)),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-unary",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant unary op folds to exact literal");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should not allocate a scratch stack slot"
            );
            match lowered.ops() {
                [NativeOp::Const(value)] => {
                    assert_eq!(value.to_bits(), expected_bits, "{case}");
                }
                ops => panic!("{case} lowered to unexpected ops: {ops:?}"),
            }
        }
    }

    #[test]
    fn lowers_ordered_comparisons_as_native_binary_ops() {
        let cases = [
            (Instruction::Gt, CompareOp::Gt),
            (Instruction::Lt, CompareOp::Lt),
            (Instruction::Ge, CompareOp::Ge),
            (Instruction::Le, CompareOp::Le),
        ];

        for (instruction, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushVariable(0),
                    instruction,
                ],
            };

            let lowered =
                NativeProgram::from_bytecode("cmp", EntryKind::Assignment, &program, limits(0, 0))
                    .expect("ordered comparison has a direct native x64 lowering");

            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::LoadVariable(0),
                    NativeOp::Compare(expected),
                ]
            );
            assert_eq!(lowered.max_stack_depth(), 2);
        }
    }

    #[test]
    fn lowers_constant_rhs_comparisons_without_extra_stack_slot() {
        let cases = [
            (Instruction::Gt, CompareOp::Gt),
            (Instruction::Lt, CompareOp::Lt),
            (Instruction::Ge, CompareOp::Ge),
            (Instruction::Le, CompareOp::Le),
            (Instruction::Eq, CompareOp::Eq),
            (Instruction::Ne, CompareOp::Ne),
        ];

        for (instruction, expected) in cases {
            let instruction_name = format!("{instruction:?}");
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(300.0),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "cmp-literal",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant RHS comparison has a direct native lowering");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{instruction_name} should not allocate a second XMM stack slot for RHS constants"
            );
            assert!(
                !lowered
                    .ops()
                    .iter()
                    .any(|op| matches!(op, NativeOp::Const(value) if value.to_bits() == 300.0_f64.to_bits())),
                "{expected:?} should consume the RHS literal in the compare op"
            );
            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::CompareConst(expected, 300.0)
                ]
            );
        }
    }

    #[test]
    fn lowers_constant_lhs_comparisons_without_extra_stack_slot() {
        let cases = [
            (Instruction::Gt, CompareOp::Lt),
            (Instruction::Lt, CompareOp::Gt),
            (Instruction::Ge, CompareOp::Le),
            (Instruction::Le, CompareOp::Ge),
            (Instruction::Eq, CompareOp::Eq),
            (Instruction::Ne, CompareOp::Ne),
        ];

        for (instruction, expected) in cases {
            let instruction_name = format!("{instruction:?}");
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(300.0),
                    Instruction::PushTemperature,
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "cmp-literal-lhs",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant LHS comparison has a direct native lowering");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{instruction_name} should not allocate a second XMM stack slot for LHS constants"
            );
            assert!(
                !lowered.ops().iter().any(
                    |op| matches!(op, NativeOp::Const(value) if value.to_bits() == 300.0_f64.to_bits())
                ),
                "{expected:?} should consume the LHS literal in the compare op"
            );
            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::CompareConst(expected, 300.0)
                ]
            );
        }
    }

    #[test]
    fn folds_constant_comparisons_to_exact_literals() {
        let cases = [
            ("gt-true", Instruction::Gt, 5.0, 4.0, 1.0),
            ("gt-unordered", Instruction::Gt, f64::NAN, 4.0, 0.0),
            ("ge-equal", Instruction::Ge, 4.0, 4.0, 1.0),
            ("lt-true", Instruction::Lt, 3.0, 4.0, 1.0),
            ("le-equal", Instruction::Le, 4.0, 4.0, 1.0),
            ("le-unordered", Instruction::Le, 4.0, f64::NAN, 0.0),
            ("eq-tiny-nonzero", Instruction::Eq, 0.0, 0.5e-15, 0.0),
            ("eq-larger-nonzero", Instruction::Eq, 0.0, 1.0e-15, 0.0),
            ("eq-unordered", Instruction::Eq, f64::NAN, 0.0, 0.0),
            ("ne-tiny-nonzero", Instruction::Ne, 0.0, 0.5e-15, 1.0),
            ("ne-larger-nonzero", Instruction::Ne, 0.0, 1.0e-15, 1.0),
            ("ne-unordered", Instruction::Ne, 0.0, f64::NAN, 1.0),
        ];

        for (case, instruction, left, right, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(left),
                    Instruction::PushConst(right),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-compare",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant comparison folds to a literal");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should only need the folded literal"
            );
            assert_eq!(
                lowered.ops(),
                &[NativeOp::Const(expected)],
                "{case} should fold to an exact boolean literal"
            );
        }
    }

    #[test]
    fn lowers_equality_comparisons_as_native_binary_ops() {
        let cases = [
            (Instruction::Eq, CompareOp::Eq),
            (Instruction::Ne, CompareOp::Ne),
        ];

        for (instruction, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushVariable(0),
                    instruction,
                ],
            };

            let lowered =
                NativeProgram::from_bytecode("eq", EntryKind::Assignment, &program, limits(0, 0))
                    .expect("equality comparison has a direct native x64 lowering");

            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::LoadVariable(0),
                    NativeOp::Compare(expected),
                ]
            );
            assert_eq!(lowered.max_stack_depth(), 2);
        }
    }

    #[test]
    fn lowers_logical_ops_as_native_ops() {
        let cases = [
            (Instruction::And, LogicalOp::And),
            (Instruction::Or, LogicalOp::Or),
        ];

        for (instruction, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushVariable(0),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "logic",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("logical binary op has a direct native x64 lowering");

            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::LoadVariable(0),
                    NativeOp::Logical(expected),
                ]
            );
            assert_eq!(lowered.max_stack_depth(), 2);
        }

        let program = BytecodeProgram {
            instructions: vec![Instruction::PushTemperature, Instruction::Not],
        };

        let lowered =
            NativeProgram::from_bytecode("not", EntryKind::Assignment, &program, limits(0, 0))
                .expect("logical not has a direct native x64 lowering");

        assert_eq!(
            lowered.ops(),
            &[NativeOp::LoadTemperature, NativeOp::Logical(LogicalOp::Not)]
        );
        assert_eq!(lowered.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_constant_rhs_logical_ops_without_extra_stack_slot() {
        let cases = [
            (Instruction::And, 2.0e-15, LogicalOp::And, true),
            (Instruction::And, 1.0e-15, LogicalOp::And, true),
            (Instruction::And, f64::NAN, LogicalOp::And, true),
            (Instruction::Or, -2.0e-15, LogicalOp::Or, true),
            (Instruction::Or, 0.5e-15, LogicalOp::Or, true),
            (Instruction::Or, f64::NAN, LogicalOp::Or, true),
        ];

        for (instruction, rhs, expected_op, expected_truthy) in cases {
            let instruction_name = format!("{instruction:?}");
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(rhs),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "logic-literal",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant RHS logical op has a direct native lowering");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{instruction_name} should not allocate a second XMM stack slot for RHS constants"
            );
            assert!(
                !lowered.ops().iter().any(
                    |op| matches!(op, NativeOp::Const(value) if value.to_bits() == rhs.to_bits())
                ),
                "{expected_op:?} should consume the RHS literal in the logical op"
            );
            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::LogicalConst(expected_op, expected_truthy)
                ]
            );
        }
    }

    #[test]
    fn lowers_constant_lhs_logical_ops_without_extra_stack_slot() {
        let cases = [
            (
                Instruction::And,
                2.0e-15,
                vec![
                    NativeOp::LoadTemperature,
                    NativeOp::LogicalConst(LogicalOp::And, true),
                ],
            ),
            (Instruction::Or, 0.5e-15, vec![NativeOp::Const(1.0)]),
            (Instruction::Or, f64::NAN, vec![NativeOp::Const(1.0)]),
        ];

        for (instruction, lhs, expected_ops) in cases {
            let instruction_name = format!("{instruction:?}");
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(lhs),
                    Instruction::PushTemperature,
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "logic-literal-lhs",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant LHS logical op has a direct native lowering");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{instruction_name} should not allocate a second XMM stack slot for LHS constants"
            );
            assert!(
                !lowered.ops().iter().any(
                    |op| matches!(op, NativeOp::Const(value) if value.to_bits() == lhs.to_bits())
                ),
                "the logical lowering should consume the LHS literal"
            );
            assert_eq!(lowered.ops(), expected_ops.as_slice());
        }
    }

    #[test]
    fn folds_dominating_constant_lhs_logical_context_reads_to_literals() {
        let cases = [
            (
                "and-false-temperature",
                Instruction::And,
                0.0,
                vec![Instruction::PushTemperature],
                0.0,
            ),
            (
                "and-false-time",
                Instruction::And,
                0.0,
                vec![Instruction::PushTime],
                0.0,
            ),
            (
                "or-true-analysis",
                Instruction::Or,
                -2.0e-15,
                vec![Instruction::Analysis(5)],
                1.0,
            ),
            (
                "or-true-mfactor",
                Instruction::Or,
                2.0e-15,
                vec![Instruction::PushMfactor],
                1.0,
            ),
            (
                "or-true-vt",
                Instruction::Or,
                2.0e-15,
                vec![Instruction::PushVt],
                1.0,
            ),
        ];

        for (case, instruction, lhs, rhs, expected) in cases {
            let mut instructions = vec![Instruction::PushConst(lhs)];
            instructions.extend(rhs);
            instructions.push(instruction);

            let lowered = NativeProgram::from_bytecode(
                "dominating-logic",
                EntryKind::Assignment,
                &BytecodeProgram { instructions },
                limits(0, 0),
            )
            .expect("dominating constant logical op folds over nonfaulting context read");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should fold to a single literal"
            );
            assert_eq!(
                lowered.ops(),
                &[NativeOp::Const(expected)],
                "{case} should not emit a dead context read"
            );
        }
    }

    #[test]
    fn folds_canonical_dominating_constant_lhs_logical_context_read_to_literal() {
        let source = r#"
`include "disciplines.vams"
module mir_dominating_logic(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ 0.0 && analysis("dc");
  end
endmodule
"#;
        let artifact = VerilogACompiler::new(CompilerOptions::default())
            .compile_canonical_ir(source)
            .expect("compile canonical IR");

        let program = NativeProgram::from_mir_equation(
            "mir_dominating_logic",
            EntryKind::StampValue,
            &artifact.mir,
            crate::canonical_ir::EquationId::new(0),
            NativeLoweringLimits::new(2, 0, 0, 0, 0),
        )
        .expect("lower canonical dominating logical expression");

        assert_eq!(program.ops(), &[NativeOp::Const(0.0)]);
        assert_eq!(program.max_stack_depth(), 1);
    }

    #[test]
    fn keeps_dominating_constant_lhs_logical_storage_reads_for_hard_fail_contract() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushConst(1.0e-15),
                Instruction::PushParam(0),
                Instruction::And,
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "dominating-logic-storage",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect("dominating constant logical op keeps storage-backed RHS load");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadParam(0),
                NativeOp::LogicalConst(LogicalOp::And, true)
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 1);
    }

    #[test]
    fn folds_constant_logical_ops_to_exact_literals() {
        let cases = [
            ("and-both-true", Instruction::And, 2.0e-15, -2.0e-15, 1.0),
            (
                "and-left-at-epsilon",
                Instruction::And,
                1.0e-15,
                2.0e-15,
                1.0,
            ),
            (
                "and-right-unordered",
                Instruction::And,
                2.0e-15,
                f64::NAN,
                1.0,
            ),
            ("or-right-true", Instruction::Or, 0.5e-15, -2.0e-15, 1.0),
            ("or-both-nonzero", Instruction::Or, 1.0e-15, 0.5e-15, 1.0),
            ("or-left-unordered", Instruction::Or, f64::NAN, 0.5e-15, 1.0),
        ];

        for (case, instruction, left, right, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(left),
                    Instruction::PushConst(right),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-logic",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant logical op folds to a literal");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should only need the folded literal"
            );
            assert_eq!(
                lowered.ops(),
                &[NativeOp::Const(expected)],
                "{case} should fold to an exact boolean literal"
            );
        }
    }

    #[test]
    fn folds_constant_logical_not_to_exact_literal() {
        let cases = [
            ("positive-true", 2.0e-15, 0.0),
            ("negative-true", -2.0e-15, 0.0),
            ("positive-at-epsilon", 1.0e-15, 0.0),
            ("negative-at-epsilon", -1.0e-15, 0.0),
            ("zero", 0.0, 1.0),
            ("unordered", f64::NAN, 0.0),
        ];

        for (case, value, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![Instruction::PushConst(value), Instruction::Not],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-not",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant logical not folds to a literal");

            assert_eq!(lowered.max_stack_depth(), 1, "{case}");
            assert_eq!(
                lowered.ops(),
                &[NativeOp::Const(expected)],
                "{case} should fold to an exact boolean literal"
            );
        }
    }

    #[test]
    fn lowers_ifelse_as_native_stack_select_op() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(7.0),
                Instruction::PushConst(3.0),
                Instruction::IfElse,
            ],
        };

        let lowered =
            NativeProgram::from_bytecode("ifelse", EntryKind::Assignment, &program, limits(0, 0))
                .expect("ifelse has a direct native x64 lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadTemperature,
                NativeOp::Const(7.0),
                NativeOp::Const(3.0),
                NativeOp::IfElse,
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 3);
    }

    #[test]
    fn folds_constant_ifelse_to_selected_literal() {
        let then_nan_bits = 0x7ff8_0000_0000_0001_u64;
        let else_neg_zero_bits = (-0.0_f64).to_bits();
        let condition_nan_bits = 0x7ff8_0000_0000_0002_u64;
        let cases = [
            (
                "true",
                2.0e-15_f64.to_bits(),
                7.0_f64.to_bits(),
                3.0_f64.to_bits(),
                7.0_f64.to_bits(),
            ),
            (
                "within-epsilon",
                0.5e-15_f64.to_bits(),
                7.0_f64.to_bits(),
                3.0_f64.to_bits(),
                7.0_f64.to_bits(),
            ),
            (
                "at-epsilon",
                1.0e-15_f64.to_bits(),
                7.0_f64.to_bits(),
                3.0_f64.to_bits(),
                7.0_f64.to_bits(),
            ),
            (
                "unordered-condition",
                condition_nan_bits,
                7.0_f64.to_bits(),
                3.0_f64.to_bits(),
                7.0_f64.to_bits(),
            ),
            (
                "selected-then-bits",
                2.0e-15_f64.to_bits(),
                then_nan_bits,
                3.0_f64.to_bits(),
                then_nan_bits,
            ),
            (
                "selected-else-bits",
                0.0_f64.to_bits(),
                7.0_f64.to_bits(),
                else_neg_zero_bits,
                else_neg_zero_bits,
            ),
        ];

        for (case, condition_bits, then_bits, else_bits, expected_bits) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(f64::from_bits(condition_bits)),
                    Instruction::PushConst(f64::from_bits(then_bits)),
                    Instruction::PushConst(f64::from_bits(else_bits)),
                    Instruction::IfElse,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "ifelse",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant ifelse should fold to selected literal");

            assert_eq!(lowered.max_stack_depth(), 1, "{case}");
            match lowered.ops() {
                [NativeOp::Const(value)] => assert_eq!(value.to_bits(), expected_bits, "{case}"),
                ops => panic!("{case}: expected folded ifelse literal, got {ops:?}"),
            }
        }
    }

    #[test]
    fn lowers_min_max_as_native_binary_ops() {
        let cases = [
            (Instruction::Min, ExtremumOp::Min),
            (Instruction::Max, ExtremumOp::Max),
        ];

        for (instruction, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushVariable(0),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "minmax",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("min/max have direct native x64 lowering");

            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::LoadVariable(0),
                    NativeOp::Extremum(expected),
                ]
            );
            assert_eq!(lowered.max_stack_depth(), 2);
        }
    }

    #[test]
    fn folds_constant_min_max_to_exact_literals() {
        let left_nan_bits = 0x7ff8_0000_0000_0001_u64;
        let right_nan_bits = 0x7ff8_0000_0000_0002_u64;
        let cases = [
            (
                "min-left-smaller",
                Instruction::Min,
                ExtremumOp::Min,
                (-2.0_f64).to_bits(),
                5.0_f64.to_bits(),
            ),
            (
                "min-right-smaller",
                Instruction::Min,
                ExtremumOp::Min,
                5.0_f64.to_bits(),
                (-2.0_f64).to_bits(),
            ),
            (
                "min-left-nan",
                Instruction::Min,
                ExtremumOp::Min,
                left_nan_bits,
                5.0_f64.to_bits(),
            ),
            (
                "min-right-nan",
                Instruction::Min,
                ExtremumOp::Min,
                5.0_f64.to_bits(),
                right_nan_bits,
            ),
            (
                "min-both-nan",
                Instruction::Min,
                ExtremumOp::Min,
                left_nan_bits,
                right_nan_bits,
            ),
            (
                "min-left-neg-zero",
                Instruction::Min,
                ExtremumOp::Min,
                (-0.0_f64).to_bits(),
                0.0_f64.to_bits(),
            ),
            (
                "min-right-neg-zero",
                Instruction::Min,
                ExtremumOp::Min,
                0.0_f64.to_bits(),
                (-0.0_f64).to_bits(),
            ),
            (
                "max-left-larger",
                Instruction::Max,
                ExtremumOp::Max,
                5.0_f64.to_bits(),
                (-2.0_f64).to_bits(),
            ),
            (
                "max-right-larger",
                Instruction::Max,
                ExtremumOp::Max,
                (-2.0_f64).to_bits(),
                5.0_f64.to_bits(),
            ),
            (
                "max-left-nan",
                Instruction::Max,
                ExtremumOp::Max,
                left_nan_bits,
                5.0_f64.to_bits(),
            ),
            (
                "max-right-nan",
                Instruction::Max,
                ExtremumOp::Max,
                5.0_f64.to_bits(),
                right_nan_bits,
            ),
            (
                "max-both-nan",
                Instruction::Max,
                ExtremumOp::Max,
                left_nan_bits,
                right_nan_bits,
            ),
            (
                "max-left-pos-zero",
                Instruction::Max,
                ExtremumOp::Max,
                0.0_f64.to_bits(),
                (-0.0_f64).to_bits(),
            ),
            (
                "max-right-pos-zero",
                Instruction::Max,
                ExtremumOp::Max,
                (-0.0_f64).to_bits(),
                0.0_f64.to_bits(),
            ),
        ];

        for (case, instruction, op, left_bits, right_bits) in cases {
            let left = f64::from_bits(left_bits);
            let right = f64::from_bits(right_bits);
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(left),
                    Instruction::PushConst(right),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "minmax-constant",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant min/max should fold to a literal");

            assert_eq!(lowered.max_stack_depth(), 1, "{case}");
            match lowered.ops() {
                [NativeOp::Const(value)] => {
                    assert_eq!(
                        value.to_bits(),
                        constant_extremum(op, left, right).to_bits(),
                        "{case}"
                    );
                }
                ops => panic!("{case}: expected folded min/max literal, got {ops:?}"),
            }
        }
    }

    #[test]
    fn lowers_constant_rhs_min_max_without_extra_stack_slot() {
        let cases = [
            (Instruction::Min, ExtremumOp::Min),
            (Instruction::Max, ExtremumOp::Max),
        ];

        for (instruction, expected) in cases {
            let instruction_name = format!("{instruction:?}");
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(300.0),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "minmax-literal",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant RHS min/max has a direct native lowering");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{instruction_name} should not allocate a second XMM stack slot for RHS constants"
            );
            assert!(
                !lowered
                    .ops()
                    .iter()
                    .any(|op| matches!(op, NativeOp::Const(value) if value.to_bits() == 300.0_f64.to_bits())),
                "{expected:?} should consume the RHS literal in the min/max op"
            );
            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::ExtremumConst(expected, 300.0)
                ]
            );
        }
    }

    #[test]
    fn lowers_constant_lhs_min_max_without_extra_stack_slot() {
        let cases = [
            (Instruction::Min, ExtremumOp::Min),
            (Instruction::Max, ExtremumOp::Max),
        ];

        for (instruction, expected) in cases {
            let instruction_name = format!("{instruction:?}");
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(300.0),
                    Instruction::PushTemperature,
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "minmax-literal-lhs",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant LHS min/max has a direct native lowering");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{instruction_name} should not allocate a second XMM stack slot for LHS constants"
            );
            assert!(
                !lowered
                    .ops()
                    .iter()
                    .any(|op| matches!(op, NativeOp::Const(value) if value.to_bits() == 300.0_f64.to_bits())),
                "{expected:?} should consume the LHS literal in the min/max op"
            );
            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::ExtremumConstLhs(expected, 300.0)
                ]
            );
        }
    }

    #[test]
    fn lowers_canonical_constant_lhs_min_max_without_extra_stack_slot() {
        let cases = [
            (
                "min",
                r#"
module mir_lhs_min(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ min(300.0, V(p, n));
  end
endmodule
"#,
                ExtremumOp::Min,
            ),
            (
                "max",
                r#"
module mir_lhs_max(p, n);
  inout p, n;
  electrical p, n;
  analog begin
    I(p, n) <+ max(-300.0, V(p, n));
  end
endmodule
"#,
                ExtremumOp::Max,
            ),
        ];

        for (case, source, expected) in cases {
            let artifact = VerilogACompiler::new(CompilerOptions::default())
                .compile_canonical_ir(source)
                .expect("compile canonical IR");

            let program = NativeProgram::from_mir_equation(
                format!("mir_lhs_{case}"),
                EntryKind::StampValue,
                &artifact.mir,
                crate::canonical_ir::EquationId::new(0),
                NativeLoweringLimits::new(2, 0, 0, 0, 0),
            )
            .expect("lower canonical constant-LHS min/max");

            let expected_literal = match expected {
                ExtremumOp::Min => 300.0,
                ExtremumOp::Max => -300.0,
            };
            assert_eq!(
                program.ops(),
                &[
                    NativeOp::LoadVoltage {
                        pos: VoltageNode::Terminal(0),
                        neg: VoltageNode::Terminal(1),
                    },
                    NativeOp::ExtremumConstLhs(expected, expected_literal),
                ],
                "{case}"
            );
            assert_eq!(program.max_stack_depth(), 1, "{case}");
        }
    }

    #[test]
    fn lowers_transcendental_functions_as_native_unary_math_ops() {
        let cases = [
            (Instruction::Exp, UnaryMathOp::Exp),
            (Instruction::Log, UnaryMathOp::Log),
            (Instruction::Log10, UnaryMathOp::Log10),
            (Instruction::Sin, UnaryMathOp::Sin),
            (Instruction::Cos, UnaryMathOp::Cos),
            (Instruction::Tan, UnaryMathOp::Tan),
            (Instruction::Sinh, UnaryMathOp::Sinh),
            (Instruction::Cosh, UnaryMathOp::Cosh),
            (Instruction::Tanh, UnaryMathOp::Tanh),
            (Instruction::Limexp, UnaryMathOp::Limexp),
            (Instruction::LimitedExp, UnaryMathOp::LimitedExp),
            (Instruction::Asin, UnaryMathOp::Asin),
            (Instruction::Acos, UnaryMathOp::Acos),
            (Instruction::Atan, UnaryMathOp::Atan),
            (Instruction::Asinh, UnaryMathOp::Asinh),
            (Instruction::Acosh, UnaryMathOp::Acosh),
            (Instruction::Atanh, UnaryMathOp::Atanh),
            (Instruction::ExpM1, UnaryMathOp::ExpM1),
            (Instruction::Ln1p, UnaryMathOp::Ln1p),
            (Instruction::Floor, UnaryMathOp::Floor),
            (Instruction::Ceil, UnaryMathOp::Ceil),
        ];

        for (instruction, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![Instruction::PushTemperature, instruction],
            };

            let lowered =
                NativeProgram::from_bytecode("math", EntryKind::Assignment, &program, limits(0, 0))
                    .expect("transcendental functions have native x64 helper-call lowering");

            assert_eq!(
                lowered.ops(),
                &[NativeOp::LoadTemperature, NativeOp::UnaryMath(expected)]
            );
            assert_eq!(lowered.max_stack_depth(), 1);
        }
    }

    #[test]
    fn restricted_static_conditions_accept_analysis_without_fallback() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::Analysis(5),
                Instruction::PushConst(0.5),
                Instruction::Gt,
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "static-analysis",
            EntryKind::StaticCondition,
            &program,
            limits(0, 0),
        )
        .expect("analysis() has a direct native x64 static-condition lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::Analysis(5),
                NativeOp::CompareConst(CompareOp::Gt, 0.5)
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 1);
    }

    #[test]
    fn restricted_entries_accept_supported_limited_exp_without_fallback() {
        let cases = [
            (
                "parameter-default",
                EntryKind::ParameterDefault,
                vec![Instruction::PushParam(0), Instruction::LimitedExp],
                NativeLoweringLimits::new(0, 0, 1, 0, 0),
                vec![
                    NativeOp::LoadParam(0),
                    NativeOp::UnaryMath(UnaryMathOp::LimitedExp),
                ],
            ),
            (
                "static-condition",
                EntryKind::StaticCondition,
                vec![Instruction::PushTemperature, Instruction::LimitedExp],
                limits(0, 0),
                vec![
                    NativeOp::LoadTemperature,
                    NativeOp::UnaryMath(UnaryMathOp::LimitedExp),
                ],
            ),
        ];

        for (case, entry_kind, instructions, limits, expected_ops) in cases {
            let program = BytecodeProgram { instructions };
            let lowered = NativeProgram::from_bytecode(
                format!("limited-exp-{case}"),
                entry_kind,
                &program,
                limits,
            )
            .expect("limited_exp is supported by restricted native entries");

            assert_eq!(lowered.ops(), expected_ops.as_slice(), "{case}");
            assert_eq!(lowered.max_stack_depth(), 1, "{case}");
        }
    }

    #[test]
    fn folds_constant_unary_math_to_exact_literals() {
        // Finite transcendental references use MPFR at 256 bits on exact
        // binary64 inputs, rounded to binary64 independently of host libm.
        let rounded = f64::from_bits;
        let cases = [
            ("exp", Instruction::Exp, 0.5, rounded(0x3ffa_6129_8e1e_069c)),
            ("log", Instruction::Log, 2.5, rounded(0x3fed_5240_f0e0_e078)),
            ("log10", Instruction::Log10, 100.0, 2.0),
            ("sin", Instruction::Sin, 0.5, rounded(0x3fde_aee8_744b_05f0)),
            ("cos", Instruction::Cos, 0.5, rounded(0x3fec_1528_065b_7d50)),
            (
                "tan",
                Instruction::Tan,
                0.25,
                rounded(0x3fd0_5785_a43c_4c56),
            ),
            (
                "sinh",
                Instruction::Sinh,
                0.25,
                rounded(0x3fd0_2acc_d9d0_8102),
            ),
            (
                "cosh",
                Instruction::Cosh,
                0.25,
                rounded(0x3ff0_80ab_05ca_6146),
            ),
            (
                "tanh",
                Instruction::Tanh,
                0.25,
                rounded(0x3fcf_597e_a69a_1c86),
            ),
            (
                "limexp-linear",
                Instruction::Limexp,
                45.0,
                constant_unary_math(UnaryMathOp::Limexp, 45.0),
            ),
            (
                "limexp-negative",
                Instruction::Limexp,
                -50.0,
                constant_unary_math(UnaryMathOp::Limexp, -50.0),
            ),
            (
                "limited-exp-linear",
                Instruction::LimitedExp,
                85.0,
                rspice_veriloga_runtime::rspice_limited_exp(85.0),
            ),
            (
                "limited-exp-negative",
                Instruction::LimitedExp,
                -85.0,
                rspice_veriloga_runtime::rspice_limited_exp(-85.0),
            ),
            (
                "asin",
                Instruction::Asin,
                0.25,
                rounded(0x3fd0_2be9_ce0b_87cd),
            ),
            ("asin-domain-nan", Instruction::Asin, 2.0, f64::NAN),
            (
                "acos",
                Instruction::Acos,
                0.25,
                rounded(0x3ff5_1700_e0c1_4b25),
            ),
            (
                "atan",
                Instruction::Atan,
                0.25,
                rounded(0x3fcf_5b75_f92c_80dd),
            ),
            (
                "asinh",
                Instruction::Asinh,
                0.25,
                rounded(0x3fcf_acfb_2399_e637),
            ),
            (
                "acosh",
                Instruction::Acosh,
                1.25,
                rounded(0x3fe6_2e42_fefa_39ef),
            ),
            (
                "atanh",
                Instruction::Atanh,
                0.25,
                rounded(0x3fd0_58ae_fa81_1452),
            ),
            ("floor", Instruction::Floor, 3.75, 3.75_f64.floor()),
            (
                "floor-negative",
                Instruction::Floor,
                -3.25,
                (-3.25_f64).floor(),
            ),
            ("ceil", Instruction::Ceil, 3.25, 3.25_f64.ceil()),
            (
                "ceil-negative",
                Instruction::Ceil,
                -3.75,
                (-3.75_f64).ceil(),
            ),
        ];

        for (case, instruction, input, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![Instruction::PushConst(input), instruction],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-unary-math",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant unary math folds to a literal");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should only need the folded literal"
            );
            match lowered.ops() {
                [NativeOp::Const(value)] => assert_f64_matches(*value, expected, case),
                other => panic!("{case} should fold to one literal op, got {other:?}"),
            }
        }
    }

    #[test]
    fn lowers_binary_math_functions_as_native_binary_math_ops() {
        let cases = [
            (Instruction::Pow, 2.25, BinaryMathOp::Pow),
            (Instruction::FnPow, 2.25, BinaryMathOp::Pow),
            (Instruction::Atan2, 2.0, BinaryMathOp::Atan2),
            (Instruction::Hypot, 2.0, BinaryMathOp::Hypot),
            (Instruction::Mod, 2.0, BinaryMathOp::Mod),
        ];

        for (instruction, exponent, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(exponent),
                    instruction,
                ],
            };

            let lowered =
                NativeProgram::from_bytecode("math", EntryKind::Assignment, &program, limits(0, 0))
                    .expect("binary math functions have native x64 helper-call lowering");

            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::Const(exponent),
                    NativeOp::BinaryMath(expected),
                ]
            );
            assert_eq!(lowered.max_stack_depth(), 2);
        }
    }

    #[test]
    fn folds_constant_binary_math_to_exact_literals() {
        // Finite transcendental references use MPFR at 256 bits on exact
        // binary64 inputs, rounded to binary64 independently of host libm.
        let rounded = f64::from_bits;
        let cases = [
            ("pow-operator", Instruction::Pow, 2.0, 3.0, 8.0),
            ("fn-pow", Instruction::FnPow, 4.0, 0.5, 2.0),
            ("pow-domain-nan", Instruction::Pow, -4.0, 0.5, f64::NAN),
            (
                "atan2",
                Instruction::Atan2,
                0.5,
                0.25,
                rounded(0x3ff1_b6e1_92eb_be44),
            ),
            (
                "hypot-large",
                Instruction::Hypot,
                1e308,
                1e308,
                rounded(0x7fe9_2c80_954c_51f5),
            ),
            (
                "hypot-small",
                Instruction::Hypot,
                1e-200,
                -1e-200,
                rounded(0x1671_51f6_8876_f410),
            ),
            (
                "atan2-signed-zero",
                Instruction::Atan2,
                -0.0,
                -0.0,
                -std::f64::consts::PI,
            ),
            ("mod", Instruction::Mod, 5.25, 2.0, 5.25_f64 % 2.0),
            (
                "mod-negative-dividend",
                Instruction::Mod,
                -5.25,
                2.0,
                -5.25_f64 % 2.0,
            ),
            (
                "mod-zero-divisor",
                Instruction::Mod,
                5.25,
                0.0,
                5.25_f64 % 0.0,
            ),
        ];

        for (case, instruction, left, right, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(left),
                    Instruction::PushConst(right),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-binary-math",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant binary math folds to a literal");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should only need the folded literal"
            );
            match lowered.ops() {
                [NativeOp::Const(value)] => assert_f64_matches(*value, expected, case),
                other => panic!("{case} should fold to one literal op, got {other:?}"),
            }
        }
    }

    #[test]
    fn lowers_constant_square_power_as_native_square_op() {
        for instruction in [Instruction::Pow, Instruction::FnPow] {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(2.0),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "square",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant-square power has direct native x64 lowering");

            assert_eq!(
                lowered.ops(),
                &[NativeOp::LoadTemperature, NativeOp::Square]
            );
            assert_eq!(lowered.max_stack_depth(), 1);
        }
    }

    #[test]
    fn lowers_constant_identity_power_as_native_base_expression() {
        for instruction in [Instruction::Pow, Instruction::FnPow] {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(1.0),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "identity-power",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant-one power keeps the base expression without helper call");

            assert_eq!(lowered.ops(), &[NativeOp::LoadTemperature]);
            assert_eq!(lowered.max_stack_depth(), 1);
        }
    }

    #[test]
    fn lowers_constant_reciprocal_power_as_native_div_from_const() {
        for instruction in [Instruction::Pow, Instruction::FnPow] {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(-1.0),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "reciprocal-power",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant-minus-one power becomes native reciprocal");

            assert_eq!(
                lowered.ops(),
                &[NativeOp::LoadTemperature, NativeOp::DivFromConst(1.0)]
            );
            assert_eq!(lowered.max_stack_depth(), 1);
        }
    }

    #[test]
    fn lowers_integer_binary_functions_as_native_integer_ops() {
        let cases = [
            (Instruction::BitAnd, IntegerBinaryOp::BitAnd),
            (Instruction::BitOr, IntegerBinaryOp::BitOr),
            (Instruction::BitXor, IntegerBinaryOp::BitXor),
        ];

        for (instruction, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushParam(0),
                    instruction,
                ],
            };

            let lowered =
                NativeProgram::from_bytecode("bits", EntryKind::Assignment, &program, limits(1, 0))
                    .expect("integer binary ops have native x64 helper-call lowering");

            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::LoadParam(0),
                    NativeOp::IntegerBinary(expected),
                ]
            );
            assert_eq!(lowered.max_stack_depth(), 2);
        }
    }

    #[test]
    fn lowers_constant_rhs_bitwise_without_extra_stack_slot() {
        let cases = [
            (
                "bitand",
                Instruction::BitAnd,
                IntegerBinaryOp::BitAnd,
                6.25,
                6,
            ),
            (
                "bitor-negative",
                Instruction::BitOr,
                IntegerBinaryOp::BitOr,
                -1.0,
                -1,
            ),
            (
                "bitxor-nonzero",
                Instruction::BitXor,
                IntegerBinaryOp::BitXor,
                7.0,
                7,
            ),
        ];

        for (case, instruction, expected_op, literal, expected_rhs) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(literal),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "bits-const-rhs",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant RHS bitwise op should lower without an RHS stack slot");

            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::IntegerBinaryConst(expected_op, expected_rhs),
                ],
                "{case}"
            );
            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should not allocate an RHS XMM stack slot"
            );
        }
    }

    #[test]
    fn lowers_constant_rhs_bitwise_identities_as_integer_cast() {
        let cases = [
            ("bitand-all-ones", Instruction::BitAnd, -1.0),
            ("bitor-zero", Instruction::BitOr, 0.0),
            ("bitxor-zero", Instruction::BitXor, -0.0),
        ];

        for (case, instruction, literal) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(literal),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "bits-const-rhs-identity",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant RHS bitwise identity should lower to integer conversion");

            assert_eq!(
                lowered.ops(),
                &[NativeOp::LoadTemperature, NativeOp::IntegerCast],
                "{case} should still integerize the left operand"
            );
            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should not allocate an RHS XMM stack slot"
            );
        }
    }

    #[test]
    fn lowers_constant_lhs_bitwise_without_extra_stack_slot() {
        let cases = [
            (
                "bitand",
                Instruction::BitAnd,
                IntegerBinaryOp::BitAnd,
                6.25,
                6,
            ),
            (
                "bitor-negative",
                Instruction::BitOr,
                IntegerBinaryOp::BitOr,
                -1.0,
                -1,
            ),
            (
                "bitxor-nonzero",
                Instruction::BitXor,
                IntegerBinaryOp::BitXor,
                7.0,
                7,
            ),
        ];

        for (case, instruction, expected_op, literal, expected_lhs) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(literal),
                    Instruction::PushTemperature,
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "bits-const-lhs",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant LHS bitwise op should lower without an LHS stack slot");

            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::IntegerBinaryConst(expected_op, expected_lhs),
                ],
                "{case}"
            );
            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should not allocate an LHS XMM stack slot"
            );
        }
    }

    #[test]
    fn leaves_nonfinite_constant_bitwise_operands_on_the_failing_runtime_path() {
        for instructions in [
            vec![
                Instruction::PushTemperature,
                Instruction::PushConst(f64::INFINITY),
                Instruction::BitAnd,
            ],
            vec![
                Instruction::PushConst(f64::NEG_INFINITY),
                Instruction::PushTemperature,
                Instruction::BitOr,
            ],
        ] {
            let lowered = NativeProgram::from_bytecode(
                "nonfinite-bitwise",
                EntryKind::Assignment,
                &BytecodeProgram { instructions },
                limits(0, 0),
            )
            .expect(
                "invalid bitwise operand remains representable for fail-closed runtime handling",
            );

            assert_eq!(lowered.max_stack_depth(), 2);
            assert!(
                matches!(
                    lowered.ops(),
                    [NativeOp::LoadTemperature, NativeOp::Const(value), NativeOp::IntegerBinary(_)]
                        if !value.is_finite()
                ) || matches!(
                    lowered.ops(),
                    [NativeOp::Const(value), NativeOp::LoadTemperature, NativeOp::IntegerBinary(_)]
                        if !value.is_finite()
                )
            );
        }
    }

    #[test]
    fn lowers_constant_lhs_bitwise_identities_as_integer_cast() {
        let cases = [
            ("bitand-all-ones", Instruction::BitAnd, -1.0),
            ("bitor-zero", Instruction::BitOr, 0.0),
            ("bitxor-zero", Instruction::BitXor, -0.0),
        ];

        for (case, instruction, literal) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(literal),
                    Instruction::PushTemperature,
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "bits-const-lhs-identity",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("constant LHS bitwise identity should lower to integer conversion");

            assert_eq!(
                lowered.ops(),
                &[NativeOp::LoadTemperature, NativeOp::IntegerCast],
                "{case} should still integerize the right operand"
            );
            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should not allocate an LHS XMM stack slot"
            );
        }
    }

    #[test]
    fn lowers_valid_constant_rhs_shifts_without_extra_stack_slot() {
        let cases = [
            ("shl", Instruction::Shl, IntegerBinaryOp::Shl, 2.0, 2),
            ("shr", Instruction::Shr, IntegerBinaryOp::Shr, 3.75, 4),
            (
                "negative-fraction-count",
                Instruction::Shr,
                IntegerBinaryOp::Shr,
                -0.25,
                0,
            ),
        ];

        for (case, instruction, expected_op, count_value, expected_count) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(count_value),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "bits-const-count",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("valid constant RHS shifts have immediate native lowering");

            assert_eq!(
                lowered.ops(),
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::IntegerShiftConst(expected_op, expected_count),
                ],
                "{case}"
            );
            assert_eq!(lowered.max_stack_depth(), 1, "{case}");
        }
    }

    #[test]
    fn folds_safe_constant_integer_binary_ops_to_exact_literals() {
        let cases = [
            ("shl", Instruction::Shl, 3.0, 2.0, ((3_i64) << 2) as f64),
            ("shr", Instruction::Shr, -16.0, 2.0, 1_073_741_820.0),
            (
                "bitand",
                Instruction::BitAnd,
                13.0,
                6.0,
                (13_i64 & 6) as f64,
            ),
            ("bitor", Instruction::BitOr, 8.0, 3.0, (8_i64 | 3) as f64),
            (
                "bitxor",
                Instruction::BitXor,
                15.0,
                6.0,
                (15_i64 ^ 6) as f64,
            ),
            (
                "rounds-operands",
                Instruction::BitAnd,
                13.75,
                6.25,
                (14_i64 & 6) as f64,
            ),
        ];

        for (case, instruction, left, right, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(left),
                    Instruction::PushConst(right),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-integer-binary",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("safe constant integer binary op folds to a literal");

            assert_eq!(
                lowered.max_stack_depth(),
                1,
                "{case} should only need the folded literal"
            );
            assert_eq!(
                lowered.ops(),
                &[NativeOp::Const(expected)],
                "{case} should fold to an exact helper-equivalent literal"
            );
        }
    }

    #[test]
    fn folds_unsigned_out_of_width_constant_shift_counts_to_zero() {
        let cases = [
            ("left-shift-negative", Instruction::Shl, 3.0, -1.0),
            ("left-shift-too-wide", Instruction::Shl, 3.0, 64.0),
            ("right-shift-too-wide", Instruction::Shr, 3.0, 64.0),
        ];

        for (case, instruction, left, right) in cases {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(left),
                    Instruction::PushConst(right),
                    instruction,
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                "literal-out-of-width-shift",
                EntryKind::Assignment,
                &program,
                limits(0, 0),
            )
            .expect("out-of-width constant shift is a defined zero result");

            assert_eq!(lowered.max_stack_depth(), 1, "{case}");
            assert_eq!(
                lowered.ops(),
                &[NativeOp::Const(0.0)],
                "{case} should fold with the shared logical-shift contract"
            );
        }
    }

    #[test]
    fn leaves_nonfinite_constant_shift_counts_on_the_failing_runtime_path() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(f64::NAN),
                Instruction::Shl,
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "nonfinite-shift",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect("nonfinite shift count remains representable for fail-closed runtime handling");

        assert_eq!(lowered.ops().len(), 3);
        assert_eq!(lowered.ops()[0], NativeOp::LoadTemperature);
        assert!(matches!(lowered.ops()[1], NativeOp::Const(value) if value.is_nan()));
        assert_eq!(
            lowered.ops()[2],
            NativeOp::IntegerBinary(IntegerBinaryOp::Shl)
        );
    }

    #[test]
    fn lowers_table_model_ops_as_native_table_ops() {
        let cases = [(Instruction::TableLookup(2), NativeOp::TableLookup(2))];

        for (instruction, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![Instruction::PushTemperature, instruction],
            };

            let lowered = NativeProgram::from_bytecode(
                "table",
                EntryKind::Assignment,
                &program,
                limits(0, 0).with_lookup_table_count(4),
            )
            .expect("table model ops have native x64 helper-call lowering");

            assert_eq!(lowered.ops(), &[NativeOp::LoadTemperature, expected]);
            assert_eq!(lowered.max_stack_depth(), 1);
        }
    }

    #[test]
    fn lowers_limit_state_as_native_stateful_op() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(0.5),
                Instruction::LimitState(2),
            ],
        };

        let lowered =
            NativeProgram::from_bytecode("limit", EntryKind::Assignment, &program, limits(0, 0))
                .expect("limit state has native x64 lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadTemperature,
                NativeOp::Const(0.5),
                NativeOp::LimitState(2),
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 2);
    }

    #[test]
    fn lowering_rejects_limit_state_without_value_and_step() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushTemperature, Instruction::LimitState(0)],
        };

        let error = NativeProgram::from_bytecode(
            "bad-limit",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect_err("limit state requires value and step operands");
        let msg = error.to_string();
        assert!(
            msg.contains("LimitState requires stack depth 2"),
            "got: {msg}"
        );
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowers_above_state_as_native_context_detector() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(0.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(1.0),
                Instruction::AboveState(7),
            ],
        };

        let lowered =
            NativeProgram::from_bytecode("above", EntryKind::Assignment, &program, limits(0, 0))
                .expect("above state has native x64 lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadTemperature,
                NativeOp::Const(0.0),
                NativeOp::Const(0.0),
                NativeOp::Const(1.0),
                NativeOp::AboveState(7),
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 4);
    }

    #[test]
    fn constant_above_state_is_not_folded_away() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushConst(2.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(1.0),
                Instruction::AboveState(7),
            ],
        };
        let lowered = NativeProgram::from_bytecode(
            "above-literal",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect("constant above must retain event history");

        assert!(matches!(
            lowered.ops().last(),
            Some(NativeOp::AboveState(7))
        ));
        assert_eq!(lowered.max_stack_depth(), 4);
    }

    #[test]
    fn lowers_timer_state_as_native_context_event() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushConst(1.0),
                Instruction::PushConst(0.5),
                Instruction::PushConst(0.0),
                Instruction::PushConst(1.0),
                Instruction::TimerState(3),
            ],
        };

        let lowered =
            NativeProgram::from_bytecode("timer", EntryKind::Assignment, &program, limits(0, 0))
                .expect("timer state has native x64 helper-call lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::Const(1.0),
                NativeOp::Const(0.5),
                NativeOp::Const(0.0),
                NativeOp::Const(1.0),
                NativeOp::TimerState(3),
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 4);
    }

    #[test]
    fn lowering_rejects_timer_state_without_start_and_period() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushConst(1.0), Instruction::TimerState(0)],
        };

        let error = NativeProgram::from_bytecode(
            "bad-timer",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect_err("timer state requires four operands");
        let msg = error.to_string();
        assert!(
            msg.contains("TimerState requires stack depth 4"),
            "got: {msg}"
        );
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowering_rejects_timer_state_in_restricted_entry_kinds() {
        for (entry_kind, expected) in [
            (EntryKind::StaticCondition, "StaticCondition TimerState"),
            (EntryKind::ParameterDefault, "ParameterDefault TimerState"),
        ] {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(0.5),
                    Instruction::PushConst(0.0),
                    Instruction::PushConst(1.0),
                    Instruction::TimerState(0),
                ],
            };

            let error =
                NativeProgram::from_bytecode("bad-timer-entry", entry_kind, &program, limits(0, 0))
                    .expect_err("timer state must stay out of restricted entries");
            let msg = error.to_string();
            assert!(msg.contains(expected), "{entry_kind:?}: got {msg}");
            assert!(
                msg.contains("no interpreter fallback"),
                "{entry_kind:?}: got {msg}"
            );
        }
    }

    #[test]
    fn lowers_transition_state_as_native_context_filter() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(0.2),
                Instruction::PushConst(0.4),
                Instruction::PushConst(0.4),
                Instruction::TransitionState(3),
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "transition",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect("transition state has native x64 helper-call lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadTemperature,
                NativeOp::Const(0.2),
                NativeOp::Const(0.4),
                NativeOp::Const(0.4),
                NativeOp::TransitionState(3),
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 4);
    }

    #[test]
    fn lowering_rejects_transition_state_without_all_operands() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(0.2),
                Instruction::PushConst(0.4),
                Instruction::TransitionState(0),
            ],
        };

        let error = NativeProgram::from_bytecode(
            "bad-transition",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect_err("transition state requires input, delay, rise, and fall operands");
        let msg = error.to_string();
        assert!(
            msg.contains("TransitionState requires stack depth 4"),
            "got: {msg}"
        );
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowering_rejects_transition_state_in_restricted_entry_kinds() {
        for (entry_kind, expected) in [
            (
                EntryKind::StaticCondition,
                "StaticCondition TransitionState",
            ),
            (
                EntryKind::ParameterDefault,
                "ParameterDefault TransitionState",
            ),
        ] {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(0.2),
                    Instruction::PushConst(0.4),
                    Instruction::PushConst(0.4),
                    Instruction::TransitionState(0),
                ],
            };

            let error = NativeProgram::from_bytecode(
                "bad-transition-entry",
                entry_kind,
                &program,
                limits(0, 0),
            )
            .expect_err("transition state must stay out of restricted entries");
            let msg = error.to_string();
            assert!(msg.contains(expected), "{entry_kind:?}: got {msg}");
            assert!(
                msg.contains("no interpreter fallback"),
                "{entry_kind:?}: got {msg}"
            );
        }
    }

    #[test]
    fn lowers_slew_state_as_native_context_filter() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(2.0),
                Instruction::PushConst(3.0),
                Instruction::SlewState(4),
            ],
        };

        let lowered =
            NativeProgram::from_bytecode("slew", EntryKind::Assignment, &program, limits(0, 0))
                .expect("slew state has native x64 helper-call lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadTemperature,
                NativeOp::Const(2.0),
                NativeOp::Const(3.0),
                NativeOp::SlewState(4),
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 3);
    }

    #[test]
    fn lowers_slew_derivative_as_independent_six_operand_branch_action() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushConst(10.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(2.0),
                Instruction::PushConst(0.25),
                Instruction::PushConst(-2.0),
                Instruction::PushConst(-0.25),
                Instruction::SlewStateDerivative(4),
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "slew-derivative-first",
            EntryKind::Jacobian,
            &program,
            limits(0, 0),
        )
        .expect("slew derivative lowers without a preceding primal instruction");

        assert!(matches!(
            lowered.ops().last(),
            Some(NativeOp::SlewStateDerivative(4))
        ));
        assert_eq!(lowered.max_stack_depth(), 6);
    }

    #[test]
    fn lowering_rejects_slew_state_without_all_operands() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(2.0),
                Instruction::SlewState(0),
            ],
        };

        let error =
            NativeProgram::from_bytecode("bad-slew", EntryKind::Assignment, &program, limits(0, 0))
                .expect_err("slew state requires input, positive slew, and negative slew operands");
        let msg = error.to_string();
        assert!(
            msg.contains("SlewState requires stack depth 3"),
            "got: {msg}"
        );
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowering_rejects_slew_state_in_restricted_entry_kinds() {
        for (entry_kind, expected) in [
            (EntryKind::StaticCondition, "StaticCondition SlewState"),
            (EntryKind::ParameterDefault, "ParameterDefault SlewState"),
        ] {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(2.0),
                    Instruction::PushConst(3.0),
                    Instruction::SlewState(0),
                ],
            };

            let error =
                NativeProgram::from_bytecode("bad-slew-entry", entry_kind, &program, limits(0, 0))
                    .expect_err("slew state must stay out of restricted entries");
            let msg = error.to_string();
            assert!(msg.contains(expected), "{entry_kind:?}: got {msg}");
            assert!(
                msg.contains("no interpreter fallback"),
                "{entry_kind:?}: got {msg}"
            );
        }
    }

    #[test]
    fn lowers_absdelay_state_as_native_context_buffer() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(0.5),
                Instruction::AbsDelayState(5),
            ],
        };

        let lowered =
            NativeProgram::from_bytecode("absdelay", EntryKind::Assignment, &program, limits(0, 0))
                .expect("absdelay state has native x64 helper-call lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadTemperature,
                NativeOp::Const(0.5),
                NativeOp::AbsDelayState(5),
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 2);
    }

    #[test]
    fn lowering_rejects_absdelay_state_without_value_and_delay() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushTemperature, Instruction::AbsDelayState(0)],
        };

        let error = NativeProgram::from_bytecode(
            "bad-absdelay",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect_err("absdelay state requires input and delay operands");
        let msg = error.to_string();
        assert!(
            msg.contains("AbsDelayState requires stack depth 2"),
            "got: {msg}"
        );
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowering_rejects_absdelay_state_in_restricted_entry_kinds() {
        for (entry_kind, expected) in [
            (EntryKind::StaticCondition, "StaticCondition AbsDelayState"),
            (
                EntryKind::ParameterDefault,
                "ParameterDefault AbsDelayState",
            ),
        ] {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(0.5),
                    Instruction::AbsDelayState(0),
                ],
            };

            let error = NativeProgram::from_bytecode(
                "bad-absdelay-entry",
                entry_kind,
                &program,
                limits(0, 0),
            )
            .expect_err("absdelay state must stay out of restricted entries");
            let msg = error.to_string();
            assert!(msg.contains(expected), "{entry_kind:?}: got {msg}");
            assert!(
                msg.contains("no interpreter fallback"),
                "{entry_kind:?}: got {msg}"
            );
        }
    }

    #[test]
    fn lowers_cross_state_as_native_context_detector() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(1.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(0.0),
                Instruction::PushConst(1.0),
                Instruction::CrossState(4),
            ],
        };

        let lowered =
            NativeProgram::from_bytecode("cross", EntryKind::Assignment, &program, limits(0, 0))
                .expect("cross state has native x64 helper-call lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadTemperature,
                NativeOp::Const(1.0),
                NativeOp::Const(0.0),
                NativeOp::Const(0.0),
                NativeOp::Const(1.0),
                NativeOp::CrossState(4),
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 5);
    }

    #[test]
    fn lowering_rejects_cross_state_without_value_and_direction() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushTemperature, Instruction::CrossState(0)],
        };

        let error = NativeProgram::from_bytecode(
            "bad-cross",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect_err("cross state requires all event operands");
        let msg = error.to_string();
        assert!(
            msg.contains("CrossState requires stack depth 5"),
            "got: {msg}"
        );
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowering_rejects_cross_state_in_restricted_entry_kinds() {
        for (entry_kind, expected) in [
            (EntryKind::StaticCondition, "StaticCondition CrossState"),
            (EntryKind::ParameterDefault, "ParameterDefault CrossState"),
        ] {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(1.0),
                    Instruction::PushConst(0.0),
                    Instruction::PushConst(0.0),
                    Instruction::PushConst(1.0),
                    Instruction::CrossState(0),
                ],
            };

            let error =
                NativeProgram::from_bytecode("bad-cross-entry", entry_kind, &program, limits(0, 0))
                    .expect_err("cross state must stay out of restricted entries");
            let msg = error.to_string();
            assert!(msg.contains(expected), "{entry_kind:?}: got {msg}");
            assert!(
                msg.contains("no interpreter fallback"),
                "{entry_kind:?}: got {msg}"
            );
        }
    }

    #[test]
    fn lowers_last_crossing_state_as_native_context_history() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::PushConst(1.0),
                Instruction::LastCrossingState(4),
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "last-crossing",
            EntryKind::Assignment,
            &program,
            limits(0, 0),
        )
        .expect("last_crossing has native helper-call lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadTemperature,
                NativeOp::Const(1.0),
                NativeOp::LastCrossingState(4),
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 2);
    }

    #[test]
    fn lowers_laplace_state_when_filter_count_is_known() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushTemperature, Instruction::LaplaceState(0)],
        };

        let lowered = NativeProgram::from_bytecode(
            "laplace",
            EntryKind::StampValue,
            &program,
            limits(0, 0).with_laplace_filter_count(1),
        )
        .expect("Laplace filter state has native helper lowering");

        assert_eq!(
            lowered.ops(),
            &[NativeOp::LoadTemperature, NativeOp::LaplaceState(0)]
        );
        assert_eq!(lowered.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_laplace_derivative_as_a_distinct_read_only_action() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushTemperature,
                Instruction::LaplaceStateDerivative(0),
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "laplace-derivative",
            EntryKind::Jacobian,
            &program,
            limits(0, 0).with_laplace_filter_count(1),
        )
        .expect("Laplace derivative has native read-only helper lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadTemperature,
                NativeOp::LaplaceStateDerivative(0),
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 1);
    }

    #[test]
    fn lowering_rejects_laplace_state_outside_known_filters() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushTemperature, Instruction::LaplaceState(1)],
        };

        let error = NativeProgram::from_bytecode(
            "bad-laplace",
            EntryKind::StampValue,
            &program,
            limits(0, 0).with_laplace_filter_count(1),
        )
        .expect_err("Laplace filter id outside compiled table must fail closed");
        let msg = error.to_string();
        assert!(msg.contains("LaplaceState filter 1"), "got: {msg}");
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowers_zi_state_when_filter_count_is_known() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushConst(1.0),
                Instruction::PushConst(1.0),
                Instruction::PushConst(1.0),
                Instruction::PushConst(0.0),
                Instruction::PushTemperature,
                Instruction::PushConst(0.0),
                Instruction::ZiState(Box::new(ZiRuntimeLayout::unit_coefficients(0))),
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "zi",
            EntryKind::StampValue,
            &program,
            limits(0, 0).with_zi_filter_count(1),
        )
        .expect("zi filter state has native helper lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::Const(1.0),
                NativeOp::Const(1.0),
                NativeOp::Const(1.0),
                NativeOp::Const(0.0),
                NativeOp::LoadTemperature,
                NativeOp::Const(0.0),
                NativeOp::ZiState(ZiRuntimeLayout::unit_coefficients(0)),
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 6);
    }

    #[test]
    fn canonical_zi_directness_is_owned_by_the_entry_kind() {
        for entry_kind in [
            EntryKind::Assignment,
            EntryKind::ParameterDefault,
            EntryKind::StaticCondition,
        ] {
            assert!(
                !entry_kind_has_direct_zi_assignment(entry_kind),
                "{entry_kind:?} must not impose the direct-branch transition rule"
            );
        }
        for entry_kind in [
            EntryKind::StampValue,
            EntryKind::Jacobian,
            EntryKind::ReactiveJacobian,
        ] {
            assert!(
                entry_kind_has_direct_zi_assignment(entry_kind),
                "{entry_kind:?} must impose the direct-branch transition rule"
            );
        }
    }

    #[test]
    fn lowering_rejects_zi_state_outside_known_filters() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushConst(1.0),
                Instruction::PushConst(1.0),
                Instruction::PushConst(1.0),
                Instruction::PushConst(0.0),
                Instruction::PushTemperature,
                Instruction::PushConst(0.0),
                Instruction::ZiState(Box::new(ZiRuntimeLayout::unit_coefficients(1))),
            ],
        };

        let error = NativeProgram::from_bytecode(
            "bad-zi",
            EntryKind::StampValue,
            &program,
            limits(0, 0).with_zi_filter_count(1),
        )
        .expect_err("zi filter id outside compiled table must fail closed");
        let msg = error.to_string();
        assert!(msg.contains("ZiState filter 1"), "got: {msg}");
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowers_large_signal_noise_sources_as_native_zero_ops() {
        let cases = [
            (
                "white",
                vec![Instruction::PushTemperature, Instruction::WhiteNoise],
                &[NativeOp::LoadTemperature, NativeOp::WhiteNoise][..],
                1,
            ),
            (
                "flicker",
                vec![
                    Instruction::PushTemperature,
                    Instruction::PushConst(1.0),
                    Instruction::FlickerNoise,
                ],
                &[
                    NativeOp::LoadTemperature,
                    NativeOp::Const(1.0),
                    NativeOp::FlickerNoise,
                ][..],
                2,
            ),
        ];

        for (name, instructions, expected, expected_depth) in cases {
            let program = BytecodeProgram { instructions };

            let lowered = NativeProgram::from_bytecode(
                format!("noise-{name}"),
                EntryKind::StampValue,
                &program,
                limits(0, 0),
            )
            .expect("large-signal noise source has native x64 zero lowering");

            assert_eq!(lowered.ops(), expected, "{name}");
            assert_eq!(lowered.max_stack_depth(), expected_depth, "{name}");
        }
    }

    #[test]
    fn lowering_rejects_noise_sources_without_required_operands() {
        let cases = [
            (
                "WhiteNoise",
                vec![Instruction::WhiteNoise],
                "WhiteNoise requires stack depth 1",
            ),
            (
                "FlickerNoise",
                vec![Instruction::PushTemperature, Instruction::FlickerNoise],
                "FlickerNoise requires stack depth 2",
            ),
        ];

        for (name, instructions, expected) in cases {
            let program = BytecodeProgram { instructions };

            let error = NativeProgram::from_bytecode(
                "bad-noise",
                EntryKind::StampValue,
                &program,
                limits(0, 0),
            )
            .expect_err("malformed noise bytecode must fail closed");
            let msg = error.to_string();
            assert!(msg.contains(expected), "{name}: got {msg}");
            assert!(msg.contains("no interpreter fallback"), "{name}: got {msg}");
        }
    }

    #[test]
    fn lowering_rejects_table_model_ops_outside_known_tables() {
        let cases = [(
            "TableLookup",
            Instruction::TableLookup(1),
            "TableLookup table 1",
        )];

        for (name, instruction, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![Instruction::PushTemperature, instruction],
            };
            let limits = NativeLoweringLimits::new(0, 0, 0, 0, 0).with_lookup_table_count(1);

            let error =
                NativeProgram::from_bytecode("bad", EntryKind::Assignment, &program, limits)
                    .expect_err("table id outside registered lookup tables must fail closed");
            let msg = error.to_string();
            assert!(msg.contains(expected), "{name}: got {msg}");
            assert!(msg.contains("no interpreter fallback"), "{name}: got {msg}");
        }
    }

    #[test]
    fn lowers_terminal_to_ground_voltage_without_usize_sentinel() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushVoltage(
                0,
                crate::expr_converter::GROUND_NODE,
            )],
        };

        let lowered =
            NativeProgram::from_bytecode("res", EntryKind::StampValue, &program, limits(1, 0))
                .expect("lower terminal-to-ground voltage");

        assert_eq!(
            lowered.ops(),
            &[NativeOp::LoadVoltage {
                pos: VoltageNode::Terminal(0),
                neg: VoltageNode::Ground,
            }]
        );
        assert_eq!(lowered.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_ground_to_terminal_voltage_without_usize_sentinel() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushVoltage(
                crate::expr_converter::GROUND_NODE,
                0,
            )],
        };

        let lowered =
            NativeProgram::from_bytecode("res", EntryKind::StampValue, &program, limits(1, 0))
                .expect("lower ground-to-terminal voltage");

        assert_eq!(
            lowered.ops(),
            &[NativeOp::LoadVoltage {
                pos: VoltageNode::Ground,
                neg: VoltageNode::Terminal(0),
            }]
        );
        assert_eq!(lowered.max_stack_depth(), 1);
    }

    #[test]
    fn lowers_unified_internal_voltage_index_when_internal_count_is_known() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushVoltage(1, 2)],
        };

        let lowered =
            NativeProgram::from_bytecode("int", EntryKind::StampValue, &program, limits(2, 1))
                .expect("lower terminal-to-internal voltage");

        assert_eq!(
            lowered.ops(),
            &[NativeOp::LoadVoltage {
                pos: VoltageNode::Terminal(1),
                neg: VoltageNode::Internal(0),
            }]
        );
    }

    #[test]
    fn lowering_rejects_unified_voltage_index_outside_known_nodes() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushVoltage(
                3,
                crate::expr_converter::GROUND_NODE,
            )],
        };

        let error =
            NativeProgram::from_bytecode("bad", EntryKind::StampValue, &program, limits(2, 1))
                .expect_err("node outside terminals plus internals must fail closed");
        let msg = error.to_string();
        assert!(msg.contains("PushVoltage unified node 3"), "got: {msg}");
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowering_rejects_direct_internal_voltage_outside_known_nodes() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushInternalVoltage(1)],
        };

        let error =
            NativeProgram::from_bytecode("bad", EntryKind::StampValue, &program, limits(0, 1))
                .expect_err("direct internal voltage outside known internals must fail closed");
        let msg = error.to_string();
        assert!(
            msg.contains("PushInternalVoltage internal node 1"),
            "got: {msg}"
        );
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowers_terminal_pair_current_probe_when_terminals_are_known() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushCurrent(0, 1)],
        };
        let available = [1];

        let lowered = NativeProgram::from_bytecode(
            "probe",
            EntryKind::StampValue,
            &program,
            limits(2, 0).with_available_current_pairs(&available),
        )
        .expect("terminal-pair current probes are native-loadable");

        assert_eq!(lowered.ops(), &[NativeOp::LoadCurrent(1)]);
        assert_eq!(lowered.max_stack_depth(), 1);
        assert_eq!(lowered.current_pair_dependencies(), &[1]);
    }

    #[test]
    fn lowers_terminal_to_ground_current_probe_when_pair_is_available() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushCurrent(
                0,
                crate::expr_converter::GROUND_NODE,
            )],
        };
        let available =
            [
                current_pair_index("probe".into(), 0, crate::expr_converter::GROUND_NODE, 2)
                    .unwrap(),
            ];

        let lowered = NativeProgram::from_bytecode(
            "probe",
            EntryKind::StampValue,
            &program,
            limits(2, 0).with_available_current_pairs(&available),
        )
        .expect("terminal-to-ground current probes are native-loadable");

        assert_eq!(lowered.ops(), &[NativeOp::LoadCurrent(2)]);
        assert_eq!(lowered.max_stack_depth(), 1);
        assert_eq!(lowered.current_pair_dependencies(), &[2]);
    }

    #[test]
    fn lowers_ground_to_terminal_current_probe_when_pair_is_available() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushCurrent(
                crate::expr_converter::GROUND_NODE,
                0,
            )],
        };
        let available =
            [
                current_pair_index("probe".into(), crate::expr_converter::GROUND_NODE, 0, 2)
                    .unwrap(),
            ];

        let lowered = NativeProgram::from_bytecode(
            "probe",
            EntryKind::StampValue,
            &program,
            limits(2, 0).with_available_current_pairs(&available),
        )
        .expect("ground-to-terminal current probes are native-loadable");

        assert_eq!(lowered.ops(), &[NativeOp::LoadCurrent(6)]);
        assert_eq!(lowered.max_stack_depth(), 1);
        assert_eq!(lowered.current_pair_dependencies(), &[6]);
    }

    #[test]
    fn lowering_rejects_current_probe_before_pair_is_available() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushCurrent(0, 1)],
        };

        let error =
            NativeProgram::from_bytecode("probe", EntryKind::StampValue, &program, limits(2, 0))
                .expect_err("current probes must not read unavailable terminal-pair slots");
        let msg = error.to_string();
        assert!(
            msg.contains("PushCurrent terminal pair 0,1 unavailable"),
            "got: {msg}"
        );
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowering_rejects_current_probe_outside_terminal_pairs() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushCurrent(0, 2)],
        };

        let error =
            NativeProgram::from_bytecode("probe", EntryKind::StampValue, &program, limits(2, 1))
                .expect_err("current probes outside terminal pair matrix must fail closed");
        let msg = error.to_string();
        assert!(msg.contains("PushCurrent terminal pair 0,2"), "got: {msg}");
        assert!(msg.contains("native JIT"));
        assert!(msg.contains("no interpreter fallback"));
    }

    #[test]
    fn lowers_unified_current_probe_from_prior_contribution_alias() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushCurrent(
                2,
                crate::expr_converter::GROUND_NODE,
            )],
        };
        let probes = [PriorCurrentProbe {
            pos: 2,
            neg: crate::expr_converter::GROUND_NODE,
            current_index: 7,
            inverted: false,
        }];

        let lowered = NativeProgram::from_bytecode(
            "probe",
            EntryKind::Jacobian,
            &program,
            limits(2, 1).with_prior_current_probes(&probes),
        )
        .expect("internal current probes with exact prior aliases are native-loadable");

        assert_eq!(lowered.ops(), &[NativeOp::LoadPriorCurrent(7)]);
        assert_eq!(lowered.max_stack_depth(), 1);
        assert!(lowered.current_pair_dependencies().is_empty());
        assert_eq!(lowered.prior_current_dependencies(), &[7]);
    }

    #[test]
    fn lowers_reversed_prior_current_probe_alias() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushCurrent(
                crate::expr_converter::GROUND_NODE,
                2,
            )],
        };
        let probes = [PriorCurrentProbe {
            pos: crate::expr_converter::GROUND_NODE,
            neg: 2,
            current_index: 3,
            inverted: true,
        }];

        let lowered = NativeProgram::from_bytecode(
            "probe",
            EntryKind::Jacobian,
            &program,
            limits(2, 1).with_prior_current_probes(&probes),
        )
        .expect("reverse prior current aliases are native-loadable");

        assert_eq!(
            lowered.ops(),
            &[NativeOp::LoadPriorCurrent(3), NativeOp::Neg]
        );
        assert_eq!(lowered.max_stack_depth(), 1);
        assert_eq!(lowered.prior_current_dependencies(), &[3]);
    }

    #[test]
    fn lowers_multiple_prior_current_probe_aliases_as_sum() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushCurrent(
                2,
                crate::expr_converter::GROUND_NODE,
            )],
        };
        let probes = [
            PriorCurrentProbe {
                pos: 2,
                neg: crate::expr_converter::GROUND_NODE,
                current_index: 1,
                inverted: false,
            },
            PriorCurrentProbe {
                pos: 2,
                neg: crate::expr_converter::GROUND_NODE,
                current_index: 4,
                inverted: false,
            },
        ];

        let lowered = NativeProgram::from_bytecode(
            "probe",
            EntryKind::Jacobian,
            &program,
            limits(2, 1).with_prior_current_probes(&probes),
        )
        .expect("multiple exact prior current aliases are summed natively");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadPriorCurrent(1),
                NativeOp::LoadPriorCurrent(4),
                NativeOp::Add,
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 2);
        assert_eq!(lowered.prior_current_dependencies(), &[1, 4]);
    }

    #[test]
    fn lowering_rejects_param_given_outside_known_parameters() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushParamGiven(1)],
        };
        let limits = NativeLoweringLimits::new(0, 0, 1, 0, 0);

        let error = NativeProgram::from_bytecode("bad", EntryKind::StampValue, &program, limits)
            .expect_err("parameter-given index outside known parameters must fail closed");
        let msg = error.to_string();
        assert!(msg.contains("PushParamGiven parameter 1"), "got: {msg}");
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowering_rejects_port_connected_outside_known_terminals() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::PushPortConnected(2)],
        };
        let limits = NativeLoweringLimits::new(2, 0, 0, 0, 0);

        let error = NativeProgram::from_bytecode("bad", EntryKind::StampValue, &program, limits)
            .expect_err("port-connected index outside known terminals must fail closed");
        let msg = error.to_string();
        assert!(msg.contains("PushPortConnected terminal 2"), "got: {msg}");
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowering_rejects_direct_indexed_loads_outside_known_storage() {
        let cases = [
            (
                "PushParam",
                Instruction::PushParam(1),
                NativeLoweringLimits::new(0, 0, 1, 0, 0),
                "PushParam parameter 1",
            ),
            (
                "PushVariable",
                Instruction::PushVariable(1),
                NativeLoweringLimits::new(0, 0, 0, 1, 0),
                "PushVariable variable 1",
            ),
            (
                "PushBranchCurrent",
                Instruction::PushBranchCurrent(1),
                NativeLoweringLimits::new(0, 0, 0, 0, 1),
                "PushBranchCurrent branch unknown 1",
            ),
        ];

        for (name, instruction, limits, expected) in cases {
            let program = BytecodeProgram {
                instructions: vec![instruction],
            };

            let error =
                NativeProgram::from_bytecode("bad", EntryKind::StampValue, &program, limits)
                    .unwrap_err();
            let msg = error.to_string();
            assert!(msg.contains(expected), "{name}: {msg}");
            assert!(msg.contains("no interpreter fallback"), "{name}: {msg}");
        }
    }

    #[test]
    fn lowers_dynamic_variable_read_when_range_is_known() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushParam(0),
                Instruction::push_variable_dyn(2, 3, 1),
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "dyn-read",
            EntryKind::StampValue,
            &program,
            NativeLoweringLimits::new(0, 0, 1, 5, 0),
        )
        .expect("dynamic variable reads inside known storage have native lowering");

        assert_eq!(
            lowered.ops(),
            &[
                NativeOp::LoadParam(0),
                NativeOp::LoadVariableDyn {
                    base: 2,
                    len: 3,
                    lower: 1
                }
            ]
        );
        assert_eq!(lowered.max_stack_depth(), 1);
    }

    #[test]
    fn folds_constant_dynamic_variable_read_to_direct_load() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushConst(2.49),
                Instruction::push_variable_dyn(2, 3, 1),
            ],
        };

        let lowered = NativeProgram::from_bytecode(
            "const-dyn-read",
            EntryKind::StampValue,
            &program,
            NativeLoweringLimits::new(0, 0, 0, 5, 0),
        )
        .expect("in-range constant dynamic variable read lowers directly");

        assert_eq!(lowered.ops(), &[NativeOp::LoadVariable(3)]);
        assert_eq!(lowered.max_stack_depth(), 1);
    }

    #[test]
    fn preserves_unsafe_constant_dynamic_variable_reads_on_helper_path() {
        for (name, raw_index, lower) in [
            ("nan", f64::NAN, 0),
            ("infinity", f64::INFINITY, 0),
            ("huge finite", 1.0e300, i64::MAX),
            ("out of range", 2.0, 0),
        ] {
            let program = BytecodeProgram {
                instructions: vec![
                    Instruction::PushConst(raw_index),
                    Instruction::push_variable_dyn(0, 1, lower),
                ],
            };

            let lowered = NativeProgram::from_bytecode(
                name,
                EntryKind::StampValue,
                &program,
                NativeLoweringLimits::new(0, 0, 0, 1, 0),
            )
            .expect("known dynamic variable range lowers natively");

            match lowered.ops() {
                [
                    NativeOp::Const(actual),
                    NativeOp::LoadVariableDyn {
                        base: 0,
                        len: 1,
                        lower: actual_lower,
                    },
                ] if raw_index.is_nan() == actual.is_nan()
                    && (raw_index.is_nan() || actual.to_bits() == raw_index.to_bits())
                    && *actual_lower == lower => {}
                other => panic!("{name}: expected helper-path dynamic read, got {other:?}"),
            }
            assert_eq!(lowered.max_stack_depth(), 1);
        }
    }

    #[test]
    fn lowering_rejects_dynamic_variable_read_outside_known_storage() {
        let program = BytecodeProgram {
            instructions: vec![
                Instruction::PushParam(0),
                Instruction::push_variable_dyn(3, 3, 1),
            ],
        };

        let error = NativeProgram::from_bytecode(
            "bad-dyn-read",
            EntryKind::StampValue,
            &program,
            NativeLoweringLimits::new(0, 0, 1, 5, 0),
        )
        .expect_err("dynamic variable range outside storage must fail closed");
        let msg = error.to_string();
        assert!(
            msg.contains("PushVariableDyn variable range 3..6 outside storage length 5"),
            "got: {msg}"
        );
        assert!(msg.contains("no interpreter fallback"), "got: {msg}");
    }

    #[test]
    fn lowering_rejects_unbalanced_stack() {
        let program = BytecodeProgram {
            instructions: vec![Instruction::Add],
        };

        let error =
            NativeProgram::from_bytecode("bad", EntryKind::StampValue, &program, limits(0, 0))
                .expect_err("binary op without operands must fail");
        assert!(error.to_string().contains("stack"));
    }
}
