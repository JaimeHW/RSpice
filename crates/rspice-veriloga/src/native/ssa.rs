//! Typed, effect-annotated SSA consumed by every native machine backend.
//!
//! Architecture-neutral lowering currently delivers postfix `NativeOp`s.  The
//! native backends immediately lift that stream into explicit values so machine
//! code generation never has to trust an implicit operand stack.  Expressions
//! are single-block today; keeping the block and terminator explicit makes
//! control-flow extension possible without changing the value model.
//!
//! The block model here is complete — typed block parameters, `Jump` and
//! `Branch` terminators, a verifier, and three backends that emit real
//! branches for it — and since W-F3c the shipped route builds multi-block
//! programs with it: the default plan's residual, Jacobian and
//! reactive-Jacobian entries come off the CFG through [`ProgramBuilder`], so
//! `Terminator`, `Edge` and the whole builder are shipped constructors now.
//!
//! [`Program::with_branching_conditionals`] and its splitter are the other way
//! to a block program: they re-express a postfix lift's select form as a
//! diamond, which [`Program::lower_executable`] does whenever a program needs
//! guarded conditionals.

#![cfg_attr(not(feature = "native"), allow(dead_code))]

use crate::jit::expr::{
    CompareOp, IntegerBinaryOp, LogicalOp, NativeOp, NativeProgram, UnaryMathOp,
    native_op_stack_effect,
};
use crate::jit::spice::SpiceFunction;
use crate::jit::value_cache::{native_op_hash, native_ops_are_codegen_identical};
use crate::jit::{JitError, JitResult};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::hash::{Hash, Hasher};

mod register_scan;

#[cfg(all(test, feature = "native", target_arch = "x86_64"))]
pub(crate) use register_scan::tangled_program_for_test;
use register_scan::{
    RegisterPlan, Timeline, marshals_its_operands, plan_registers, publishes_its_operand,
    register_holding,
};

const MODEL: &str = "native-ssa";

pub(crate) const INLINE_DYNAMIC_LOWER_ABS_LIMIT: i64 = 1_i64 << 51;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ValueId(u32);

impl ValueId {
    pub(crate) fn new(index: usize) -> JitResult<Self> {
        u32::try_from(index)
            .map(Self)
            .map_err(|_| JitError::Verifier {
                model: MODEL.into(),
                detail: format!("SSA value count {index} exceeds the u32 identity space").into(),
            })
    }

    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ValueType {
    F64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct BlockId(u32);

impl BlockId {
    pub(crate) fn new(index: usize) -> JitResult<Self> {
        u32::try_from(index)
            .map(Self)
            .map_err(|_| JitError::Verifier {
                model: MODEL.into(),
                detail: format!("SSA block count {index} exceeds the u32 identity space").into(),
            })
    }

    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

/// One typed value a block receives from each of its predecessors.
///
/// Block parameters, not phi nodes: the CFG level already carries typed SSA
/// block parameters, and an edge that names its arguments keeps the merge
/// explicit at the one place a backend has to realize it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockParameter {
    value: ValueId,
    value_type: ValueType,
}

#[cfg_attr(not(test), allow(dead_code))]
impl BlockParameter {
    pub(crate) fn value(self) -> ValueId {
        self.value
    }
}

/// One control-flow edge and the arguments it binds to its target's parameters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Edge {
    target: BlockId,
    arguments: Box<[ValueId]>,
}

impl Edge {
    pub(crate) fn new(target: BlockId, arguments: impl Into<Box<[ValueId]>>) -> Self {
        Self {
            target,
            arguments: arguments.into(),
        }
    }

    pub(crate) fn target(&self) -> BlockId {
        self.target
    }

    /// Read by the WebAssembly backend, which binds an edge structurally.
    #[cfg_attr(not(feature = "wasm-jit"), allow(dead_code))]
    pub(crate) fn arguments(&self) -> &[ValueId] {
        &self.arguments
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Terminator {
    Return(ValueId),
    Jump(Edge),
    Branch {
        condition: ValueId,
        then_edge: Edge,
        else_edge: Edge,
    },
}

impl Terminator {
    fn edges(&self) -> impl Iterator<Item = &Edge> {
        match self {
            Self::Return(_) => [None, None],
            Self::Jump(edge) => [Some(edge), None],
            Self::Branch {
                then_edge,
                else_edge,
                ..
            } => [Some(then_edge), Some(else_edge)],
        }
        .into_iter()
        .flatten()
    }

    /// Replace every value this terminator reads.
    fn map_values(&mut self, value: impl Fn(ValueId) -> ValueId) {
        let edge = |edge: &mut Edge| {
            for argument in &mut edge.arguments {
                *argument = value(*argument);
            }
        };
        match self {
            Self::Return(returned) => *returned = value(*returned),
            Self::Jump(taken) => edge(taken),
            Self::Branch {
                condition,
                then_edge,
                else_edge,
            } => {
                *condition = value(*condition);
                edge(then_edge);
                edge(else_edge);
            }
        }
    }

    /// Every value this terminator reads, in a fixed order.
    fn uses(&self) -> impl Iterator<Item = ValueId> {
        let first = match self {
            Self::Return(value) => Some(*value),
            Self::Branch { condition, .. } => Some(*condition),
            Self::Jump(_) => None,
        };
        first
            .into_iter()
            .chain(self.edges().flat_map(|edge| edge.arguments.iter().copied()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Effects(u16);

impl Effects {
    const READ_CONTEXT: u16 = 1 << 0;
    const READ_STATE: u16 = 1 << 1;
    const WRITE_STATE: u16 = 1 << 2;
    const MAY_CALL: u16 = 1 << 3;
    const MAY_FAIL: u16 = 1 << 4;
    const READ_ENTRY_ARGS: u16 = 1 << 5;
    const CLOBBER_CONTEXT_CACHE: u16 = 1 << 6;
    const INTERNAL_CALL_CONTINUATION: u16 = 1 << 7;
    const PURE_MATH_CALL: u16 = 1 << 8;
    /// Ordered candidate delivery may occur conditionally and once per loop trip.
    /// It is distinct from analog history that must advance once per evaluation.
    const WRITE_JOURNAL: u16 = 1 << 9;

    pub(crate) fn for_op(op: NativeOp) -> Self {
        // A framed derivative records into the frame only on the path the
        // interpreter would take, and otherwise is the operator's own action.
        let op = match op {
            NativeOp::FramedDerivative { operator, slot } => operator.delegate(slot),
            op => op,
        };
        let mut bits = 0;
        if op_reads_context(op) {
            bits |= Self::READ_CONTEXT;
        }
        if op_reads_state(op) {
            bits |= Self::READ_STATE;
        }
        if op_writes_state(op) {
            bits |= Self::WRITE_STATE;
        }
        if matches!(
            op,
            NativeOp::AnalogFinish(_)
                | NativeOp::AnalogOutput { .. }
                | NativeOp::RecordAnalogCounter
                | NativeOp::SystemCall { .. }
                | NativeOp::SystemOutput { .. }
        ) {
            bits |= Self::WRITE_JOURNAL;
        }
        if op_may_call(op) {
            bits |= Self::MAY_CALL;
        }
        if op_is_pure_math_call(op) {
            bits |= Self::PURE_MATH_CALL;
        }
        if op_may_fail(op) {
            bits |= Self::MAY_FAIL;
        }
        if op_reads_entry_args(op) {
            bits |= Self::READ_ENTRY_ARGS;
        }
        if !op_preserves_context_pointer_cache(op) {
            bits |= Self::CLOBBER_CONTEXT_CACHE;
        }
        if matches!(op, NativeOp::IdtModState(_)) {
            bits |= Self::INTERNAL_CALL_CONTINUATION;
        }
        Self(bits)
    }

    pub(crate) fn may_call(self) -> bool {
        self.contains(Self::MAY_CALL)
    }

    pub(crate) fn may_fail(self) -> bool {
        self.contains(Self::MAY_FAIL)
    }

    pub(crate) fn writes_state(self) -> bool {
        self.contains(Self::WRITE_STATE)
    }

    fn writes_journal(self) -> bool {
        self.contains(Self::WRITE_JOURNAL)
    }

    pub(crate) fn reads_entry_args(self) -> bool {
        self.contains(Self::READ_ENTRY_ARGS)
    }

    pub(crate) fn clobbers_context_pointer_cache(self) -> bool {
        self.contains(Self::CLOBBER_CONTEXT_CACHE)
    }

    pub(crate) fn needs_saved_entry_args_for_internal_continuation(self) -> bool {
        self.contains(Self::INTERNAL_CALL_CONTINUATION) || self.needs_runtime_status_check()
    }

    /// A continuing helper can report failure through EvalContext. Its caller
    /// must read that status before publishing or evaluating another operation,
    /// including when this helper is the last instruction in a scalar entry.
    pub(crate) fn needs_runtime_status_check(self) -> bool {
        self.may_call() && self.may_fail()
    }

    /// Whether evaluating this instruction once may replace identical repeated
    /// evaluations at the same program point.
    ///
    /// Context reads are deliberately allowed: assignment batches split before
    /// a published target is read, and Jacobian outputs cannot mutate context.
    /// Audited operand-only math helpers may also share exact results. Their
    /// machine call and register-clobber effects remain intact. Every other
    /// call, failure, and state write is a sharing barrier; this never reassociates
    /// arithmetic or removes a runtime finite-value check.
    ///
    /// Across the blocks of a program that publishes, a context read is not
    /// one computation: see [`Program::with_shared_values`].
    fn permits_result_sharing(self) -> bool {
        self.0 & (Self::WRITE_STATE | Self::WRITE_JOURNAL | Self::MAY_FAIL) == 0
            && (!self.may_call() || self.contains(Self::PURE_MATH_CALL))
    }

    #[cfg(test)]
    fn is_semantically_pure(self) -> bool {
        self.0
            & (Self::READ_CONTEXT
                | Self::READ_STATE
                | Self::WRITE_STATE
                | Self::WRITE_JOURNAL
                | Self::MAY_FAIL)
            == 0
    }

    fn contains(self, flag: u16) -> bool {
        self.0 & flag != 0
    }
}

/// Physical analysis remains fixed across solver phases. The IC, static,
/// nodeset and step-event flags may change within one run.
pub(super) fn fixed_analysis(id: u8) -> bool {
    matches!(id, 0..=3 | 6 | 10..=14)
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Instruction {
    result: ValueId,
    value_type: ValueType,
    op: NativeOp,
    operands: Box<[ValueId]>,
    effects: Effects,
}

impl Instruction {
    /// Newton limiter history belongs to the active equation. Executing a
    /// disabled site's store can both reject convergence and evaluate an
    /// undefined proposal (for instance a disabled junction with zero scale).
    /// Time-domain history still has to advance on every evaluation of an
    /// enabled site. Only a fixed guard can disable an integrator.
    fn requires_unconditional_write(&self) -> bool {
        self.effects.writes_state() && !matches!(self.op, NativeOp::LimiterStore(_))
    }

    fn writes_integration_history(&self) -> bool {
        matches!(
            self.op,
            NativeOp::DdtState(_) | NativeOp::IdtState(_) | NativeOp::IdtModState(_)
        )
    }

    pub(crate) fn result(&self) -> ValueId {
        self.result
    }

    pub(crate) fn value_type(&self) -> ValueType {
        self.value_type
    }

    pub(crate) fn op(&self) -> NativeOp {
        self.op
    }

    pub(crate) fn operands(&self) -> &[ValueId] {
        &self.operands
    }

    pub(crate) fn effects(&self) -> Effects {
        self.effects
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BasicBlock {
    id: BlockId,
    parameter_start: usize,
    parameter_end: usize,
    instruction_start: usize,
    instruction_end: usize,
    terminator: Terminator,
}

impl BasicBlock {
    pub(crate) fn id(&self) -> BlockId {
        self.id
    }

    pub(crate) fn instruction_start(&self) -> usize {
        self.instruction_start
    }

    pub(crate) fn instruction_end(&self) -> usize {
        self.instruction_end
    }

    pub(crate) fn terminator(&self) -> &Terminator {
        &self.terminator
    }
}

/// A typed SSA program over one or more basic blocks.
///
/// Two identity rules make every consumer's indexing total and let a
/// single-block program stay byte-for-byte what the postfix lift always
/// produced:
///
/// * an instruction's [`ValueId`] is its index in the flat `instructions`
///   vector, and every block owns a contiguous, increasing instruction range,
///   so the flat vector is also the block layout order;
/// * a block parameter's [`ValueId`] is `instructions.len()` plus its index in
///   the flat `block_parameters` vector, so a program with no parameters
///   numbers values exactly as it did before block parameters existed.
///
/// The verifier ([`Program::validate`]) is the authority on the rest: exactly
/// one `Return`, a reachable acyclic CFG, edge arity and type agreement,
/// dominance of every use by its definition, and the rule that keeps state
/// writes unconditional.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Program {
    entry: BlockId,
    exit: BlockId,
    blocks: Vec<BasicBlock>,
    block_parameters: Vec<BlockParameter>,
    instructions: Vec<Instruction>,
    maximum_stack_depth: usize,
}

impl Program {
    /// Acyclic edges follow layout order. Revisit a loop header only
    /// when an incoming argument has newly acquired a tangent.
    pub(crate) fn mark_tangent_products(&mut self, names: &[smol_str::SmolStr]) {
        let mut tangent = vec![false; self.instructions.len() + self.block_parameters.len()];
        loop {
            let mut repeat = false;
            for block in &self.blocks {
                for inst in &mut self.instructions[block.instruction_start..block.instruction_end] {
                    let old = inst.op;
                    let marked = super::tangent_products::mark(&mut inst.op, names, |i| {
                        tangent[inst.operands[i].index()]
                    });
                    tangent[inst.result.index()] = marked;
                    if inst.op != old {
                        inst.effects = Effects::for_op(inst.op);
                    }
                }
                for edge in block.terminator.edges() {
                    let target = &self.blocks[edge.target.index()];
                    for (param, arg) in self.parameters(target).iter().zip(&edge.arguments) {
                        if tangent[arg.index()] && !tangent[param.value.index()] {
                            tangent[param.value.index()] = true;
                            repeat |= target.id.index() <= block.id.index();
                        }
                    }
                }
            }
            if !repeat {
                break;
            }
        }
    }

    /// One block of `instructions`, each an operation, its operands and its
    /// type, returning `result`: the program [`ProgramBuilder`] builds for a
    /// single block, without its intermediate copy of every operand list.
    pub(crate) fn straight_line(
        instructions: impl IntoIterator<Item = (NativeOp, Box<[ValueId]>, ValueType)>,
        result: ValueId,
    ) -> JitResult<Self> {
        let instructions = instructions
            .into_iter()
            .enumerate()
            .map(|(index, (op, operands, value_type))| {
                Ok(Instruction {
                    result: ValueId::new(index)?,
                    value_type,
                    op,
                    operands,
                    effects: Effects::for_op(op),
                })
            })
            .collect::<JitResult<Vec<_>>>()?;
        let maximum_stack_depth = instructions
            .iter()
            .map(|instruction| instruction.operands.len().max(1))
            .max()
            .unwrap_or(1);
        let block = BlockId::new(0)?;
        let program = Self {
            entry: block,
            exit: block,
            blocks: vec![BasicBlock {
                id: block,
                parameter_start: 0,
                parameter_end: 0,
                instruction_start: 0,
                instruction_end: instructions.len(),
                terminator: Terminator::Return(result),
            }],
            block_parameters: Vec::new(),
            instructions,
            maximum_stack_depth,
        };
        program.validate()?;
        Ok(program)
    }

    pub(crate) fn lower(program: &NativeProgram) -> JitResult<Self> {
        let mut lowerer = ProgramLowerer::with_capacity(program.ops().len());
        let (result, maximum_stack_depth) = lowerer.append(program)?;
        eliminate_dead_instructions(lowerer.finish(result, maximum_stack_depth)?, &mut [])
    }

    fn single_block(
        instructions: Vec<Instruction>,
        result: ValueId,
        maximum_stack_depth: usize,
    ) -> JitResult<Self> {
        let entry = BlockId(0);
        let program = Self {
            entry,
            exit: entry,
            blocks: vec![BasicBlock {
                id: entry,
                parameter_start: 0,
                parameter_end: 0,
                instruction_start: 0,
                instruction_end: instructions.len(),
                terminator: Terminator::Return(result),
            }],
            block_parameters: Vec::new(),
            instructions,
            maximum_stack_depth,
        };
        program.validate()?;
        Ok(program)
    }

    /// The loop fixture all three backends' tests share.
    ///
    /// One program that exercises every part of loop support at once, so a
    /// backend that gets any of it wrong produces a wrong number rather than
    /// merely a different encoding:
    ///
    /// ```text
    /// k = 3.0; i = 0; a = param0; b = param1;
    /// while (i < limit) { i, a, b = i + (a + b) * k, b, a }
    /// return a * i;
    /// ```
    ///
    /// * the back edge itself, and a header whose three parameters are all
    ///   loop-carried;
    /// * a genuine permutation cycle on that edge — `a` and `b` exchange
    ///   locations, which no forward edge can produce and which a naive
    ///   sequence of moves loses;
    /// * `k`, defined before the loop and read in the middle of the body,
    ///   whose location must survive to the next iteration even though a
    ///   linear scan sees its last use pass;
    /// * header parameters read *after* the loop, in the exit block.
    #[cfg(test)]
    pub(crate) fn loop_fixture_for_test(limit: f64, k: f64) -> JitResult<Self> {
        let mut builder =
            ProgramBuilder::new(&[Vec::new(), vec![ValueType::F64; 3], Vec::new(), Vec::new()])?;
        let entry = BlockId::new(0)?;
        let header = BlockId::new(1)?;
        let body = BlockId::new(2)?;
        let exit = BlockId::new(3)?;

        builder.begin_block(entry)?;
        let scale = builder.push(NativeOp::Const(k), &[], ValueType::F64)?;
        let zero = builder.push(NativeOp::Const(0.0), &[], ValueType::F64)?;
        let first = builder.push(NativeOp::LoadParam(0), &[], ValueType::F64)?;
        let second = builder.push(NativeOp::LoadParam(1), &[], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Jump {
            target: header,
            arguments: vec![zero, first, second],
        })?;

        let counter = builder.parameter(header, 0)?;
        let left = builder.parameter(header, 1)?;
        let right = builder.parameter(header, 2)?;
        builder.begin_block(header)?;
        let test = builder.push(
            NativeOp::CompareConst(CompareOp::Lt, limit),
            &[counter],
            ValueType::F64,
        )?;
        builder.end_block(BuilderTerminator::Branch {
            condition: test,
            then_target: body,
            then_arguments: Vec::new(),
            else_target: exit,
            else_arguments: Vec::new(),
        })?;

        builder.begin_block(body)?;
        let sum = builder.push(NativeOp::Add, &[left, right], ValueType::F64)?;
        let step = builder.push(NativeOp::Mul, &[sum, scale], ValueType::F64)?;
        let advanced = builder.push(NativeOp::Add, &[counter, step], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Jump {
            target: header,
            arguments: vec![advanced, right, left],
        })?;

        builder.begin_block(exit)?;
        let result = builder.push(NativeOp::Mul, &[left, counter], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Return(result))?;
        builder.finish(entry, exit)
    }

    /// The loop fixture whose carried value enters through an *empty* block.
    ///
    /// The same claim as [`Self::loop_fixture_for_test`] makes for an
    /// instruction — a value defined before a loop and read inside it must
    /// keep its location to the next iteration — asked of a *block parameter*,
    /// which is the case an instruction boundary cannot decide:
    ///
    /// ```text
    /// v = param0; n = trips; s = 0;          // entry
    ///                                        // empty block, binds v, n, s
    /// while (k > 0) { s = s + v * 2; k = k - 1 }
    /// return s;
    /// ```
    ///
    /// The empty block is the whole fixture. `v` is bound at the entry
    /// terminator, and with nothing between that terminator and the loop
    /// header the two share an instruction boundary, so a scan that asks where
    /// `v` was defined by comparing boundaries places it *inside* the loop and
    /// lets `v * 2` — its last reader — inherit its location. The second
    /// iteration then doubles the previous product instead of `v`, which is a
    /// number rather than a crash, which is why the assertion is on the value.
    #[cfg(test)]
    pub(crate) fn empty_block_loop_fixture_for_test(trips: f64) -> JitResult<Self> {
        let mut builder = ProgramBuilder::new(&[
            Vec::new(),
            vec![ValueType::F64; 3],
            vec![ValueType::F64; 2],
            Vec::new(),
            vec![ValueType::F64; 1],
        ])?;
        let entry = BlockId::new(0)?;
        let bind = BlockId::new(1)?;
        let header = BlockId::new(2)?;
        let body = BlockId::new(3)?;
        let exit = BlockId::new(4)?;

        builder.begin_block(entry)?;
        let carried = builder.push(NativeOp::LoadParam(0), &[], ValueType::F64)?;
        let count = builder.push(NativeOp::Const(trips), &[], ValueType::F64)?;
        let zero = builder.push(NativeOp::Const(0.0), &[], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Jump {
            target: bind,
            arguments: vec![carried, count, zero],
        })?;

        // No instructions here: this block exists to make the parameter's
        // binding boundary and the loop header's first instruction the same
        // number.
        let value = builder.parameter(bind, 0)?;
        let trip_count = builder.parameter(bind, 1)?;
        let seed = builder.parameter(bind, 2)?;
        builder.begin_block(bind)?;
        builder.end_block(BuilderTerminator::Jump {
            target: header,
            arguments: vec![trip_count, seed],
        })?;

        let remaining = builder.parameter(header, 0)?;
        let total = builder.parameter(header, 1)?;
        builder.begin_block(header)?;
        let test = builder.push(
            NativeOp::CompareConst(CompareOp::Gt, 0.0),
            &[remaining],
            ValueType::F64,
        )?;
        builder.end_block(BuilderTerminator::Branch {
            condition: test,
            then_target: body,
            then_arguments: Vec::new(),
            else_target: exit,
            else_arguments: vec![total],
        })?;

        builder.begin_block(body)?;
        let doubled = builder.push(NativeOp::MulConst(2.0), &[value], ValueType::F64)?;
        let advanced = builder.push(NativeOp::Add, &[total, doubled], ValueType::F64)?;
        let stepped = builder.push(NativeOp::SubConst(1.0), &[remaining], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Jump {
            target: header,
            arguments: vec![stepped, advanced],
        })?;

        let result = builder.parameter(exit, 0)?;
        builder.begin_block(exit)?;
        let returned = builder.push(NativeOp::MulConst(1.0), &[result], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Return(returned))?;
        builder.finish(entry, exit)
    }

    /// A loop whose body calls a runtime helper.
    ///
    /// ```text
    /// s = 0;
    /// while (k > 0) { s = s + exp(0.5); k = k - 1 }
    /// return s;
    /// ```
    ///
    /// The shape the back edge's abort poll has to survive. The poll hands
    /// the evaluation context to `rspice_native_loop_poll`, and the context
    /// arrives in a volatile register that the body's helper has already been
    /// free to clobber by the time the next trip reaches the poll — which a
    /// scan of the instruction list in *layout* order cannot see, because
    /// around a back edge layout order is not execution order.
    #[cfg(test)]
    pub(crate) fn helper_calling_loop_fixture_for_test(trips: f64) -> JitResult<Self> {
        let mut builder = ProgramBuilder::new(&[
            Vec::new(),
            vec![ValueType::F64; 2],
            Vec::new(),
            vec![ValueType::F64; 1],
        ])?;
        let entry = BlockId::new(0)?;
        let header = BlockId::new(1)?;
        let body = BlockId::new(2)?;
        let exit = BlockId::new(3)?;

        builder.begin_block(entry)?;
        let count = builder.push(NativeOp::Const(trips), &[], ValueType::F64)?;
        let zero = builder.push(NativeOp::Const(0.0), &[], ValueType::F64)?;
        let argument = builder.push(NativeOp::Const(0.5), &[], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Jump {
            target: header,
            arguments: vec![count, zero],
        })?;

        let remaining = builder.parameter(header, 0)?;
        let total = builder.parameter(header, 1)?;
        builder.begin_block(header)?;
        let test = builder.push(
            NativeOp::CompareConst(CompareOp::Gt, 0.0),
            &[remaining],
            ValueType::F64,
        )?;
        builder.end_block(BuilderTerminator::Branch {
            condition: test,
            then_target: body,
            then_arguments: Vec::new(),
            else_target: exit,
            else_arguments: vec![total],
        })?;

        builder.begin_block(body)?;
        let called = builder.push(
            NativeOp::UnaryMath(UnaryMathOp::Exp),
            &[argument],
            ValueType::F64,
        )?;
        let advanced = builder.push(NativeOp::Add, &[total, called], ValueType::F64)?;
        let stepped = builder.push(NativeOp::SubConst(1.0), &[remaining], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Jump {
            target: header,
            arguments: vec![stepped, advanced],
        })?;

        let result = builder.parameter(exit, 0)?;
        builder.begin_block(exit)?;
        let returned = builder.push(NativeOp::MulConst(1.0), &[result], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Return(returned))?;
        builder.finish(entry, exit)
    }

    /// One loop nested inside another, each with its own trip count.
    ///
    /// ```text
    /// total = 0;
    /// for (o = outer; o > 0; o = o - 1)
    ///     for (i = inner; i > 0; i = i - 1)
    ///         total = total + 1;
    /// return total;
    /// ```
    ///
    /// The fixture for the runtime iteration guard's per-entry reset: the
    /// inner loop is entered `outer` times and takes `inner` trips each time,
    /// so a guard that counted back-edge traversals cumulatively rather than
    /// per entry would refuse a program that never runs one loop more than
    /// `inner` times. Layout puts the inner range strictly inside the outer
    /// one — blocks 2..=3 inside 1..=4 — which is the nesting the counters
    /// have to keep apart.
    #[cfg(test)]
    pub(crate) fn nested_loop_fixture_for_test(outer: f64, inner: f64) -> JitResult<Self> {
        let mut builder = ProgramBuilder::new(&[
            Vec::new(),
            vec![ValueType::F64; 2],
            vec![ValueType::F64; 2],
            Vec::new(),
            vec![ValueType::F64; 1],
            vec![ValueType::F64; 1],
        ])?;
        let entry = BlockId::new(0)?;
        let outer_header = BlockId::new(1)?;
        let inner_header = BlockId::new(2)?;
        let inner_body = BlockId::new(3)?;
        let outer_latch = BlockId::new(4)?;
        let exit = BlockId::new(5)?;

        builder.begin_block(entry)?;
        let outer_trips = builder.push(NativeOp::Const(outer), &[], ValueType::F64)?;
        let inner_trips = builder.push(NativeOp::Const(inner), &[], ValueType::F64)?;
        let zero = builder.push(NativeOp::Const(0.0), &[], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Jump {
            target: outer_header,
            arguments: vec![outer_trips, zero],
        })?;

        let remaining_outer = builder.parameter(outer_header, 0)?;
        let total = builder.parameter(outer_header, 1)?;
        builder.begin_block(outer_header)?;
        let outer_test = builder.push(
            NativeOp::CompareConst(CompareOp::Gt, 0.0),
            &[remaining_outer],
            ValueType::F64,
        )?;
        builder.end_block(BuilderTerminator::Branch {
            condition: outer_test,
            then_target: inner_header,
            then_arguments: vec![inner_trips, total],
            else_target: exit,
            else_arguments: vec![total],
        })?;

        let remaining_inner = builder.parameter(inner_header, 0)?;
        let accumulated = builder.parameter(inner_header, 1)?;
        builder.begin_block(inner_header)?;
        let inner_test = builder.push(
            NativeOp::CompareConst(CompareOp::Gt, 0.0),
            &[remaining_inner],
            ValueType::F64,
        )?;
        builder.end_block(BuilderTerminator::Branch {
            condition: inner_test,
            then_target: inner_body,
            then_arguments: Vec::new(),
            else_target: outer_latch,
            else_arguments: vec![accumulated],
        })?;

        builder.begin_block(inner_body)?;
        let advanced = builder.push(NativeOp::AddConst(1.0), &[accumulated], ValueType::F64)?;
        let stepped = builder.push(NativeOp::SubConst(1.0), &[remaining_inner], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Jump {
            target: inner_header,
            arguments: vec![stepped, advanced],
        })?;

        let carried = builder.parameter(outer_latch, 0)?;
        builder.begin_block(outer_latch)?;
        let outer_stepped =
            builder.push(NativeOp::SubConst(1.0), &[remaining_outer], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Jump {
            target: outer_header,
            arguments: vec![outer_stepped, carried],
        })?;

        let result = builder.parameter(exit, 0)?;
        builder.begin_block(exit)?;
        let returned = builder.push(NativeOp::MulConst(1.0), &[result], ValueType::F64)?;
        builder.end_block(BuilderTerminator::Return(returned))?;
        builder.finish(entry, exit)
    }

    /// What [`Self::nested_loop_fixture_for_test`] must compute.
    #[cfg(test)]
    pub(crate) fn nested_loop_fixture_expectation(outer: f64, inner: f64) -> f64 {
        let mut remaining_outer = outer;
        let mut total = 0.0_f64;
        while remaining_outer > 0.0 {
            let mut remaining_inner = inner;
            let mut accumulated = total;
            while remaining_inner > 0.0 {
                accumulated += 1.0;
                remaining_inner -= 1.0;
            }
            total = accumulated;
            remaining_outer -= 1.0;
        }
        total * 1.0
    }

    /// What [`Self::empty_block_loop_fixture_for_test`] must compute.
    #[cfg(test)]
    pub(crate) fn empty_block_loop_fixture_expectation(trips: f64, value: f64) -> f64 {
        let mut remaining = trips;
        let mut total = 0.0_f64;
        while remaining > 0.0 {
            total += value * 2.0;
            remaining -= 1.0;
        }
        total * 1.0
    }

    /// What [`Self::loop_fixture_for_test`] must compute.
    ///
    /// Its callers — the x64 codegen tests, the block-walk test and the
    /// WebAssembly codegen tests — are all gated to x86-64 or to the wasm-jit
    /// feature, so on AArch64 nothing reads it and the item is dead. It stays
    /// present rather than being cfg'd away because this file is also compiled
    /// as `jit::ssa`, which a wasm32 build reaches.
    #[cfg(test)]
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn loop_fixture_expectation(limit: f64, k: f64, first: f64, second: f64) -> f64 {
        let mut counter = 0.0_f64;
        let mut left = first;
        let mut right = second;
        while counter < limit {
            let advanced = counter + (left + right) * k;
            let (next_left, next_right) = (right, left);
            counter = advanced;
            left = next_left;
            right = next_right;
        }
        left * counter
    }

    #[cfg(all(test, target_arch = "x86_64"))]
    pub(crate) fn from_ssa_for_test(
        operations: Vec<(NativeOp, Vec<usize>)>,
        result: usize,
    ) -> JitResult<Self> {
        let instructions = operations
            .into_iter()
            .enumerate()
            .map(|(index, (op, operands))| {
                Ok(Instruction {
                    result: ValueId::new(index)?,
                    value_type: ValueType::F64,
                    op,
                    operands: operands
                        .into_iter()
                        .map(ValueId::new)
                        .collect::<JitResult<Vec<_>>>()?
                        .into_boxed_slice(),
                    effects: Effects::for_op(op),
                })
            })
            .collect::<JitResult<Vec<_>>>()?;
        Self::single_block(instructions, ValueId::new(result)?, 1)
    }

    pub(crate) fn instructions(&self) -> &[Instruction] {
        &self.instructions
    }

    pub(crate) fn blocks(&self) -> &[BasicBlock] {
        &self.blocks
    }

    #[cfg_attr(not(feature = "wasm-jit"), allow(dead_code))]
    pub(crate) fn entry(&self) -> BlockId {
        self.entry
    }

    pub(crate) fn is_single_block(&self) -> bool {
        self.blocks.len() == 1
    }

    /// The natural loops of a program the verifier has already admitted.
    ///
    /// Recomputed rather than cached on the program: it is one dominator pass
    /// over the block list, the two consumers each need it once, and a cached
    /// field would be a second authority on a question `validate` answers.
    pub(crate) fn loop_ranges(&self) -> JitResult<Vec<LoopRange>> {
        if self.is_single_block() {
            return Ok(Vec::new());
        }
        let predecessors = self.predecessors();
        let idom = self.immediate_dominators(&predecessors);
        self.natural_loops(&DominatorTree::new(&idom, self.entry), &predecessors)
    }

    #[cfg_attr(not(feature = "wasm-jit"), allow(dead_code))]
    pub(crate) fn block(&self, id: BlockId) -> JitResult<&BasicBlock> {
        self.blocks
            .get(id.index())
            .ok_or_else(|| JitError::Verifier {
                model: MODEL.into(),
                detail: format!("SSA block {} is not defined", id.index()).into(),
            })
    }

    pub(crate) fn parameters(&self, block: &BasicBlock) -> &[BlockParameter] {
        &self.block_parameters[block.parameter_start..block.parameter_end]
    }

    #[cfg(test)]
    pub(crate) fn block_parameter_count(&self) -> usize {
        self.block_parameters.len()
    }

    /// Whether this program only returns a zero, as the one of a derivative
    /// that is structurally absent does.
    pub(crate) fn is_zero(&self) -> bool {
        matches!(
            self.instructions(),
            [instruction]
                if matches!(instruction.op(), NativeOp::Const(value) if value.to_bits() == 0)
        )
    }

    /// Total number of distinct SSA values: instruction results then block
    /// parameters, in that identity order.
    pub(crate) fn value_count(&self) -> usize {
        self.instructions.len() + self.block_parameters.len()
    }

    pub(crate) fn result(&self) -> ValueId {
        match &self.blocks[self.exit.index()].terminator {
            Terminator::Return(value) => *value,
            // `validate` admits a program only when `exit` names its single
            // `Return`, and every constructor validates before publishing.
            Terminator::Jump(_) | Terminator::Branch { .. } => {
                unreachable!("validated SSA exit block terminates with Return")
            }
        }
    }

    pub(crate) fn maximum_stack_depth(&self) -> usize {
        self.maximum_stack_depth
    }

    /// Feed this program's complete code-generation identity to `hasher`.
    ///
    /// A flat postfix program is keyed by its operation sequence because that
    /// sequence is the whole of it. A block program is not: two programs can
    /// carry the same instructions in the same order and still compile to
    /// different code because a terminator sends control somewhere else, or
    /// because a merge binds different arguments to its block parameters. So
    /// the key walks every field the emitters read — blocks in layout order,
    /// each block's parameters, its instructions, and its terminator — and
    /// hashes operations through [`native_op_hash`], which is what keeps
    /// `+0.0` and `-0.0` apart.
    ///
    /// Paired with [`Self::is_codegen_identical_to`]: the hash selects a
    /// bucket and that comparison decides membership, so the hash may collide
    /// but must never separate two programs the comparison calls identical.
    pub(crate) fn codegen_identity_hash<H: Hasher>(&self, hasher: &mut H) {
        self.entry.hash(hasher);
        self.exit.hash(hasher);
        self.maximum_stack_depth.hash(hasher);
        self.blocks.len().hash(hasher);
        for block in &self.blocks {
            block.id.hash(hasher);
            for parameter in &self.block_parameters[block.parameter_start..block.parameter_end] {
                parameter.value.hash(hasher);
                parameter.value_type.hash(hasher);
            }
            block.terminator.hash(hasher);
            for instruction in &self.instructions[block.instruction_start..block.instruction_end] {
                instruction.result.hash(hasher);
                instruction.value_type.hash(hasher);
                instruction.effects.hash(hasher);
                native_op_hash(
                    instruction.op,
                    instruction.operands.iter().map(|operand| operand.index()),
                )
                .hash(hasher);
            }
        }
    }

    /// Whether two block programs compile to the same code.
    ///
    /// Structural equality with one deliberate departure from the derived
    /// `PartialEq`: operations compare through
    /// [`native_ops_are_codegen_identical`], so two programs that differ only
    /// in the *bits* of a constant are different here even where `f64`
    /// equality would call them the same, and two carrying the same NaN
    /// payload are the same even where it would not.
    pub(crate) fn is_codegen_identical_to(&self, other: &Self) -> bool {
        if self.entry != other.entry
            || self.exit != other.exit
            || self.maximum_stack_depth != other.maximum_stack_depth
            || self.blocks.len() != other.blocks.len()
            || self.block_parameters != other.block_parameters
            || self.instructions.len() != other.instructions.len()
        {
            return false;
        }
        if self
            .blocks
            .iter()
            .zip(&other.blocks)
            .any(|(left, right)| left != right)
        {
            return false;
        }
        self.instructions
            .iter()
            .zip(&other.instructions)
            .all(|(left, right)| {
                left.result == right.result
                    && left.value_type == right.value_type
                    && left.effects == right.effects
                    && left.operands == right.operands
                    && native_ops_are_codegen_identical(left.op, right.op)
            })
    }

    pub(crate) fn uses_helper_calls(&self) -> bool {
        self.instructions
            .iter()
            .any(|instruction| instruction.effects.may_call())
    }

    pub(crate) fn requires_call_frame(&self) -> bool {
        self.instructions
            .iter()
            .any(|instruction| instruction.effects.may_call() || instruction.effects.may_fail())
    }

    /// Whether a backend must copy the entry arguments into nonvolatile
    /// registers before running this program.
    ///
    /// The entry context and variable pointers arrive in volatile registers, so
    /// a program that reads one of them *after* calling a helper has to hold
    /// them somewhere the helper cannot reach.
    ///
    /// # This scan reads layout order, and only layout order
    ///
    /// Which is execution order for a straight-line program and for a
    /// reconverging diamond, and is **not** execution order around a back
    /// edge: an instruction earlier in layout runs after one later in layout on
    /// every trip of a loop but the first. So on a program with a loop this
    /// answers a narrower question than its name — "does a read follow a call
    /// *in the listing*" — and a caller compiling one has to widen it itself.
    /// Both machine backends do: a loop-carrying program keeps its entry
    /// arguments whenever it calls a helper at all, which is also what the
    /// runtime loop guard's own failure path needs, since that path reads the
    /// context at the latch.
    pub(crate) fn needs_saved_entry_args(&self) -> bool {
        let mut helper_seen = false;
        for instruction in &self.instructions {
            let effects = instruction.effects;
            if effects.needs_saved_entry_args_for_internal_continuation()
                || (helper_seen && effects.reads_entry_args())
            {
                return true;
            }
            helper_seen |= effects.may_call();
        }
        false
    }

    pub(crate) fn permits_result_sharing(&self) -> bool {
        self.instructions
            .iter()
            .all(|instruction| instruction.effects.permits_result_sharing())
    }

    fn value_type_of(&self, value: ValueId) -> JitResult<ValueType> {
        if let Some(instruction) = self.instructions.get(value.index()) {
            return Ok(instruction.value_type);
        }
        self.block_parameters
            .get(value.index() - self.instructions.len())
            .map(|parameter| parameter.value_type)
            .ok_or_else(|| JitError::Verifier {
                model: MODEL.into(),
                detail: format!("SSA value {} is not defined", value.index()).into(),
            })
    }

    fn predecessors(&self) -> Vec<Vec<BlockId>> {
        let mut predecessors = vec![Vec::new(); self.blocks.len()];
        for block in &self.blocks {
            for edge in block.terminator.edges() {
                if let Some(entry) = predecessors.get_mut(edge.target.index())
                    && !entry.contains(&block.id)
                {
                    entry.push(block.id);
                }
            }
        }
        predecessors
    }

    /// Immediate dominators, indexed by block, computed over the layout order.
    ///
    /// Layout order is a topological order of the acyclic CFG the verifier
    /// admits, so one forward pass reaches the fixed point.
    fn immediate_dominators(&self, predecessors: &[Vec<BlockId>]) -> Vec<Option<BlockId>> {
        let mut idom: Vec<Option<BlockId>> = vec![None; self.blocks.len()];
        let mut processed = vec![false; self.blocks.len()];
        processed[self.entry.index()] = true;
        for index in 0..self.blocks.len() {
            if index == self.entry.index() {
                continue;
            }
            let mut candidate: Option<BlockId> = None;
            for predecessor in predecessors[index].iter().copied() {
                if !processed[predecessor.index()] {
                    continue;
                }
                candidate = Some(match candidate {
                    None => predecessor,
                    Some(current) => {
                        Self::common_dominator(&idom, self.entry, current, predecessor)
                    }
                });
            }
            idom[index] = candidate;
            processed[index] = candidate.is_some();
        }
        idom
    }

    fn common_dominator(
        idom: &[Option<BlockId>],
        entry: BlockId,
        left: BlockId,
        right: BlockId,
    ) -> BlockId {
        let mut left = left;
        let mut right = right;
        while left != right {
            while left > right {
                match idom[left.index()] {
                    Some(parent) => left = parent,
                    None => return entry,
                }
            }
            while right > left {
                match idom[right.index()] {
                    Some(parent) => right = parent,
                    None => return entry,
                }
            }
        }
        left
    }

    fn validate(&self) -> JitResult<()> {
        self.validate_layout()?;
        if self.is_single_block() {
            // One block is its own entry and exit, has no edges and no
            // parameters, and dominates everything, so every rule below is
            // vacuous on it. What remains is the operand index rule the
            // postfix lift has always been held to, and keeping this path
            // allocation-free keeps the shipped route's verification cost
            // exactly what it was.
            return self.validate_straight_line();
        }
        let predecessors = self.predecessors_checked()?;
        self.validate_edges()?;
        let idom = self.immediate_dominators(&predecessors);
        let dominance = DominatorTree::new(&idom, self.entry);
        let loops = self.natural_loops(&dominance, &predecessors)?;
        self.validate_reaches_exit(&predecessors)?;
        self.validate_dominance(&dominance)?;
        let joins = self.validate_structured_regions(&dominance, &loops)?;
        self.validate_effect_discipline(&dominance, &loops, &idom, &joins, &predecessors)
    }

    /// This program with each value computed once where one computation of it
    /// dominates the others.
    ///
    /// A derivative is split into its lanes and each lane is lowered as it
    /// stands, so all of them repeat what they share: the root, the quotient
    /// and the exponential of the value they derive. Two instructions are one
    /// value only if they are the same operation on the same operands in the
    /// same order, so every result keeps its bits. Nothing moves into a path
    /// that did not compute it, and what reads the context stays where it is,
    /// because this program may write it in between.
    pub(crate) fn with_shared_values(mut self) -> JitResult<Self> {
        let idom = self.immediate_dominators(&self.predecessors());
        let dominance = DominatorTree::new(&idom, self.entry);
        let written = self.instructions.len();
        // The value each one is read as, in the numbering it has now. An
        // operand's computation comes first in layout order, so one pass
        // finds what a repeat makes equal in turn.
        let mut read_as = (0..self.value_count())
            .map(ValueId::new)
            .collect::<JitResult<Vec<_>>>()?;
        let mut computed: HashMap<u64, Vec<(BlockId, ValueId)>> = HashMap::new();
        for block in &self.blocks {
            for index in block.instruction_start..block.instruction_end {
                let instruction = &mut self.instructions[index];
                for operand in &mut instruction.operands {
                    *operand = read_as[operand.index()];
                }
                let (op, effects) = (instruction.op, instruction.effects);
                // A math helper is passed the context and reads its operands.
                if !effects.permits_result_sharing()
                    || (effects.contains(Effects::READ_CONTEXT | Effects::READ_STATE)
                        && !effects.contains(Effects::PURE_MATH_CALL))
                {
                    continue;
                }
                let instruction = &self.instructions[index];
                let operands = instruction.operands.iter().map(|operand| operand.index());
                let candidates = computed.entry(native_op_hash(op, operands)).or_default();
                let earlier = candidates.iter().find(|(at, value)| {
                    let earlier = &self.instructions[value.index()];
                    native_ops_are_codegen_identical(earlier.op, op)
                        && earlier.operands == instruction.operands
                        && dominance.dominates(*at, block.id)
                });
                match earlier {
                    Some((_, value)) => read_as[index] = *value,
                    None => candidates.push((block.id, instruction.result)),
                }
            }
        }

        // Instructions number the values in order, and the parameters follow.
        let mut kept = Vec::with_capacity(written + 1);
        let mut count = 0;
        for (index, value) in read_as[..written].iter().enumerate() {
            kept.push(count);
            count += usize::from(value.index() == index);
        }
        kept.push(count);
        if count == written {
            return Ok(self);
        }
        let renumbered = read_as
            .iter()
            .map(|value| {
                ValueId::new(match value.index() {
                    index if index < written => kept[index],
                    index => index - written + count,
                })
            })
            .collect::<JitResult<Vec<_>>>()?;
        let renumber = |value: ValueId| renumbered[value.index()];
        let mut index = 0;
        self.instructions.retain(|_| {
            index += 1;
            read_as[index - 1].index() == index - 1
        });
        for instruction in &mut self.instructions {
            instruction.result = renumber(instruction.result);
            for operand in &mut instruction.operands {
                *operand = renumber(*operand);
            }
        }
        for parameter in &mut self.block_parameters {
            parameter.value = renumber(parameter.value);
        }
        for block in &mut self.blocks {
            block.instruction_start = kept[block.instruction_start];
            block.instruction_end = kept[block.instruction_end];
            block.terminator.map_values(renumber);
        }
        self.validate()?;
        Ok(self)
    }

    /// The natural loops of this program, one per back edge, as contiguous
    /// layout ranges.
    ///
    /// A back edge is an edge whose target does not follow its source in
    /// layout order. Admitting one is the whole of loop support, and it is
    /// admitted on exactly two conditions.
    ///
    /// *Reducibility.* The target must dominate the source, which is what
    /// makes the edge the latch of a natural loop rather than a second entry
    /// into the middle of one. Verilog-A's `for`, `while` and `repeat` are
    /// reducible by construction — the language has no `goto` and no `break` —
    /// so an irreducible graph reaching here is a lowering bug, and it is
    /// refused by name rather than structurized.
    ///
    /// *Contiguity.* The loop's blocks — the header, plus everything that
    /// reaches the latch without passing back through the header — must be
    /// exactly the layout range from header to latch, with nothing else inside
    /// it. Two consumers depend on that: the allocator extends live intervals
    /// across a range, and the WebAssembly structurizer emits one `loop`
    /// around a range and decides which of the header's two edges leaves the
    /// loop by asking whether its target is inside. A layout that interleaves
    /// a loop with blocks outside it is refused here rather than silently
    /// mis-structured downstream.
    fn natural_loops(
        &self,
        dominance: &DominatorTree,
        predecessors: &[Vec<BlockId>],
    ) -> JitResult<Vec<LoopRange>> {
        let verifier = |detail: String| JitError::Verifier {
            model: MODEL.into(),
            detail: detail.into(),
        };
        let mut loops: Vec<LoopRange> = Vec::new();
        for block in &self.blocks {
            for edge in block.terminator.edges() {
                if edge.target > block.id {
                    continue;
                }
                if !dominance.dominates(edge.target, block.id) {
                    return Err(verifier(format!(
                        "SSA block {} has a back edge to block {}, which does not dominate it; the control-flow graph is irreducible",
                        block.id.index(),
                        edge.target.index()
                    )));
                }
                let body = self.natural_loop_body(edge.target, block.id, predecessors);
                let range = edge.target.index()..=block.id.index();
                if let Some(stranger) = body.iter().enumerate().find_map(|(index, member)| {
                    (*member != range.contains(&index)).then_some(index)
                }) {
                    return Err(verifier(format!(
                        "SSA block {stranger} puts the loop headed by block {} out of step with its layout range, which ends at its latch, block {}; the loop is not laid out contiguously",
                        edge.target.index(),
                        block.id.index()
                    )));
                }
                // A lazy condition (e.g. while (a && b)) starts at the
                // header but branches to the body or exit only after its
                // own diamonds join. Locate that decision by the unique
                // outgoing edge. A second exit or a path bypassing the test
                // cannot be emitted by the structured loop encoder.
                let mut exits = self.blocks[range.clone()].iter().filter(|candidate| {
                    candidate
                        .terminator
                        .edges()
                        .any(|out| !range.contains(&out.target.index()))
                });
                let Some(test) = exits.next() else {
                    return Err(verifier(format!(
                        "SSA loop headed by block {} has no exit",
                        edge.target.index()
                    )));
                };
                if exits.next().is_some()
                    || !matches!(test.terminator, Terminator::Branch { .. })
                    || !dominance.dominates(test.id, block.id)
                {
                    return Err(verifier(format!(
                        "SSA loop headed by block {} requires a single exit test dominating its latch",
                        edge.target.index()
                    )));
                }
                loops.push(LoopRange {
                    header: edge.target,
                    test: test.id,
                    latch: block.id,
                });
            }
        }
        Ok(loops)
    }

    /// Membership in the natural loop closed by `latch -> header`.
    fn natural_loop_body(
        &self,
        header: BlockId,
        latch: BlockId,
        predecessors: &[Vec<BlockId>],
    ) -> Vec<bool> {
        let mut member = vec![false; self.blocks.len()];
        member[header.index()] = true;
        let mut work = Vec::new();
        if latch != header {
            member[latch.index()] = true;
            work.push(latch);
        }
        while let Some(block) = work.pop() {
            for predecessor in predecessors[block.index()].iter().copied() {
                if !member[predecessor.index()] {
                    member[predecessor.index()] = true;
                    work.push(predecessor);
                }
            }
        }
        member
    }

    /// The whole verification for a program with one block.
    fn validate_straight_line(&self) -> JitResult<()> {
        for (index, instruction) in self.instructions.iter().enumerate() {
            if instruction
                .operands
                .iter()
                .any(|operand| operand.index() >= index)
            {
                return Err(JitError::Verifier {
                    model: MODEL.into(),
                    detail: format!("SSA instruction {index} uses a non-dominating value").into(),
                });
            }
        }
        if self
            .instructions
            .get(self.result().index())
            .is_none_or(|instruction| instruction.value_type != ValueType::F64)
        {
            return Err(JitError::Verifier {
                model: MODEL.into(),
                detail: "SSA return does not reference a defined f64 value".into(),
            });
        }
        Ok(())
    }

    /// Which block defines each value, indexed by [`ValueId`].
    ///
    /// Built once per verification: walking the block list for every operand
    /// turns a program with one block per conditional arm into a quadratic
    /// check, and a compact model splits thousands of conditionals.
    fn definition_blocks(&self) -> Vec<BlockId> {
        let mut blocks = vec![BlockId(0); self.value_count()];
        let parameter_base = self.instructions.len();
        for block in &self.blocks {
            blocks[block.instruction_start..block.instruction_end].fill(block.id);
            blocks[parameter_base + block.parameter_start..parameter_base + block.parameter_end]
                .fill(block.id);
        }
        blocks
    }

    /// The block at which each two-way branch's arms reconverge, by the
    /// branch's block; `None` for a block that does not branch.
    ///
    /// Every edge runs forward in layout order, so the reconvergence point is
    /// the first block index past which nothing inside the region still
    /// branches: start at the furthest successor and extend the watermark
    /// while any block before it reaches further.
    ///
    /// The last branch first, so that a branch steps over each branch inside
    /// its own region to where that one's arms reconverge. Walking the inner
    /// regions again for every branch around them is quadratic on a long
    /// `?:` chain, whose every arm but the last is around all that follow.
    pub(crate) fn branch_joins(&self) -> JitResult<Vec<Option<BlockId>>> {
        let mut joins = vec![None; self.blocks.len()];
        for block in self.blocks.iter().rev() {
            if matches!(block.terminator, Terminator::Branch { .. }) {
                joins[block.id.index()] = Some(self.branch_join_past(block, &joins)?);
            }
        }
        Ok(joins)
    }

    /// The reconvergence point of `block`, given the `joins` of the branches
    /// after it.
    fn branch_join_past(
        &self,
        block: &BasicBlock,
        joins: &[Option<BlockId>],
    ) -> JitResult<BlockId> {
        let furthest = |block: &BasicBlock| {
            block
                .terminator
                .edges()
                .map(|edge| edge.target.index())
                .max()
        };
        let mut watermark = furthest(block).ok_or_else(|| JitError::Verifier {
            model: MODEL.into(),
            detail: format!("SSA block {} has no successor to join", block.id.index()).into(),
        })?;
        let mut cursor = block.id.index() + 1;
        while cursor < watermark {
            if let Some(join) = joins.get(cursor).copied().flatten() {
                watermark = watermark.max(join.index());
                cursor = join.index();
                continue;
            }
            if let Some(target) = furthest(&self.blocks[cursor]) {
                watermark = watermark.max(target);
            } else {
                // A `Return` inside the region: the arms cannot reconverge.
                return Err(JitError::Verifier {
                    model: MODEL.into(),
                    detail: format!(
                        "SSA block {} returns inside the region branching from block {}",
                        cursor,
                        block.id.index()
                    )
                    .into(),
                });
            }
            cursor += 1;
        }
        BlockId::new(watermark)
    }

    /// Branch arms must form single-entry regions that reconverge.
    ///
    /// WebAssembly has no `goto`: its only control flow is nested blocks,
    /// loops and `br_if`. Requiring the CFG to be structured is what lets the
    /// WebAssembly backend emit `if`/`else`/`end` directly instead of carrying
    /// a relooper, and it costs nothing, because structured Verilog-A control
    /// flow is the only thing that lowers here. The check is that nothing
    /// outside a branch's region enters it, which is exactly that every block
    /// the branch reaches before its join is dominated by the branch: a block
    /// with a predecessor outside the region could not be dominated by the
    /// block the region starts at.
    ///
    /// A branch met inside the region is dominated by the outer branch, and by
    /// this same check dominates its own region, so the walk goes on from
    /// where that inner region ends. Each block is then walked for the
    /// innermost branch around it alone.
    fn validate_structured_regions(
        &self,
        dominance: &DominatorTree,
        loops: &[LoopRange],
    ) -> JitResult<Vec<Option<BlockId>>> {
        // The region is what the branch *reaches* before its join, not what
        // the layout happens to place between the two. The distinction is
        // real: the CFG level splices out empty blocks, which collapses an
        // inner conditional's join into the enclosing one, and the enclosing
        // conditional's other arm then sits between the inner branch and the
        // join they now share. That arm is not in the inner branch's region,
        // and the structural walk never enters it from there.
        let joins = self.branch_joins()?;
        // The loop test dominates the body through the latch. Its validated
        // back edge starts the *next* evaluation of the condition, which can
        // contain blocks before that test, so a loop test's region ends at
        // the header as well. Every other branch's ends only at its join.
        let mut repeats: Vec<Option<BlockId>> = vec![None; self.blocks.len()];
        for range in loops {
            repeats[range.test.index()].get_or_insert(range.header);
        }
        let mut visited = vec![u32::MAX; self.blocks.len()];
        let mut stack: Vec<BlockId> = Vec::new();
        for (stamp, block) in self.blocks.iter().enumerate() {
            let Some(join) = joins[block.id.index()] else {
                continue;
            };
            let stamp = u32::try_from(stamp).map_err(|_| JitError::Verifier {
                model: MODEL.into(),
                detail: "SSA block count exceeds the region-walk stamp space".into(),
            })?;
            let repeat = repeats[block.id.index()];
            stack.clear();
            stack.extend(block.terminator.edges().map(|edge| edge.target));
            while let Some(inside) = stack.pop() {
                if inside == join || Some(inside) == repeat || visited[inside.index()] == stamp {
                    continue;
                }
                visited[inside.index()] = stamp;
                if !dominance.dominates(block.id, inside) {
                    return Err(JitError::Verifier {
                        model: MODEL.into(),
                        detail: format!(
                            "SSA block {} is entered from outside the region branching from block {}",
                            inside.index(),
                            block.id.index()
                        )
                        .into(),
                    });
                }
                if let Some(inner_join) = joins[inside.index()] {
                    stack.push(inner_join);
                    stack.extend(repeats[inside.index()]);
                } else {
                    stack.extend(
                        self.blocks[inside.index()]
                            .terminator
                            .edges()
                            .map(|edge| edge.target),
                    );
                }
            }
        }
        Ok(joins)
    }

    /// Structural identity rules: block ranges partition the instruction and
    /// parameter vectors in layout order, values are canonically numbered, the
    /// entry block takes no parameters, and exactly one block returns.
    fn validate_layout(&self) -> JitResult<()> {
        let verifier = |detail: String| JitError::Verifier {
            model: MODEL.into(),
            detail: detail.into(),
        };
        if self.blocks.is_empty() {
            return Err(verifier("SSA program declares no blocks".into()));
        }
        if self.entry != BlockId(0) {
            return Err(verifier("SSA entry block is not the first block".into()));
        }
        let mut instruction_cursor = 0;
        let mut parameter_cursor = 0;
        let mut return_blocks = 0;
        for (index, block) in self.blocks.iter().enumerate() {
            if block.id != BlockId::new(index)? {
                return Err(verifier(format!(
                    "SSA block {index} has non-canonical identity"
                )));
            }
            if block.instruction_start != instruction_cursor
                || block.instruction_end < block.instruction_start
                || block.instruction_end > self.instructions.len()
            {
                return Err(verifier(format!(
                    "SSA block {index} does not continue the instruction layout"
                )));
            }
            if block.parameter_start != parameter_cursor
                || block.parameter_end < block.parameter_start
                || block.parameter_end > self.block_parameters.len()
            {
                return Err(verifier(format!(
                    "SSA block {index} does not continue the parameter layout"
                )));
            }
            if index == self.entry.index() && block.parameter_end != block.parameter_start {
                return Err(verifier(
                    "SSA entry block cannot declare block parameters".into(),
                ));
            }
            if matches!(block.terminator, Terminator::Return(_)) {
                return_blocks += 1;
            }
            instruction_cursor = block.instruction_end;
            parameter_cursor = block.parameter_end;
        }
        if instruction_cursor != self.instructions.len()
            || parameter_cursor != self.block_parameters.len()
        {
            return Err(verifier(
                "SSA blocks do not cover every instruction and parameter".into(),
            ));
        }
        if return_blocks != 1 {
            return Err(verifier(format!(
                "SSA program has {return_blocks} return terminators, expected exactly one"
            )));
        }
        if !matches!(
            self.blocks[self.exit.index()].terminator,
            Terminator::Return(_)
        ) {
            return Err(verifier(
                "SSA exit block does not terminate with Return".into(),
            ));
        }
        for (index, instruction) in self.instructions.iter().enumerate() {
            if instruction.result != ValueId::new(index)? {
                return Err(verifier(format!(
                    "SSA instruction {index} has non-canonical result identity"
                )));
            }
        }
        for (index, parameter) in self.block_parameters.iter().enumerate() {
            if parameter.value != ValueId::new(self.instructions.len() + index)? {
                return Err(verifier(format!(
                    "SSA block parameter {index} has non-canonical identity"
                )));
            }
        }
        Ok(())
    }

    /// Every edge names a defined block, every block is reachable from the
    /// entry, and every block either returns or has a successor.
    ///
    /// Back edges are admitted here and classified in [`Self::natural_loops`],
    /// which needs dominance and therefore cannot run before this. What this
    /// pass still relies on is that every *forward* edge runs forward in
    /// layout order, which is what makes the one-pass reachability sweep and
    /// the one-pass dominator computation total.
    fn predecessors_checked(&self) -> JitResult<Vec<Vec<BlockId>>> {
        let verifier = |detail: String| JitError::Verifier {
            model: MODEL.into(),
            detail: detail.into(),
        };
        for block in &self.blocks {
            for edge in block.terminator.edges() {
                if edge.target.index() >= self.blocks.len() {
                    return Err(verifier(format!(
                        "SSA block {} branches to undefined block {}",
                        block.id.index(),
                        edge.target.index()
                    )));
                }
            }
        }
        let mut reachable = vec![false; self.blocks.len()];
        reachable[self.entry.index()] = true;
        for block in &self.blocks {
            if !reachable[block.id.index()] {
                return Err(verifier(format!(
                    "SSA block {} is unreachable from the entry block",
                    block.id.index()
                )));
            }
            if block.terminator.edges().next().is_none()
                && !matches!(block.terminator, Terminator::Return(_))
            {
                return Err(verifier(format!(
                    "SSA block {} has no successor and does not return",
                    block.id.index()
                )));
            }
            for edge in block.terminator.edges() {
                reachable[edge.target.index()] = true;
            }
        }
        Ok(self.predecessors())
    }

    /// Every block reaches the single exit.
    ///
    /// A backwards sweep from the exit over the predecessor map rather than
    /// one reverse pass over the layout: a latch's only successor is its
    /// header, which the layout has already passed, so a single reverse pass
    /// would report every loop as unable to reach the exit.
    fn validate_reaches_exit(&self, predecessors: &[Vec<BlockId>]) -> JitResult<()> {
        let mut reaches_exit = vec![false; self.blocks.len()];
        reaches_exit[self.exit.index()] = true;
        let mut work = vec![self.exit];
        while let Some(block) = work.pop() {
            for predecessor in predecessors[block.index()].iter().copied() {
                if !reaches_exit[predecessor.index()] {
                    reaches_exit[predecessor.index()] = true;
                    work.push(predecessor);
                }
            }
        }
        if let Some(block) = self
            .blocks
            .iter()
            .find(|block| !reaches_exit[block.id.index()])
        {
            return Err(JitError::Verifier {
                model: MODEL.into(),
                detail: format!("SSA block {} cannot reach the exit block", block.id.index())
                    .into(),
            });
        }
        Ok(())
    }

    fn validate_edges(&self) -> JitResult<()> {
        for block in &self.blocks {
            for edge in block.terminator.edges() {
                let target = &self.blocks[edge.target.index()];
                let parameters = self.parameters(target);
                if edge.arguments.len() != parameters.len() {
                    return Err(JitError::Verifier {
                        model: MODEL.into(),
                        detail: format!(
                            "SSA edge {}->{} passes {} argument(s) to {} parameter(s)",
                            block.id.index(),
                            edge.target.index(),
                            edge.arguments.len(),
                            parameters.len()
                        )
                        .into(),
                    });
                }
                for (argument, parameter) in edge.arguments.iter().copied().zip(parameters) {
                    if self.value_type_of(argument)? != parameter.value_type {
                        return Err(JitError::Verifier {
                            model: MODEL.into(),
                            detail: format!(
                                "SSA edge {}->{} binds value {} to a parameter of a different type",
                                block.id.index(),
                                edge.target.index(),
                                argument.index()
                            )
                            .into(),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// Every use is dominated by its definition, and the returned value is a
    /// defined f64.
    fn validate_dominance(&self, dominance: &DominatorTree) -> JitResult<()> {
        let verifier = |detail: String| JitError::Verifier {
            model: MODEL.into(),
            detail: detail.into(),
        };
        let definitions = self.definition_blocks();
        let defining_block = |value: ValueId| -> JitResult<BlockId> {
            definitions
                .get(value.index())
                .copied()
                .ok_or_else(|| verifier(format!("SSA value {} is not defined", value.index())))
        };
        for (index, instruction) in self.instructions.iter().enumerate() {
            let using_block = defining_block(instruction.result)?;
            for operand in instruction.operands.iter().copied() {
                if operand.index() < self.instructions.len() && operand.index() >= index {
                    return Err(verifier(format!(
                        "SSA instruction {index} uses instruction value {} defined no earlier",
                        operand.index()
                    )));
                }
                if !dominance.dominates(defining_block(operand)?, using_block) {
                    return Err(verifier(format!(
                        "SSA instruction {index} uses value {} from a non-dominating block",
                        operand.index()
                    )));
                }
            }
        }
        for block in &self.blocks {
            for use_value in block.terminator.uses() {
                if !dominance.dominates(defining_block(use_value)?, block.id) {
                    return Err(verifier(format!(
                        "SSA block {} terminator uses value {} from a non-dominating block",
                        block.id.index(),
                        use_value.index()
                    )));
                }
                if use_value.index() < self.instructions.len()
                    && use_value.index() >= block.instruction_end
                {
                    return Err(verifier(format!(
                        "SSA block {} terminator uses instruction value {} defined after it",
                        block.id.index(),
                        use_value.index()
                    )));
                }
            }
        }
        if self.value_type_of(self.result())? != ValueType::F64 {
            return Err(verifier(
                "SSA return does not reference a defined f64 value".into(),
            ));
        }
        Ok(())
    }

    /// Only predicates fixed for this analysis may disable a history write.
    /// A conditional can be a flat IfElse or a split branch with a merge.
    fn fixed_guard(
        &self,
        condition: ValueId,
        merge: impl Fn(ValueId) -> Option<[ValueId; 3]>,
    ) -> bool {
        let mut pending = vec![condition];
        let mut seen = rustc_hash::FxHashSet::default();
        while let Some(value) = pending.pop() {
            if !seen.insert(value) {
                continue;
            }
            let Some(inst) = self.instructions.get(value.index()) else {
                let Some(inputs) = merge(value) else {
                    return false;
                };
                pending.extend(inputs);
                continue;
            };
            if matches!(
                inst.op,
                NativeOp::LoadParam(_)
                    | NativeOp::LoadParamGiven(_)
                    | NativeOp::LoadPortConnected(_)
                    | NativeOp::Const(_)
            ) || matches!(inst.op, NativeOp::Analysis(id) if fixed_analysis(id))
            {
                continue;
            }
            // Parameter arithmetic, including checked integer operations,
            // remains fixed. The guard itself still runs and can report an
            // invalid operand before executing either arm.
            if inst.operands.is_empty() || !super::expr::is_parameter_default_op(&inst.op) {
                return false;
            }
            pending.extend_from_slice(&inst.operands);
        }
        true
    }

    /// A time-domain state write must execute exactly once per evaluation
    /// unless a fixed gate disables the entire site.
    ///
    /// Verilog-A analog operators carry per-evaluation state whose continuity
    /// the solver depends on, so sinking one under a mutable guard silently
    /// desynchronizes it. Requiring its block to dominate the exit block is
    /// exactly the condition that it runs *at least* once, and it is the rule
    /// that keeps the conditional-splitting transform sound.
    ///
    /// Loops make "at least once" insufficient, so a state write inside one is
    /// refused as well — including in a loop header, which dominates the exit
    /// and still runs once per iteration. The reason is the state layout, not
    /// this verifier: `CanonicalStateLayout` gives one record to each analog
    /// operator *site*, so a `ddt` inside a loop is one operator holding one
    /// history for every trip the loop takes, which is the right number of
    /// records for exactly one trip and the wrong number for every other. The
    /// language agrees — Verilog-AMS LRM 2.4 section 4.4.1 admits an analog
    /// operator inside a loop only where the iteration count is a constant
    /// expression, whose elaborated form is unrolled into distinct operator
    /// sites. A front end that unrolls such a loop before this level therefore
    /// reaches here with distinct sites and no loop, and is admitted; anything
    /// else is refused by name rather than silently sharing one history.
    fn validate_effect_discipline(
        &self,
        dominance: &DominatorTree,
        loops: &[LoopRange],
        idom: &[Option<BlockId>],
        joins: &[Option<BlockId>],
        predecessors: &[Vec<BlockId>],
    ) -> JitResult<()> {
        // Recover exactly a two-arm selection, including a short-circuit
        // expression. Merging two constants under a mutable condition is
        // still mutable, so the proof must visit the condition as well.
        let merge = |value: ValueId| {
            let index = value.index() - self.instructions.len();
            let join = self
                .blocks
                .get(self.blocks.partition_point(|b| b.parameter_end <= index))?;
            let slot = index - join.parameter_start;
            let parent = idom[join.id.index()]?;
            let sources = &predecessors[join.id.index()];
            if sources.iter().any(|p| p.index() >= join.id.index())
                || joins[parent.index()] != Some(join.id)
            {
                return None;
            }
            let Terminator::Branch {
                condition,
                then_edge,
                else_edge,
            } = &self.blocks[parent.index()].terminator
            else {
                return None;
            };
            if then_edge.target == else_edge.target {
                if then_edge.target != join.id || sources.as_slice() != [parent] {
                    return None;
                }
            } else if sources.len() != 2 {
                return None;
            }
            let arm = |edge: &Edge| {
                if edge.target == join.id {
                    return edge.arguments.get(slot).copied();
                }
                let mut within = sources
                    .iter()
                    .filter(|&&source| dominance.dominates(edge.target, source));
                let source = within.next()?;
                if within.next().is_some() {
                    return None;
                }
                let Terminator::Jump(incoming) = &self.blocks[source.index()].terminator else {
                    return None;
                };
                incoming.arguments.get(slot).copied()
            };
            Some([*condition, arm(then_edge)?, arm(else_edge)?])
        };
        // Walk the enclosing regions, ignoring branches already rejoined
        // before this operation. Check this on the final SSA from either
        // route, independently of the decision to keep a conditional write.
        let fixed_path = |mut cursor: BlockId| {
            while !dominance.dominates(cursor, self.exit) {
                let Some(parent) = idom[cursor.index()] else {
                    return false;
                };
                if let Terminator::Branch { condition, .. } = self.blocks[parent.index()].terminator
                    && joins[parent.index()] != Some(cursor)
                    && !self.fixed_guard(condition, merge)
                {
                    return false;
                }
                cursor = parent;
            }
            true
        };
        for block in &self.blocks {
            let inside_loop = loops
                .iter()
                .find(|range| range.contains(block.id))
                .map(|range| range.header);
            if inside_loop.is_none() && dominance.dominates(block.id, self.exit) {
                continue;
            }
            for instruction in &self.instructions[block.instruction_start..block.instruction_end] {
                if instruction.effects.writes_state()
                    && (inside_loop.is_some() || instruction.requires_unconditional_write())
                {
                    if inside_loop.is_none()
                        && instruction.writes_integration_history()
                        && fixed_path(block.id)
                    {
                        continue;
                    }
                    let detail = match inside_loop {
                        Some(header) => format!(
                            "SSA block {} runs once per iteration of the loop headed by block {} but writes state with {:?}",
                            block.id.index(),
                            header.index(),
                            instruction.op
                        ),
                        None => format!(
                            "SSA block {} executes conditionally but writes state with {:?}",
                            block.id.index(),
                            instruction.op
                        ),
                    };
                    return Err(JitError::Verifier {
                        model: MODEL.into(),
                        detail: detail.into(),
                    });
                }
            }
        }
        Ok(())
    }
}

/// One natural loop, as the contiguous layout range its blocks occupy.
///
/// Header and latch rather than a block set: [`Program::natural_loops`] has
/// already proved every block between them belongs to the loop, so the range
/// *is* the membership test, and both consumers — the allocator's interval
/// extension and the WebAssembly structurizer — want a range rather than a set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LoopRange {
    header: BlockId,
    test: BlockId,
    latch: BlockId,
}

impl LoopRange {
    pub(crate) fn header(self) -> BlockId {
        self.header
    }

    /// The branch choosing between the body and exit, after evaluating
    /// any conditional expressions in the loop guard.
    #[cfg(any(test, feature = "wasm-jit"))]
    pub(crate) fn test(self) -> BlockId {
        self.test
    }

    /// The block whose back edge closes the loop.
    #[cfg_attr(not(feature = "wasm-jit"), allow(dead_code))]
    pub(crate) fn latch(self) -> BlockId {
        self.latch
    }

    /// Whether `block` lies in the loop's layout range.
    ///
    /// The range *is* the membership test: [`Program::natural_loops`] admits
    /// a back edge only after proving every block between the header and the
    /// latch belongs to the loop.
    pub(crate) fn contains_layout(self, block: BlockId) -> bool {
        self.header <= block && block <= self.latch
    }

    fn contains(self, block: BlockId) -> bool {
        self.contains_layout(block)
    }
}

/// Constant-time dominance queries over the immediate-dominator forest.
///
/// A depth-first numbering of the dominator tree turns "does `ancestor`
/// dominate `block`" into one interval containment test. Walking parent links
/// instead is quadratic on a program whose blocks chain one conditional after
/// another, which is exactly what a compact model produces.
struct DominatorTree {
    enter: Vec<usize>,
    exit: Vec<usize>,
}

impl DominatorTree {
    fn new(idom: &[Option<BlockId>], entry: BlockId) -> Self {
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); idom.len()];
        for (index, parent) in idom.iter().enumerate() {
            if index == entry.index() {
                continue;
            }
            if let Some(parent) = parent {
                children[parent.index()].push(index);
            }
        }
        let mut enter = vec![usize::MAX; idom.len()];
        let mut exit = vec![usize::MAX; idom.len()];
        let mut clock = 0;
        let mut stack = vec![(entry.index(), false)];
        while let Some((block, finished)) = stack.pop() {
            if finished {
                exit[block] = clock;
                clock += 1;
                continue;
            }
            enter[block] = clock;
            clock += 1;
            stack.push((block, true));
            for child in children[block].iter().rev() {
                stack.push((*child, false));
            }
        }
        Self { enter, exit }
    }

    fn dominates(&self, ancestor: BlockId, block: BlockId) -> bool {
        let (Some(ancestor_enter), Some(ancestor_exit)) = (
            self.enter.get(ancestor.index()).copied(),
            self.exit.get(ancestor.index()).copied(),
        ) else {
            return false;
        };
        let Some(block_enter) = self.enter.get(block.index()).copied() else {
            return false;
        };
        // A block the depth-first walk never reached has no numbering, and
        // `predecessors_checked` has already rejected that program.
        ancestor_enter != usize::MAX
            && block_enter != usize::MAX
            && ancestor_enter <= block_enter
            && block_enter < ancestor_exit
    }
}

/// Which conditional arm exclusively consumes an instruction's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ArmOwner {
    conditional: usize,
    taken: bool,
}

impl Program {
    /// Preserve conditional error behavior while retaining selects for pure
    /// numeric expressions that benefit from branchless machine code.
    pub(crate) fn lower_executable(program: &NativeProgram) -> JitResult<Self> {
        let lowered = Self::lower(program)?;
        if program.needs_guarded_conditionals() {
            lowered.with_branching_conditionals()
        } else {
            Ok(lowered)
        }
    }

    /// Re-express every `NativeOp::IfElse` as a real two-way branch over
    /// blocks, with the conditional's result arriving as a block parameter.
    ///
    /// The postfix stream evaluates both arms before selecting between them,
    /// so this is the inverse of that if-conversion: an instruction whose
    /// every consumer sits inside one arm sinks into that arm's block and
    /// therefore executes only when the arm is taken. A `MAY_FAIL` operand —
    /// a bounds-checked dynamic array read, a table lookup — then raises a
    /// runtime error only on the path that actually reads it, which the select
    /// form cannot express. Time-domain writes stay unconditional unless
    /// every enclosing predicate fixes the integration site for the whole run.
    ///
    /// Values agree bit-for-bit with the select form whenever both arms are
    /// pure, and the conditional's own truthiness (nonzero, NaN included) is
    /// unchanged; the backends realize it with the same comparison.
    pub(crate) fn with_branching_conditionals(&self) -> JitResult<Self> {
        if !self.is_single_block() {
            return Err(JitError::Verifier {
                model: MODEL.into(),
                detail: "conditional splitting consumes the single-block postfix lift".into(),
            });
        }
        if !self
            .instructions
            .iter()
            .any(|instruction| matches!(instruction.op, NativeOp::IfElse))
        {
            return Ok(self.clone());
        }
        let owners = self.conditional_arm_owners();
        ConditionalSplitter::new(self, &owners)?.run()
    }

    /// For each instruction, the conditional arm that exclusively consumes it.
    ///
    /// Uses always carry a larger index than their definition, so one reverse
    /// pass reaches the fixed point: an instruction belongs to an arm exactly
    /// when every one of its use sites is either that conditional's arm
    /// operand or another instruction already attributed to the same arm.
    fn conditional_arm_owners(&self) -> Vec<Option<ArmOwner>> {
        enum UseSite {
            /// The arm operand of a conditional: the use happens only when
            /// that arm is taken.
            Arm(ArmOwner),
            /// An ordinary operand of another instruction — a conditional's
            /// own condition included, since that is evaluated exactly when
            /// the conditional is. The use inherits whatever arm the using
            /// instruction turns out to belong to.
            Operand(usize),
            /// The program result: the use happens unconditionally.
            Unconditional,
        }

        let mut use_sites: Vec<Vec<UseSite>> = Vec::with_capacity(self.instructions.len());
        use_sites.resize_with(self.instructions.len(), Vec::new);
        for (index, instruction) in self.instructions.iter().enumerate() {
            let conditional = matches!(instruction.op, NativeOp::IfElse);
            for (position, operand) in instruction.operands.iter().copied().enumerate() {
                let site = if conditional && (position == 1 || position == 2) {
                    UseSite::Arm(ArmOwner {
                        conditional: index,
                        taken: position == 1,
                    })
                } else {
                    UseSite::Operand(index)
                };
                use_sites[operand.index()].push(site);
            }
        }
        use_sites[self.result().index()].push(UseSite::Unconditional);

        let mut owners: Vec<Option<ArmOwner>> = vec![None; self.instructions.len()];
        for index in (0..self.instructions.len()).rev() {
            // A value-returning system function's call is the one journal
            // write that must sink: it opens files, reads them and draws from
            // seeds, so an arm that is not taken must not call it.
            let arm_call = matches!(
                self.instructions[index].op,
                NativeOp::SystemCall { .. } | NativeOp::SystemOutput { .. }
            );
            let integration = self.instructions[index].writes_integration_history();
            if (self.instructions[index].requires_unconditional_write() && !integration)
                || (self.instructions[index].effects.writes_journal() && !arm_call)
            {
                continue;
            }
            let mut owner: Option<ArmOwner> = None;
            let mut exclusive = !use_sites[index].is_empty();
            for site in &use_sites[index] {
                let candidate = match site {
                    UseSite::Arm(arm) => Some(*arm),
                    UseSite::Operand(user) => owners[*user],
                    UseSite::Unconditional => None,
                };
                let Some(candidate) = candidate else {
                    exclusive = false;
                    break;
                };
                match owner {
                    None => owner = Some(candidate),
                    Some(existing) if existing == candidate => {}
                    Some(_) => {
                        exclusive = false;
                        break;
                    }
                }
            }
            if exclusive && integration {
                let mut gate = owner;
                while let Some(arm) = gate {
                    if !self.fixed_guard(self.instructions[arm.conditional].operands[0], |_| None) {
                        exclusive = false;
                        break;
                    }
                    gate = owners[arm.conditional];
                }
            }
            if exclusive {
                owners[index] = owner;
            }
        }
        owners
    }
}

/// Rebuilds a single-block program as a diamond-structured block program.
///
/// Blocks are emitted in layout order, so a block's instruction range is
/// closed before the next block opens. A branch's terminator is written after
/// its arms are laid out, which is the only point at which the join block's
/// identity is known.
struct ConditionalSplitter<'a> {
    source: &'a Program,
    /// Every `IfElse` becomes a terminator rather than an instruction, so the
    /// rebuilt program is shorter and block parameters number from here.
    instruction_count: usize,
    regions: HashMap<ArmOwner, Vec<usize>>,
    outer: Vec<usize>,
    remap: Vec<Option<ValueId>>,
    instructions: Vec<Instruction>,
    parameters: Vec<BlockParameter>,
    blocks: Vec<BasicBlock>,
    current: BlockId,
}

/// One pending step of [`ConditionalSplitter::emit`].
enum SplitStep {
    /// Emit `members[next..]` into the current block.
    Region { members: Vec<usize>, next: usize },
    /// The then arm of conditional `index` is laid out: close it and lay out
    /// the else arm.
    Else {
        index: usize,
        condition: ValueId,
        branch_block: BlockId,
        then_entry: BlockId,
        then_value: ValueId,
        else_value: ValueId,
    },
    /// Both arms of conditional `index` are laid out: close the else arm,
    /// open the join and write the branch and arm terminators.
    Join {
        index: usize,
        condition: ValueId,
        branch_block: BlockId,
        then_entry: BlockId,
        then_tail: BlockId,
        then_argument: ValueId,
        else_entry: BlockId,
        else_value: ValueId,
    },
}

impl<'a> ConditionalSplitter<'a> {
    fn new(source: &'a Program, owners: &[Option<ArmOwner>]) -> JitResult<Self> {
        let mut regions: HashMap<ArmOwner, Vec<usize>> = HashMap::new();
        let mut outer = Vec::new();
        for (index, owner) in owners.iter().enumerate() {
            match owner {
                Some(arm) => regions.entry(*arm).or_default().push(index),
                None => outer.push(index),
            }
        }
        let conditionals = source
            .instructions
            .iter()
            .filter(|instruction| matches!(instruction.op, NativeOp::IfElse))
            .count();
        let mut splitter = Self {
            source,
            instruction_count: source.instructions.len() - conditionals,
            regions,
            outer,
            remap: vec![None; source.instructions.len()],
            instructions: Vec::with_capacity(source.instructions.len()),
            parameters: Vec::new(),
            blocks: Vec::new(),
            current: BlockId(0),
        };
        splitter.current = splitter.open_block(0)?;
        Ok(splitter)
    }

    fn open_block(&mut self, parameter_count: usize) -> JitResult<BlockId> {
        let id = BlockId::new(self.blocks.len())?;
        let parameter_start = self.parameters.len();
        for offset in 0..parameter_count {
            self.parameters.push(BlockParameter {
                value: ValueId::new(self.instruction_count + parameter_start + offset)?,
                value_type: ValueType::F64,
            });
        }
        self.blocks.push(BasicBlock {
            id,
            parameter_start,
            parameter_end: self.parameters.len(),
            instruction_start: self.instructions.len(),
            instruction_end: self.instructions.len(),
            // Every block created here is closed with its real terminator
            // before `finish`; a leaked placeholder produces a second `Return`
            // and the verifier rejects the program.
            terminator: Terminator::Return(ValueId(0)),
        });
        Ok(id)
    }

    fn close_range(&mut self, id: BlockId) {
        self.blocks[id.index()].instruction_end = self.instructions.len();
    }

    fn take_region(&mut self, conditional: usize, taken: bool) -> Vec<usize> {
        self.regions
            .remove(&ArmOwner { conditional, taken })
            .unwrap_or_default()
    }

    fn mapped(&self, value: ValueId) -> JitResult<ValueId> {
        self.remap[value.index()].ok_or_else(|| JitError::Verifier {
            model: MODEL.into(),
            detail: format!(
                "conditional splitting reached value {} before its definition",
                value.index()
            )
            .into(),
        })
    }

    /// Emit `region`, splitting each `IfElse` in it into a branch, its two
    /// arm regions and a join.
    ///
    /// The arms are walked from a stack of pending steps rather than by
    /// recursion: a right-nested `?:` chain puts each conditional in the else
    /// region of the last, as deep as the chain is long.
    fn emit(&mut self, region: Vec<usize>) -> JitResult<()> {
        let source = self.source;
        let mut pending = vec![SplitStep::Region {
            members: region,
            next: 0,
        }];
        while let Some(step) = pending.pop() {
            match step {
                SplitStep::Region { members, next } => {
                    for position in next..members.len() {
                        let index = members[position];
                        let instruction = &source.instructions[index];
                        if !matches!(instruction.op, NativeOp::IfElse) {
                            let operands = instruction
                                .operands
                                .iter()
                                .copied()
                                .map(|operand| self.mapped(operand))
                                .collect::<JitResult<Vec<_>>>()?
                                .into_boxed_slice();
                            let result = ValueId::new(self.instructions.len())?;
                            self.instructions.push(Instruction {
                                result,
                                value_type: instruction.value_type,
                                op: instruction.op,
                                operands,
                                effects: instruction.effects,
                            });
                            self.remap[index] = Some(result);
                            continue;
                        }

                        let [condition, then_value, else_value] = *instruction.operands else {
                            return Err(JitError::Verifier {
                                model: MODEL.into(),
                                detail: "conditional splitting requires three IfElse operands"
                                    .into(),
                            });
                        };
                        let condition = self.mapped(condition)?;
                        let branch_block = self.current;
                        self.close_range(branch_block);

                        let then_entry = self.open_block(0)?;
                        self.current = then_entry;
                        let then_members = self.take_region(index, true);
                        // Popped in order: the then arm, the else arm, the
                        // join, then the rest of this region.
                        pending.push(SplitStep::Region {
                            members,
                            next: position + 1,
                        });
                        pending.push(SplitStep::Else {
                            index,
                            condition,
                            branch_block,
                            then_entry,
                            then_value,
                            else_value,
                        });
                        pending.push(SplitStep::Region {
                            members: then_members,
                            next: 0,
                        });
                        break;
                    }
                }
                SplitStep::Else {
                    index,
                    condition,
                    branch_block,
                    then_entry,
                    then_value,
                    else_value,
                } => {
                    let then_tail = self.current;
                    let then_argument = self.mapped(then_value)?;
                    self.close_range(then_tail);

                    let else_entry = self.open_block(0)?;
                    self.current = else_entry;
                    let else_members = self.take_region(index, false);
                    pending.push(SplitStep::Join {
                        index,
                        condition,
                        branch_block,
                        then_entry,
                        then_tail,
                        then_argument,
                        else_entry,
                        else_value,
                    });
                    pending.push(SplitStep::Region {
                        members: else_members,
                        next: 0,
                    });
                }
                SplitStep::Join {
                    index,
                    condition,
                    branch_block,
                    then_entry,
                    then_tail,
                    then_argument,
                    else_entry,
                    else_value,
                } => {
                    let else_tail = self.current;
                    let else_argument = self.mapped(else_value)?;
                    self.close_range(else_tail);

                    let join = self.open_block(1)?;
                    let merged = self.parameters[self.blocks[join.index()].parameter_start].value;
                    self.blocks[branch_block.index()].terminator = Terminator::Branch {
                        condition,
                        then_edge: Edge::new(then_entry, Vec::new()),
                        else_edge: Edge::new(else_entry, Vec::new()),
                    };
                    self.blocks[then_tail.index()].terminator =
                        Terminator::Jump(Edge::new(join, vec![then_argument]));
                    self.blocks[else_tail.index()].terminator =
                        Terminator::Jump(Edge::new(join, vec![else_argument]));
                    self.current = join;
                    self.remap[index] = Some(merged);
                }
            }
        }
        Ok(())
    }

    fn run(mut self) -> JitResult<Program> {
        let outer = std::mem::take(&mut self.outer);
        self.emit(outer)?;
        let result = self.mapped(self.source.result())?;
        let exit = self.current;
        self.close_range(exit);
        self.blocks[exit.index()].terminator = Terminator::Return(result);
        let program = Program {
            entry: BlockId(0),
            exit,
            blocks: self.blocks,
            block_parameters: self.parameters,
            instructions: self.instructions,
            maximum_stack_depth: self.source.maximum_stack_depth,
        };
        program.validate()?;
        Ok(program)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ExpressionId(u32);

impl ExpressionId {
    fn new(index: usize) -> JitResult<Self> {
        u32::try_from(index)
            .map(Self)
            .map_err(|_| JitError::Verifier {
                model: MODEL.into(),
                detail: format!("SSA expression count {index} exceeds the u32 identity space")
                    .into(),
            })
    }

    fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug)]
struct InternedExpression {
    op: NativeOp,
    operands: Box<[ExpressionId]>,
}

#[derive(Default)]
struct ExpressionInterner {
    expressions: Vec<InternedExpression>,
    buckets: HashMap<u64, Vec<ExpressionId>>,
}

impl ExpressionInterner {
    fn intern(&mut self, op: NativeOp, operands: Box<[ExpressionId]>) -> JitResult<ExpressionId> {
        let hash = native_op_hash(op, operands.iter().map(|operand| operand.index()));
        if let Some(existing) = self.buckets.get(&hash).and_then(|entries| {
            entries.iter().copied().find(|candidate| {
                let expression = &self.expressions[candidate.index()];
                native_ops_are_codegen_identical(expression.op, op)
                    && expression.operands.as_ref() == operands.as_ref()
            })
        }) {
            return Ok(existing);
        }
        let expression = ExpressionId::new(self.expressions.len())?;
        self.expressions.push(InternedExpression { op, operands });
        self.buckets.entry(hash).or_default().push(expression);
        Ok(expression)
    }

    fn unique(&mut self, op: NativeOp, operands: Box<[ExpressionId]>) -> JitResult<ExpressionId> {
        let expression = ExpressionId::new(self.expressions.len())?;
        self.expressions.push(InternedExpression { op, operands });
        Ok(expression)
    }
}

/// Stateful builder used for both one-result entries and source-ordered
/// assignment batches. Structural expression identities make equivalent DAG
/// nodes reusable even when their postfix programs are lowered separately.
struct ProgramLowerer {
    instructions: Vec<Instruction>,
    value_expressions: Vec<ExpressionId>,
    expressions: ExpressionInterner,
    reusable_values: HashMap<ExpressionId, ValueId>,
}

impl ProgramLowerer {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            instructions: Vec::with_capacity(capacity),
            value_expressions: Vec::with_capacity(capacity),
            expressions: ExpressionInterner::default(),
            reusable_values: HashMap::new(),
        }
    }

    fn append(&mut self, program: &NativeProgram) -> JitResult<(ValueId, usize)> {
        program.validate_dependency_metadata()?;

        let mut stack: Vec<ValueId> = Vec::with_capacity(program.max_stack_depth());
        let mut saved = Vec::new();
        let mut observed_maximum_depth = 0;
        for op in program.ops().iter().copied() {
            let (pop_count, push_count) = native_op_stack_effect(&op);
            if push_count != 1 {
                return Err(JitError::Verifier {
                    model: MODEL.into(),
                    detail: format!(
                        "native op {op:?} declares unsupported SSA result count {push_count}"
                    )
                    .into(),
                });
            }
            let operand_start =
                stack
                    .len()
                    .checked_sub(pop_count)
                    .ok_or_else(|| JitError::Verifier {
                        model: MODEL.into(),
                        detail: format!(
                            "native op {op:?} consumes {pop_count} value(s) at SSA depth {}",
                            stack.len()
                        )
                        .into(),
                    })?;
            let operands = stack.split_off(operand_start).into_boxed_slice();
            let result = if let NativeOp::Recall(distance) = op {
                saved
                    .len()
                    .checked_sub(distance)
                    .and_then(|i| saved.get(i))
                    .copied()
                    .ok_or_else(|| JitError::Verifier {
                        model: MODEL.into(),
                        detail: "postfix reference has no preceding definition".into(),
                    })?
            } else if op == NativeOp::SaveTop {
                saved.push(operands[0]);
                operands[0]
            } else if let NativeOp::LoadPackedVariableDyn {
                base,
                validity_base,
                len,
                layout,
            } = op
            {
                if layout.chunk_len() != Some(len) {
                    return Err(JitError::Verifier {
                        model: MODEL.into(),
                        detail: "invalid packed input layout".into(),
                    });
                }
                let width = layout.width().expect("validated packed width");
                let chunks = layout.chunks_per_word().expect("validated packed chunks");
                // Both selectors are already SSA values; no consumer can reevaluate them.
                let word = self.emit(
                    NativeOp::CheckedArrayIndex {
                        len: layout.word_len as usize,
                        lower: layout.word_lower,
                    },
                    Box::new([operands[0]]),
                )?;
                let mut bit = self.emit(
                    NativeOp::CheckedArrayIndex {
                        len: width as usize,
                        lower: layout.packed_msb.min(layout.packed_lsb),
                    },
                    Box::new([operands[1]]),
                )?;
                if layout.packed_msb < layout.packed_lsb {
                    bit = self.emit(
                        NativeOp::SubFromConst(f64::from(width - 1)),
                        Box::new([bit]),
                    )?;
                }
                let chunk_bits = f64::from(crate::array_index::PACKED_CHUNK_BITS);
                let quotient = self.emit(NativeOp::DivConst(chunk_bits), Box::new([bit]))?;
                let chunk = self.emit(
                    NativeOp::UnaryMath(UnaryMathOp::Floor),
                    Box::new([quotient]),
                )?;
                let first_bit = self.emit(NativeOp::MulConst(chunk_bits), Box::new([chunk]))?;
                let shift = self.emit(NativeOp::Sub, Box::new([bit, first_bit]))?;
                let word = self.emit(NativeOp::MulConst(f64::from(chunks)), Box::new([word]))?;
                let offset = self.emit(NativeOp::Add, Box::new([word, chunk]))?;
                let encoded = self.emit(
                    NativeOp::LoadVariableDyn {
                        base,
                        len,
                        lower: 0,
                    },
                    Box::new([offset]),
                )?;
                let available = self.emit(
                    NativeOp::LoadVariableDyn {
                        base: validity_base,
                        len,
                        lower: 0,
                    },
                    Box::new([offset]),
                )?;
                let encoded = self.emit(NativeOp::DiscreteValue, Box::new([available, encoded]))?;
                let rounded =
                    self.emit(NativeOp::UnaryMath(UnaryMathOp::Floor), Box::new([encoded]))?;
                let integral = self.emit(
                    NativeOp::Compare(CompareOp::Eq),
                    Box::new([rounded, encoded]),
                )?;
                let nonnegative = self.emit(
                    NativeOp::CompareConst(CompareOp::Ge, 0.0),
                    Box::new([encoded]),
                )?;
                let in_range = self.emit(
                    NativeOp::CompareConst(
                        CompareOp::Lt,
                        f64::from(1u32 << (2 * crate::array_index::PACKED_CHUNK_BITS)),
                    ),
                    Box::new([encoded]),
                )?;
                let valid = self.emit(
                    NativeOp::Logical(LogicalOp::And),
                    Box::new([integral, nonnegative]),
                )?;
                let valid = self.emit(
                    NativeOp::Logical(LogicalOp::And),
                    Box::new([valid, in_range]),
                )?;
                let encoded = self.emit(NativeOp::DiscreteValue, Box::new([valid, encoded]))?;
                let known_shift = self.emit(NativeOp::AddConst(chunk_bits), Box::new([shift]))?;
                let known = self.emit(
                    NativeOp::IntegerBinary(IntegerBinaryOp::Shr),
                    Box::new([encoded, known_shift]),
                )?;
                let known = self.emit(
                    NativeOp::IntegerBinaryConst(IntegerBinaryOp::BitAnd, 1),
                    Box::new([known]),
                )?;
                let value = self.emit(
                    NativeOp::IntegerBinary(IntegerBinaryOp::Shr),
                    Box::new([encoded, shift]),
                )?;
                let value = self.emit(
                    NativeOp::IntegerBinaryConst(IntegerBinaryOp::BitAnd, 1),
                    Box::new([value]),
                )?;
                self.emit(NativeOp::DiscreteValue, Box::new([known, value]))?
            } else if let NativeOp::LoadDiscreteVariableDyn {
                base,
                validity_base,
                len,
                lower,
            } = op
            {
                let selector = operands[0];
                let valid = self.emit(
                    NativeOp::LoadVariableDyn {
                        base: validity_base,
                        len,
                        lower,
                    },
                    Box::new([selector]),
                )?;
                let value = self.emit(
                    NativeOp::LoadVariableDyn { base, len, lower },
                    Box::new([selector]),
                )?;
                self.emit(NativeOp::DiscreteValue, Box::new([valid, value]))?
            } else {
                self.emit(op, operands)?
            };
            stack.push(result);
            observed_maximum_depth = observed_maximum_depth.max(stack.len());
        }

        let [result] = stack.as_slice() else {
            return Err(JitError::Verifier {
                model: MODEL.into(),
                detail: format!(
                    "SSA lowering ends with {} live values, expected exactly one",
                    stack.len()
                )
                .into(),
            });
        };
        if observed_maximum_depth != program.max_stack_depth() {
            return Err(JitError::Verifier {
                model: MODEL.into(),
                detail: format!(
                    "SSA observed stack depth {observed_maximum_depth}, native metadata records {}",
                    program.max_stack_depth()
                )
                .into(),
            });
        }
        Ok((*result, observed_maximum_depth))
    }

    fn emit(&mut self, op: NativeOp, operands: Box<[ValueId]>) -> JitResult<ValueId> {
        let operand_expressions = operands
            .iter()
            .map(|operand| {
                self.value_expressions
                    .get(operand.index())
                    .copied()
                    .ok_or_else(|| JitError::Verifier {
                        model: MODEL.into(),
                        detail: format!(
                            "SSA expression identity is missing for operand {}",
                            operand.index()
                        )
                        .into(),
                    })
            })
            .collect::<JitResult<Vec<_>>>()?
            .into_boxed_slice();
        if matches!(op, NativeOp::IfElse)
            && let [_, then_value, else_value] = operands.as_ref()
            && then_value == else_value
        {
            return Ok(*then_value);
        }
        let effects = Effects::for_op(op);
        let expression = if effects.permits_result_sharing() {
            let expression = self.expressions.intern(op, operand_expressions)?;
            if let Some(result) = self.reusable_values.get(&expression).copied() {
                return Ok(result);
            }
            expression
        } else {
            self.reusable_values.clear();
            self.expressions.unique(op, operand_expressions)?
        };
        let result = ValueId::new(self.instructions.len())?;
        self.instructions.push(Instruction {
            result,
            value_type: ValueType::F64,
            op,
            operands,
            effects,
        });
        self.value_expressions.push(expression);
        if effects.permits_result_sharing() {
            self.reusable_values.insert(expression, result);
        }
        Ok(result)
    }

    fn finish(self, result: ValueId, maximum_stack_depth: usize) -> JitResult<Program> {
        Program::single_block(self.instructions, result, maximum_stack_depth)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AssignmentOutput {
    variable_index: usize,
    instruction_end: usize,
    value: ValueId,
}

impl AssignmentOutput {
    pub(crate) fn variable_index(self) -> usize {
        self.variable_index
    }

    pub(crate) fn instruction_end(self) -> usize {
        self.instruction_end
    }

    pub(crate) fn value(self) -> ValueId {
        self.value
    }
}

/// One SSA DAG with source-order publication points for a safe batch of direct
/// assignments. Stores are deliberately not represented as movable SSA ops:
/// each output boundary remains observable before any later failing program.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AssignmentProgram {
    program: Program,
    outputs: Box<[AssignmentOutput]>,
}

impl AssignmentProgram {
    pub(crate) fn lower(assignments: &[(usize, &NativeProgram)]) -> JitResult<Self> {
        if assignments.is_empty() {
            return Err(JitError::Verifier {
                model: MODEL.into(),
                detail: "cannot lower an empty direct-assignment batch".into(),
            });
        }
        let capacity = assignments
            .iter()
            .map(|(_, program)| program.ops().len())
            .fold(0_usize, usize::saturating_add);
        let mut lowerer = ProgramLowerer::with_capacity(capacity);
        let mut maximum_stack_depth = 0;
        let mut outputs = Vec::with_capacity(assignments.len());
        let mut final_result = None;
        for (variable_index, native) in assignments.iter().copied() {
            let (result, stack_depth) = lowerer.append(native)?;
            maximum_stack_depth = maximum_stack_depth.max(stack_depth);
            let instruction_end = lowerer.instructions.len();
            if instruction_end == 0 || result.index() >= instruction_end {
                return Err(JitError::Verifier {
                    model: MODEL.into(),
                    detail: "direct-assignment output is not dominated by its publication boundary"
                        .into(),
                });
            }
            outputs.push(AssignmentOutput {
                variable_index,
                instruction_end,
                value: result,
            });
            final_result = Some(result);
        }
        // Outputs at the same instruction boundary have no computation,
        // failure point, or variable read between them. Targets are distinct
        // by the assignment batch contract, so address order is equivalent
        // and substantially improves large-array store locality.
        outputs.sort_by_key(|output| (output.instruction_end, output.variable_index));
        let program = lowerer.finish(
            final_result.expect("non-empty assignment batch has a final result"),
            maximum_stack_depth,
        )?;
        let program = eliminate_dead_instructions(program, &mut outputs)?;
        Ok(Self {
            program,
            outputs: outputs.into_boxed_slice(),
        })
    }

    pub(crate) fn program(&self) -> &Program {
        &self.program
    }

    pub(crate) fn outputs(&self) -> &[AssignmentOutput] {
        &self.outputs
    }
}

/// One value while a [`ProgramBuilder`] is still open.
///
/// A block parameter's final [`ValueId`] is `instructions.len() + k`, which is
/// not known until the last instruction is emitted, so a builder cannot hand
/// out final identities as it goes. Naming the two spaces separately and
/// resolving both in [`ProgramBuilder::finish`] keeps that rule in the one
/// module that owns it, rather than obliging every producer to reproduce it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuilderValue {
    Instruction(usize),
    Parameter(usize),
}

/// How a block under construction ends.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum BuilderTerminator {
    Return(BuilderValue),
    Jump {
        target: BlockId,
        arguments: Vec<BuilderValue>,
    },
    Branch {
        condition: BuilderValue,
        then_target: BlockId,
        then_arguments: Vec<BuilderValue>,
        else_target: BlockId,
        else_arguments: Vec<BuilderValue>,
    },
}

#[derive(Debug)]
struct BuilderBlock {
    parameter_start: usize,
    parameter_end: usize,
    instruction_start: usize,
    instruction_end: usize,
    terminator: Option<BuilderTerminator>,
}

#[derive(Debug)]
struct BuilderInstruction {
    op: NativeOp,
    operands: Box<[BuilderValue]>,
    value_type: ValueType,
}

/// Construct a multi-block [`Program`] directly, rather than by lifting a
/// postfix stream.
///
/// The block list and every block's parameters are fixed when the builder is
/// created, because the identity rules make both positional: a block owns a
/// contiguous instruction range in layout order, and the flat parameter vector
/// is laid out in the same order. Filling the blocks afterwards, in order, is
/// what keeps those two facts true by construction instead of by assertion.
#[derive(Debug)]
pub(crate) struct ProgramBuilder {
    blocks: Vec<BuilderBlock>,
    parameter_types: Vec<ValueType>,
    instructions: Vec<BuilderInstruction>,
    open: Option<usize>,
    /// How many blocks are filled: they fill in layout order, so also the
    /// index of the next one.
    filled: usize,
}

impl ProgramBuilder {
    /// Open a builder over `blocks` blocks, the n-th taking the parameter
    /// types in `parameters[n]`.
    pub(crate) fn new(parameters: &[Vec<ValueType>]) -> JitResult<Self> {
        if parameters.is_empty() {
            return Err(JitError::Verifier {
                model: MODEL.into(),
                detail: "SSA program builder declares no blocks".into(),
            });
        }
        let mut parameter_types = Vec::new();
        let blocks = parameters
            .iter()
            .map(|types| {
                let parameter_start = parameter_types.len();
                parameter_types.extend(types.iter().copied());
                BuilderBlock {
                    parameter_start,
                    parameter_end: parameter_types.len(),
                    instruction_start: 0,
                    instruction_end: 0,
                    terminator: None,
                }
            })
            .collect();
        Ok(Self {
            blocks,
            parameter_types,
            instructions: Vec::new(),
            open: None,
            filled: 0,
        })
    }

    /// The `index`-th parameter of `block`.
    pub(crate) fn parameter(&self, block: BlockId, index: usize) -> JitResult<BuilderValue> {
        let block = self
            .blocks
            .get(block.index())
            .ok_or_else(|| self.verifier(format!("SSA builder has no block {}", block.index())))?;
        let flat = block.parameter_start + index;
        if flat >= block.parameter_end {
            return Err(self.verifier(format!(
                "SSA builder block declares {} parameters, not {}",
                block.parameter_end - block.parameter_start,
                index + 1
            )));
        }
        Ok(BuilderValue::Parameter(flat))
    }

    /// Start filling `block`. Blocks must be filled in layout order.
    pub(crate) fn begin_block(&mut self, block: BlockId) -> JitResult<()> {
        if self.open.is_some() {
            return Err(self.verifier(format!(
                "SSA builder block {} is still open",
                self.open.unwrap_or_default()
            )));
        }
        if block.index() != self.filled {
            return Err(self.verifier(format!(
                "SSA builder block {} was filled out of layout order; block {} is next",
                block.index(),
                self.filled
            )));
        }
        let start = self.instructions.len();
        let entry = &mut self.blocks[block.index()];
        entry.instruction_start = start;
        entry.instruction_end = start;
        self.open = Some(block.index());
        Ok(())
    }

    /// Append one instruction to the open block.
    pub(crate) fn push(
        &mut self,
        op: NativeOp,
        operands: &[BuilderValue],
        value_type: ValueType,
    ) -> JitResult<BuilderValue> {
        if self.open.is_none() {
            return Err(self.verifier("SSA builder has no open block".to_string()));
        }
        let index = self.instructions.len();
        self.instructions.push(BuilderInstruction {
            op,
            operands: operands.to_vec().into_boxed_slice(),
            value_type,
        });
        Ok(BuilderValue::Instruction(index))
    }

    /// Close the open block with its terminator.
    pub(crate) fn end_block(&mut self, terminator: BuilderTerminator) -> JitResult<()> {
        let open = self
            .open
            .take()
            .ok_or_else(|| self.verifier("SSA builder has no open block to end".to_string()))?;
        let end = self.instructions.len();
        let block = &mut self.blocks[open];
        block.instruction_end = end;
        block.terminator = Some(terminator);
        self.filled += 1;
        Ok(())
    }

    pub(crate) fn finish(self, entry: BlockId, exit: BlockId) -> JitResult<Program> {
        if self.open.is_some() {
            return Err(self.verifier("SSA builder finished with an open block".to_string()));
        }
        let instruction_count = self.instructions.len();
        let resolve = |value: BuilderValue| -> JitResult<ValueId> {
            match value {
                BuilderValue::Instruction(index) => ValueId::new(index),
                BuilderValue::Parameter(index) => ValueId::new(instruction_count + index),
            }
        };
        let resolve_all = |values: &[BuilderValue]| -> JitResult<Vec<ValueId>> {
            values.iter().copied().map(resolve).collect()
        };
        let maximum_stack_depth = self
            .instructions
            .iter()
            .map(|instruction| instruction.operands.len().max(1))
            .max()
            .unwrap_or(1);
        let instructions = self
            .instructions
            .iter()
            .enumerate()
            .map(|(index, instruction)| {
                Ok(Instruction {
                    result: ValueId::new(index)?,
                    value_type: instruction.value_type,
                    op: instruction.op,
                    operands: resolve_all(&instruction.operands)?.into_boxed_slice(),
                    effects: Effects::for_op(instruction.op),
                })
            })
            .collect::<JitResult<Vec<_>>>()?;
        let block_parameters = self
            .parameter_types
            .iter()
            .enumerate()
            .map(|(index, value_type)| {
                Ok(BlockParameter {
                    value: ValueId::new(instruction_count + index)?,
                    value_type: *value_type,
                })
            })
            .collect::<JitResult<Vec<_>>>()?;
        let blocks = self
            .blocks
            .iter()
            .enumerate()
            .map(|(index, block)| {
                let terminator = block
                    .terminator
                    .as_ref()
                    .ok_or_else(|| JitError::Verifier {
                        model: MODEL.into(),
                        detail: format!("SSA builder block {index} was never terminated").into(),
                    })?;
                Ok(BasicBlock {
                    id: BlockId::new(index)?,
                    parameter_start: block.parameter_start,
                    parameter_end: block.parameter_end,
                    instruction_start: block.instruction_start,
                    instruction_end: block.instruction_end,
                    terminator: match terminator {
                        BuilderTerminator::Return(value) => Terminator::Return(resolve(*value)?),
                        BuilderTerminator::Jump { target, arguments } => {
                            Terminator::Jump(Edge::new(*target, resolve_all(arguments)?))
                        }
                        BuilderTerminator::Branch {
                            condition,
                            then_target,
                            then_arguments,
                            else_target,
                            else_arguments,
                        } => Terminator::Branch {
                            condition: resolve(*condition)?,
                            then_edge: Edge::new(*then_target, resolve_all(then_arguments)?),
                            else_edge: Edge::new(*else_target, resolve_all(else_arguments)?),
                        },
                    },
                })
            })
            .collect::<JitResult<Vec<_>>>()?;
        let program = Program {
            entry,
            exit,
            blocks,
            block_parameters,
            instructions,
            maximum_stack_depth,
        };
        program.validate()?;
        Ok(program)
    }

    fn verifier(&self, detail: String) -> JitError {
        JitError::Verifier {
            model: MODEL.into(),
            detail: detail.into(),
        }
    }
}

fn eliminate_dead_instructions(
    program: Program,
    outputs: &mut [AssignmentOutput],
) -> JitResult<Program> {
    if !program.is_single_block() {
        return Err(JitError::Verifier {
            model: MODEL.into(),
            detail: "dead-instruction elimination runs before conditional splitting and requires a single-block program".into(),
        });
    }
    let instruction_count = program.instructions.len();
    let mut live = vec![false; instruction_count];
    let mut work = vec![program.result()];
    work.extend(outputs.iter().map(|output| output.value));
    work.extend(
        program
            .instructions
            .iter()
            .filter(|instruction| !instruction.effects.permits_result_sharing())
            .map(|instruction| instruction.result),
    );
    while let Some(value) = work.pop() {
        let Some(marked) = live.get_mut(value.index()) else {
            return Err(JitError::Verifier {
                model: MODEL.into(),
                detail: format!("SSA liveness references undefined value {}", value.index()).into(),
            });
        };
        if *marked {
            continue;
        }
        *marked = true;
        work.extend(program.instructions[value.index()].operands.iter().copied());
    }
    if live.iter().all(|value| *value) {
        return Ok(program);
    }

    let mut prefix = vec![0_usize; instruction_count + 1];
    for (index, is_live) in live.iter().copied().enumerate() {
        prefix[index + 1] = prefix[index] + usize::from(is_live);
    }
    let old_result = program.result();
    let maximum_stack_depth = program.maximum_stack_depth;
    let mut remap = vec![None; instruction_count];
    let mut instructions = Vec::with_capacity(prefix[instruction_count]);
    for (old_index, instruction) in program.instructions.into_iter().enumerate() {
        if !live[old_index] {
            continue;
        }
        let result = ValueId::new(instructions.len())?;
        remap[old_index] = Some(result);
        let operands = instruction
            .operands
            .iter()
            .map(|operand| {
                remap[operand.index()].ok_or_else(|| JitError::Verifier {
                    model: MODEL.into(),
                    detail: format!(
                        "SSA live value {} references removed operand {}",
                        old_index,
                        operand.index()
                    )
                    .into(),
                })
            })
            .collect::<JitResult<Vec<_>>>()?
            .into_boxed_slice();
        instructions.push(Instruction {
            result,
            value_type: instruction.value_type,
            op: instruction.op,
            operands,
            effects: instruction.effects,
        });
    }
    let remap_value = |value: ValueId| {
        remap[value.index()].ok_or_else(|| JitError::Verifier {
            model: MODEL.into(),
            detail: format!("SSA required value {} was removed", value.index()).into(),
        })
    };
    for output in outputs {
        output.value = remap_value(output.value)?;
        output.instruction_end =
            prefix
                .get(output.instruction_end)
                .copied()
                .ok_or_else(|| JitError::Verifier {
                    model: MODEL.into(),
                    detail: "SSA output boundary exceeds the instruction range".into(),
                })?;
    }
    let result = remap_value(old_result)?;
    Program::single_block(instructions, result, maximum_stack_depth)
}

/// One computation and every output slot that consumes its result.
///
/// Sparse Jacobian construction already omits structurally absent axes.  This
/// plan handles the other common source of redundant work: a current
/// contribution stamps the same derivative into positive and negative KCL
/// rows, so the two matrix entries carry byte-for-byte identical programs.
/// Exact SSA equality plus the formal effect gate makes that one computation
/// with two stores without changing numerical semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SharedOutputGroup {
    representative: usize,
    outputs: Vec<usize>,
}

impl SharedOutputGroup {
    pub(crate) fn representative(&self) -> usize {
        self.representative
    }

    pub(crate) fn outputs(&self) -> &[usize] {
        &self.outputs
    }
}

pub(crate) fn plan_shared_outputs(
    programs: &[impl std::borrow::Borrow<Program>],
) -> Vec<SharedOutputGroup> {
    group_outputs_by(programs, |program| {
        let mut hash = rustc_hash::FxHasher::default();
        program.codegen_identity_hash(&mut hash);
        hash.finish()
    })
}

fn group_outputs_by(
    programs: &[impl std::borrow::Borrow<Program>],
    hash: impl Fn(&Program) -> u64,
) -> Vec<SharedOutputGroup> {
    let mut groups: Vec<SharedOutputGroup> = Vec::with_capacity(programs.len());
    // Even a wide Jacobian can repeat just a handful of programs. In that
    // case an exact scan costs less than hashing every instruction in a row.
    let mut buckets = rustc_hash::FxHashMap::<u64, usize>::default();
    for (output, program) in programs.iter().enumerate() {
        let program = program.borrow();
        let matches = |group: &SharedOutputGroup| {
            programs[group.representative]
                .borrow()
                .is_codegen_identical_to(program)
        };
        let existing = if !program.permits_result_sharing() {
            None
        } else if programs.len() <= 32 || groups.len() < 16 {
            groups.iter().position(matches)
        } else {
            if buckets.is_empty() {
                buckets.reserve(programs.len().min(128));
                for (index, group) in groups.iter().enumerate() {
                    let prior = programs[group.representative].borrow();
                    if prior.permits_result_sharing() {
                        buckets.entry(hash(prior)).or_insert(index);
                    }
                }
            }
            // Keep one index per fingerprint. A rare collision falls back
            // to exact comparison, preserving every distinct first occurrence.
            let index = *buckets.entry(hash(program)).or_insert(groups.len());
            if index == groups.len() {
                None
            } else if matches(&groups[index]) {
                Some(index)
            } else {
                groups.iter().position(matches)
            }
        };
        if let Some(group) = existing {
            groups[group].outputs.push(output);
        } else {
            groups.push(SharedOutputGroup {
                representative: output,
                outputs: vec![output],
            });
        }
    }
    groups
}

/// The most registers any backend's bank has, scratch registers included.
pub(crate) const LOGICAL_VALUE_REGISTER_COUNT: usize = 21;

/// How one backend's logical register bank maps onto its ABI's preservation
/// rules.
///
/// The allocator needs the second fact as much as the first. A value that is
/// live across a helper call cannot stay in a caller-saved register, because
/// the emitters preserve only the operand stack of the instruction making the
/// call; anything else in a volatile register is gone when the helper returns.
/// A callee-saved register is preserved by the helper itself, so parking the
/// value there costs one prologue save that the whole function shares, instead
/// of a store at the definition and a reload at every later use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RegisterBank {
    count: usize,
    callee_saved_base: usize,
    /// The registers the emitter can use for one instruction: the bank and
    /// whatever it keeps beside it for operands it loads from memory.
    reach: usize,
    /// Whether the emitter writes out the operations of [`Self::writes_out`].
    writes_out: bool,
}

/// A quotient of more products than this goes to its helper on every machine.
const WRITTEN_OUT_TERMS: usize = 4;

impl RegisterBank {
    /// A bank in which every value live across a call has to spill.
    ///
    /// This is AArch64, whose bank deliberately excludes the nonvolatile
    /// D8-D15 so that leaf arithmetic needs no SIMD save area at all.
    pub(crate) const fn all_caller_saved(count: usize) -> Self {
        Self {
            count,
            callee_saved_base: count,
            reach: LOGICAL_VALUE_REGISTER_COUNT,
            writes_out: false,
        }
    }

    /// A bank whose logical registers at or above `callee_saved_base` map to
    /// machine registers the ABI requires a callee to preserve.
    ///
    /// A base at or past the end of the bank means no register in it is
    /// preserved, which is how System V x64 arrives here: it preserves no XMM
    /// register, so its first nonvolatile index is past every allocatable one.
    pub(crate) const fn with_callee_saved_from(count: usize, callee_saved_base: usize) -> Self {
        Self {
            count,
            callee_saved_base: if callee_saved_base < count {
                callee_saved_base
            } else {
                count
            },
            reach: LOGICAL_VALUE_REGISTER_COUNT,
            writes_out: false,
        }
    }

    /// The same bank on a machine that has only `reach` registers in all, so
    /// that the allocation leaves free what each instruction needs of them.
    pub(crate) const fn reaching(self, reach: usize) -> Self {
        Self { reach, ..self }
    }

    pub(crate) const fn count(&self) -> usize {
        self.count
    }

    /// The same bank under an emitter that writes out two frequent
    /// operations every other one leaves to a helper.
    pub(crate) const fn writing_out(self) -> Self {
        Self {
            writes_out: true,
            ..self
        }
    }

    const fn reach(&self) -> usize {
        self.reach
    }

    /// Whether `op`, which has a helper, is emitted as code that keeps every
    /// register but its own: a quotient of a few products, which calls its
    /// helper only for the exact arithmetic out of range, and the test for
    /// analog tasks.
    pub(crate) fn writes_out(&self, op: NativeOp) -> bool {
        self.writes_out
            && matches!(
                op,
                NativeOp::SumProductsDiv(1..=WRITTEN_OUT_TERMS) | NativeOp::AnalogTasksEnabled
            )
    }

    /// Whether `instruction` loses what the caller-saved registers hold.
    fn calls(&self, instruction: &Instruction) -> bool {
        instruction.effects.may_call() && !self.writes_out(instruction.op)
    }

    const fn is_callee_saved(&self, register: usize) -> bool {
        register >= self.callee_saved_base
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ValueLocation {
    Register(usize),
    Spill(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AllocatedInstruction {
    loads: Box<[EdgeMove]>,
    operands: Box<[ValueLocation]>,
    result: ValueLocation,
    home: Option<usize>,
    live_register_mask: u32,
    first_operand_ends: bool,
    only_publishes: bool,
}

impl AllocatedInstruction {
    /// The operands to load from their slots before the instruction runs.
    /// They stay in those registers for later instructions.
    pub(crate) fn loads(&self) -> &[EdgeMove] {
        &self.loads
    }

    pub(crate) fn operands(&self) -> &[ValueLocation] {
        &self.operands
    }

    pub(crate) fn result(&self) -> ValueLocation {
        self.result
    }

    /// The slot to write the result to: the only place it is in, or a second
    /// one beside its register for when it has to leave that.
    pub(crate) fn result_slot(&self) -> Option<usize> {
        self.home
    }

    /// Whether the instruction only stores its operand and nothing reads the
    /// value it passes on, whose place is then the operand's.
    pub(crate) fn only_publishes(&self) -> bool {
        self.only_publishes
    }

    /// The registers this instruction or a later one reads.
    pub(crate) fn live_register_mask(&self) -> u32 {
        self.live_register_mask
    }

    /// Whether the first operand's register is free for the result.
    pub(crate) fn first_operand_ends(&self) -> bool {
        self.first_operand_ends
    }
}

/// One step of an edge's parallel move.
///
/// A naive sequential move loses a value whenever two edge arguments swap
/// locations, so the sequencer orders every move whose destination is not
/// still somebody's source and breaks the remaining cycles through one
/// reserved scratch slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MoveStep {
    Move {
        from: ValueLocation,
        to: ValueLocation,
    },
    SaveToScratch {
        from: ValueLocation,
    },
    RestoreFromScratch {
        to: ValueLocation,
    },
}

/// One move a backend performs on a control-flow edge or before an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EdgeMove {
    from: ValueLocation,
    to: ValueLocation,
}

impl EdgeMove {
    pub(crate) fn from(self) -> ValueLocation {
        self.from
    }

    pub(crate) fn to(self) -> ValueLocation {
        self.to
    }
}

/// Reduce a sequenced parallel move to plain moves, realizing the
/// cycle-breaking scratch as one reserved spill slot.
///
/// A parameter may take the register one predecessor has its argument in, so
/// on another edge that register can hold a different argument, and `x, y =
/// y, x` around a loop is a genuine permutation cycle.
///
/// The scratch is a spill slot rather than a register because a spill slot is
/// the one storage class all three backends already move to and from: x64 and
/// AArch64 each have a `Spill`/`Register` move for every combination, and the
/// WebAssembly encoder gives every value its own local. Reserving a register
/// instead would take one from a bank the widest operation already sizes
/// exactly. The slot is allocated once for the whole function and only when
/// some edge needs it, so a program without a cycle keeps the frame it had.
fn realize_edge_moves(steps: &[MoveStep], scratch: Option<usize>) -> JitResult<Box<[EdgeMove]>> {
    steps
        .iter()
        .map(|step| {
            let scratch = || {
                scratch
                    .map(ValueLocation::Spill)
                    .ok_or(JitError::RegisterAllocation {
                        model: MODEL.into(),
                        detail:
                            "SSA edge move needs a cycle break but no scratch slot was reserved"
                                .into(),
                    })
            };
            match *step {
                MoveStep::Move { from, to } => Ok(EdgeMove { from, to }),
                MoveStep::SaveToScratch { from } => Ok(EdgeMove {
                    from,
                    to: scratch()?,
                }),
                MoveStep::RestoreFromScratch { to } => Ok(EdgeMove {
                    from: scratch()?,
                    to,
                }),
            }
        })
        .collect::<JitResult<Vec<_>>>()
        .map(Vec::into_boxed_slice)
}

/// Whether a sequenced parallel move needs the cycle-breaking scratch.
fn needs_scratch(steps: &[MoveStep]) -> bool {
    steps
        .iter()
        .any(|step| matches!(step, MoveStep::SaveToScratch { .. }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegisterAllocation {
    instructions: Vec<AllocatedInstruction>,
    result: ValueLocation,
    /// The place of each block's branch condition, where it has one.
    conditions: Vec<Option<ValueLocation>>,
    outputs: Vec<ValueLocation>,
    spill_slot_count: usize,
    used_register_count: usize,
    required_register_count: usize,
    edge_moves: Vec<Box<[Box<[EdgeMove]>]>>,
}

/// The spill slots of one function and the values that hold them.
///
/// A large function holds thousands of slots, and the scan visits every
/// instruction, so neither expiring the values whose last use has passed nor
/// finding the lowest free slot may walk them all: the first is a queue of
/// owners by last use, the second a queue of free slots. Both give exactly
/// what a walk of every slot would.
struct SpillSlots<'a> {
    last_use_position: &'a [usize],
    owners: Vec<Option<ValueId>>,
    /// Every free slot below `owners.len()`, lowest first.
    free: BinaryHeap<Reverse<usize>>,
    /// `(last use, slot, value)` for every value given a slot. An entry
    /// whose slot has since been released, or given to another value, is
    /// skipped when it surfaces.
    expiry: BinaryHeap<Reverse<(usize, usize, ValueId)>>,
}

impl<'a> SpillSlots<'a> {
    fn new(last_use_position: &'a [usize]) -> Self {
        Self {
            last_use_position,
            owners: Vec::new(),
            free: BinaryHeap::new(),
            expiry: BinaryHeap::new(),
        }
    }

    /// Give `value` the lowest free slot, or a new one.
    fn allocate(&mut self, value: ValueId) -> usize {
        let slot = match self.free.pop() {
            Some(Reverse(slot)) => slot,
            None => {
                self.owners.push(None);
                self.owners.len() - 1
            }
        };
        self.owners[slot] = Some(value);
        self.expiry.push(Reverse((
            self.last_use_position[value.index()],
            slot,
            value,
        )));
        slot
    }

    fn release(&mut self, slot: usize) {
        if self.owners[slot].take().is_some() {
            self.free.push(Reverse(slot));
        }
    }

    /// Free every slot whose value is last used before `position`.
    fn expire(&mut self, position: usize) {
        while let Some(&Reverse((last_use, slot, value))) = self.expiry.peek() {
            if last_use >= position {
                break;
            }
            self.expiry.pop();
            if self.owners[slot] == Some(value) {
                self.release(slot);
            }
        }
    }
}

/// Order one edge's simultaneous location assignments into machine moves.
///
/// Sources may repeat; destinations may not. Any move whose destination is no
/// longer read can be emitted immediately, and what remains once nothing is
/// emittable is a set of disjoint permutation cycles. Breaking one cycle
/// through the scratch slot unblocks exactly that cycle and no other, so at
/// most one saved value is ever outstanding.
fn sequence_parallel_move(pairs: &[(ValueLocation, ValueLocation)]) -> JitResult<Vec<MoveStep>> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Source {
        Location(ValueLocation),
        Scratch,
    }

    for (index, (_, destination)) in pairs.iter().enumerate() {
        if pairs[..index]
            .iter()
            .any(|(_, earlier)| earlier == destination)
        {
            return Err(JitError::Verifier {
                model: MODEL.into(),
                detail: "SSA edge binds two block parameters to one location".into(),
            });
        }
    }

    let mut pending: Vec<(Source, ValueLocation)> = pairs
        .iter()
        .filter(|(from, to)| from != to)
        .map(|(from, to)| (Source::Location(*from), *to))
        .collect();
    let mut steps = Vec::with_capacity(pending.len());
    let budget = pending.len().saturating_mul(2).saturating_add(1);
    for _ in 0..budget {
        if pending.is_empty() {
            return Ok(steps);
        }
        let ready = pending.iter().position(|(_, destination)| {
            !pending
                .iter()
                .any(|(source, _)| *source == Source::Location(*destination))
        });
        match ready {
            Some(index) => {
                let (source, destination) = pending.remove(index);
                steps.push(match source {
                    Source::Location(from) => MoveStep::Move {
                        from,
                        to: destination,
                    },
                    Source::Scratch => MoveStep::RestoreFromScratch { to: destination },
                });
            }
            None => {
                let (Source::Location(cycle_source), _) = pending[0] else {
                    return Err(JitError::Verifier {
                        model: MODEL.into(),
                        detail: "SSA parallel move reached a second scratch cycle".into(),
                    });
                };
                steps.push(MoveStep::SaveToScratch { from: cycle_source });
                for entry in &mut pending {
                    if entry.0 == Source::Location(cycle_source) {
                        entry.0 = Source::Scratch;
                    }
                }
            }
        }
    }
    Err(JitError::Verifier {
        model: MODEL.into(),
        detail: "SSA parallel move did not terminate within its step budget".into(),
    })
}

/// Give every value that needs one a stack slot, shared by values that are
/// never alive together, and return how many slots there are.
fn number_slots(program: &Program, plan: &RegisterPlan) -> JitResult<(Vec<Option<usize>>, usize)> {
    let mut last_use: Vec<usize> = (0..program.value_count())
        .map(|index| plan.timeline.last(ValueId(index as u32)).unwrap_or(0))
        .collect();
    // A slot is free again after its value's last use in *layout* order, which
    // is its last use in execution order only while control runs forward. A
    // value defined before a loop and read at its top is read again on the
    // next iteration, after its slot has gone to something defined lower in
    // the body. So every value that enters a loop already defined and is read
    // in it keeps its slot to the loop's end.
    let loops = program.loop_ranges()?;
    if !loops.is_empty() {
        // Which *block* defines each value: one defined inside a loop is
        // defined anew on every iteration and needs no extension. A block with
        // no instructions shares its boundary with its neighbours, so the
        // position of a definition cannot tell the two apart.
        let definition_block = program.definition_blocks();
        // Extending one value across an inner loop can carry it into an
        // enclosing one, so the sweep repeats until it is stable. Loops nest,
        // so the number of rounds is bounded by the nesting depth and the
        // bound below is only a backstop.
        for _ in 0..=loops.len() {
            let mut changed = false;
            for range in &loops {
                let header = &program.blocks[range.header().index()];
                let latch = &program.blocks[range.latch().index()];
                let start = Timeline::instruction(header.id, header.instruction_start);
                let end = Timeline::instruction(latch.id, latch.instruction_end);
                for (value, last) in last_use.iter_mut().enumerate() {
                    if definition_block[value] < header.id && (start..end).contains(last) {
                        *last = end;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    let mut slots = vec![None; program.value_count()];
    let mut free = SpillSlots::new(&last_use);
    for block in &program.blocks {
        for index in block.instruction_start..block.instruction_end {
            free.expire(Timeline::instruction(block.id, index));
            let result = program.instructions[index].result;
            if plan.in_memory[result.index()] {
                slots[result.index()] = Some(free.allocate(result));
            }
        }
        // A block parameter is written where the first predecessor in layout
        // order leaves for its block.
        free.expire(Timeline::instruction(block.id, block.instruction_end));
        for edge in block.terminator.edges() {
            for parameter in program.parameters(&program.blocks[edge.target.index()]) {
                let index = parameter.value.index();
                if plan.in_memory[index] && slots[index].is_none() {
                    slots[index] = Some(free.allocate(parameter.value));
                }
            }
        }
    }
    let count = free.owners.len();
    Ok((slots, count))
}

fn register_allocation_error(detail: String) -> JitError {
    JitError::RegisterAllocation {
        model: MODEL.into(),
        detail: detail.into(),
    }
}

impl RegisterAllocation {
    pub(crate) fn build(program: &Program, bank: RegisterBank) -> JitResult<Self> {
        Self::build_with_output_uses(program, bank, &[])
    }

    pub(crate) fn build_for_assignments(
        program: &AssignmentProgram,
        bank: RegisterBank,
    ) -> JitResult<Self> {
        let output_uses = program
            .outputs()
            .iter()
            .map(|output| (output.instruction_end(), output.value()))
            .collect::<Vec<_>>();
        Self::build_with_output_uses(program.program(), bank, &output_uses)
    }

    fn build_with_output_uses(
        program: &Program,
        bank: RegisterBank,
        output_uses: &[(usize, ValueId)],
    ) -> JitResult<Self> {
        program.validate()?;
        let allocatable_register_count = bank.count();
        if !(1..=LOGICAL_VALUE_REGISTER_COUNT).contains(&allocatable_register_count) {
            return Err(JitError::RegisterAllocation {
                model: MODEL.into(),
                detail: format!(
                    "logical value-register count {allocatable_register_count} is outside 1..={LOGICAL_VALUE_REGISTER_COUNT}"
                )
                .into(),
            });
        }
        let instruction_count = program.instructions.len();
        for &(instruction_end, value) in output_uses {
            if instruction_end == 0
                || instruction_end > instruction_count
                || value.index() >= instruction_end
            {
                return Err(JitError::Verifier {
                    model: MODEL.into(),
                    detail: format!(
                        "SSA output value {} is invalid at instruction boundary {instruction_end}",
                        value.index()
                    )
                    .into(),
                });
            }
        }
        if !output_uses.is_empty() && !program.is_single_block() {
            return Err(register_allocation_error(
                "assignment outputs are published from one straight-line block".into(),
            ));
        }

        let plan = plan_registers(program, bank, output_uses)?;
        let (slots, mut spill_slot_count) = number_slots(program, &plan)?;
        let location =
            |value: ValueId, register: Option<usize>| match (register, slots[value.index()]) {
                (Some(register), _) => Ok(ValueLocation::Register(register)),
                (None, Some(slot)) => Ok(ValueLocation::Spill(slot)),
                (None, None) => Err(register_allocation_error(format!(
                    "SSA value {} is in no register and has no slot",
                    value.index()
                ))),
            };

        let mut used_register_count = 0;
        let mut required_register_count = 0;
        let mut instructions = Vec::with_capacity(instruction_count);
        for (instruction, placed) in program.instructions.iter().zip(&plan.instructions) {
            let operands = instruction
                .operands
                .iter()
                .zip(&placed.operands)
                .map(|(operand, register)| location(*operand, *register))
                .collect::<JitResult<Box<[_]>>>()?;
            let loads = placed
                .loads
                .iter()
                .map(|&(value, register)| {
                    Ok(EdgeMove {
                        from: location(value, None)?,
                        to: ValueLocation::Register(register),
                    })
                })
                .collect::<JitResult<Box<[_]>>>()?;
            let allocated = AllocatedInstruction {
                result: if placed.only_publishes {
                    operands[0]
                } else {
                    location(instruction.result, placed.result)?
                },
                loads,
                operands,
                home: slots[instruction.result.index()],
                live_register_mask: placed.live,
                first_operand_ends: placed.first_operand_ends,
                only_publishes: placed.only_publishes,
            };
            let reached = allocated.live_register_mask
                | match allocated.result {
                    ValueLocation::Register(register) => 1 << register,
                    ValueLocation::Spill(_) => 0,
                };
            used_register_count =
                used_register_count.max((u32::BITS - reached.leading_zeros()) as usize);
            required_register_count = required_register_count.max(
                instruction_required_register_count(&allocated, instruction.op),
            );
            instructions.push(allocated);
        }
        for register in plan.parameters.iter().flatten() {
            used_register_count = used_register_count.max(register + 1);
        }

        // Where control leaves a block, a value is where the walk left it.
        let at_end = |block: &BasicBlock, value: ValueId| {
            location(
                value,
                register_holding(&plan.block_ends[block.id.index()], value),
            )
        };
        let mut conditions = Vec::with_capacity(program.blocks.len());
        let mut move_plans: Vec<Vec<Vec<MoveStep>>> = Vec::with_capacity(program.blocks.len());
        for block in &program.blocks {
            conditions.push(match &block.terminator {
                Terminator::Branch { condition, .. } => Some(at_end(block, *condition)?),
                Terminator::Jump(_) | Terminator::Return(_) => None,
            });
            let mut plans = Vec::new();
            for edge in block.terminator.edges() {
                let target = &program.blocks[edge.target.index()];
                let mut pairs = Vec::with_capacity(edge.arguments.len());
                let mut stores = Vec::new();
                for (argument, index) in edge
                    .arguments
                    .iter()
                    .zip(target.parameter_start..target.parameter_end)
                {
                    let parameter = program.block_parameters[index].value;
                    let slot = slots[parameter.index()].map(ValueLocation::Spill);
                    let register = plan.parameters[index].map(ValueLocation::Register);
                    // A parameter in neither place is never read.
                    if let Some(to) = register.or(slot) {
                        pairs.push((at_end(block, *argument)?, to));
                    }
                    if let (Some(from), Some(to)) = (register, slot) {
                        stores.push(MoveStep::Move { from, to });
                    }
                }
                let mut steps = sequence_parallel_move(&pairs)?;
                steps.extend(stores);
                plans.push(steps);
            }
            move_plans.push(plans);
        }

        // One reserved slot serves every cycle in the function: the sequencer
        // keeps at most one value outstanding, and each edge's plan restores
        // it before the branch. Reserving it only when some plan asks keeps a
        // program without a cycle on exactly the frame it had.
        let scratch_slot = move_plans
            .iter()
            .flatten()
            .any(|steps| needs_scratch(steps))
            .then(|| {
                spill_slot_count += 1;
                spill_slot_count - 1
            });
        let edge_moves = move_plans
            .iter()
            .map(|block| {
                block
                    .iter()
                    .map(|steps| realize_edge_moves(steps, scratch_slot))
                    .collect::<JitResult<Vec<_>>>()
                    .map(Vec::into_boxed_slice)
            })
            .collect::<JitResult<Vec<_>>>()?;

        Ok(Self {
            instructions,
            result: at_end(&program.blocks[program.exit.index()], program.result())?,
            conditions,
            outputs: output_uses
                .iter()
                .zip(&plan.outputs)
                .map(|((_, value), register)| location(*value, *register))
                .collect::<JitResult<Vec<_>>>()?,
            spill_slot_count,
            used_register_count,
            required_register_count: required_register_count.max(used_register_count),
            edge_moves,
        })
    }

    /// The parallel move a backend must perform on one outgoing edge before
    /// branching to its target.
    pub(crate) fn edge_moves(&self, block: BlockId, edge: usize) -> JitResult<&[EdgeMove]> {
        self.edge_moves
            .get(block.index())
            .and_then(|edges| edges.get(edge))
            .map(|steps| steps.as_ref())
            .ok_or_else(|| JitError::Verifier {
                model: MODEL.into(),
                detail: format!(
                    "SSA allocation has no move plan for edge {edge} of block {}",
                    block.index()
                )
                .into(),
            })
    }

    pub(crate) fn instructions(&self) -> &[AllocatedInstruction] {
        &self.instructions
    }

    pub(crate) fn result(&self) -> ValueLocation {
        self.result
    }

    /// Where the condition `block` branches on is when it branches.
    pub(crate) fn condition(&self, block: BlockId) -> JitResult<ValueLocation> {
        self.conditions
            .get(block.index())
            .copied()
            .flatten()
            .ok_or_else(|| JitError::Verifier {
                model: MODEL.into(),
                detail: format!("SSA block {} branches on no allocated value", block.index())
                    .into(),
            })
    }

    /// Where each assignment output is when it is published, in their order.
    pub(crate) fn outputs(&self) -> &[ValueLocation] {
        &self.outputs
    }

    pub(crate) fn spill_slot_count(&self) -> usize {
        self.spill_slot_count
    }

    #[cfg(test)]
    pub(crate) fn used_register_count(&self) -> usize {
        self.used_register_count
    }

    pub(crate) fn required_register_count(&self) -> usize {
        self.required_register_count
    }
}

/// The scratch registers `op`'s legalization may take above its operands:
/// two for the extended-range arithmetic, which keeps its plain result and
/// that result's magnitude apart from its operands, one for the products after
/// the first of a quotient, none where it only moves its operands, and one for
/// the rest.
fn scratch_register_count(op: NativeOp) -> usize {
    match op {
        NativeOp::SpiceCall(call) if matches!(call.function(), SpiceFunction::Scaled(_)) => 2,
        NativeOp::SumProductsDiv(terms) => usize::from(terms > 1),
        op if marshals_its_operands(op) || publishes_its_operand(op) => 0,
        _ => 1,
    }
}

/// The registers `instruction` reaches: its live and allocated registers, one
/// for each operand and result it keeps in memory, and `op`'s scratch ones.
fn instruction_required_register_count(instruction: &AllocatedInstruction, op: NativeOp) -> usize {
    let mut used = [false; LOGICAL_VALUE_REGISTER_COUNT];
    for (register, occupied) in used.iter_mut().enumerate() {
        *occupied = instruction.live_register_mask & (1_u32 << register) != 0;
    }
    if let ValueLocation::Register(register) = instruction.result {
        used[register] = true;
    }
    let mut taken = scratch_register_count(op);
    if !marshals_its_operands(op) && !instruction.only_publishes() {
        // The first operand is loaded where the result goes.
        for (index, operand) in instruction.operands.iter().enumerate().skip(1) {
            if matches!(operand, ValueLocation::Spill(_))
                && !instruction.operands[1..index].contains(operand)
            {
                taken += 1;
            }
        }
        if matches!(instruction.result, ValueLocation::Spill(_)) && !instruction.first_operand_ends
        {
            taken += 1;
        }
    }
    // Count the scratch registers even when a particular opcode does not use
    // them: on Win64, merely touching XMM6-XMM15 requires matching prologue
    // and unwind preservation.
    for _ in 0..taken {
        if let Some(free) = take_free_register(&mut used) {
            used[free] = true;
        }
    }
    used.iter()
        .rposition(|occupied| *occupied)
        .map_or(0, |last| last + 1)
}

fn take_free_register(used: &mut [bool; LOGICAL_VALUE_REGISTER_COUNT]) -> Option<usize> {
    used.iter().position(|occupied| !occupied)
}

pub(crate) fn dynamic_variable_inline_supported(len: usize, lower: i64) -> bool {
    let Ok(len_i64) = i64::try_from(len) else {
        return false;
    };
    let Some(upper) = lower
        .checked_add(len_i64)
        .and_then(|exclusive| exclusive.checked_sub(1))
    else {
        return false;
    };
    let supported = -INLINE_DYNAMIC_LOWER_ABS_LIMIT..=INLINE_DYNAMIC_LOWER_ABS_LIMIT;
    supported.contains(&lower) && supported.contains(&upper)
}

/// These helpers depend only on their operands and return a scalar, including
/// NaN/Inf for domain/range errors. None writes the context's runtime status.
/// Keep the list explicit so a new helper requires an independent effect audit.
fn op_is_pure_math_call(op: NativeOp) -> bool {
    use crate::jit::expr::BinaryMathOp;

    matches!(
        op,
        NativeOp::UnaryMath(
            UnaryMathOp::Exp
                | UnaryMathOp::Log
                | UnaryMathOp::Log10
                | UnaryMathOp::Sin
                | UnaryMathOp::Cos
                | UnaryMathOp::Tan
                | UnaryMathOp::Sinh
                | UnaryMathOp::Cosh
                | UnaryMathOp::Tanh
                | UnaryMathOp::Asinh
                | UnaryMathOp::Acosh
                | UnaryMathOp::Atanh | UnaryMathOp::ExpM1 | UnaryMathOp::Ln1p
                | UnaryMathOp::Limexp
                | UnaryMathOp::LimitedExp
                | UnaryMathOp::Asin
                | UnaryMathOp::Acos
                | UnaryMathOp::Atan
        ) | NativeOp::BinaryMath(
            BinaryMathOp::Pow | BinaryMathOp::Atan2 | BinaryMathOp::Hypot | BinaryMathOp::Mod
                | BinaryMathOp::RemainderQuotient
                | BinaryMathOp::ExpTail
        ) | NativeOp::ProductRatio
            | NativeOp::SumProductsDiv(_)
            // A SPICE function depends only on its operands. A checked one's
            // failure does too, so sharing it shares the failure.
            | NativeOp::SpiceCall(_)
    )
}

fn op_may_call(op: NativeOp) -> bool {
    matches!(
        op,
        NativeOp::AnalogTasksEnabled
            | NativeOp::AnalogTaskGuard
            | NativeOp::RecordAnalogCounter
            | NativeOp::AnalogFinish(_)
            | NativeOp::AnalogOutput { .. }
            | NativeOp::SystemCall { .. }
            | NativeOp::SystemOutput { .. }
            | NativeOp::BinaryMath(_)
            | NativeOp::LoadSimParamValue(_)
            | NativeOp::LoadSimParamPresent(_)
            | NativeOp::LoadEvaluationState(_)
            | NativeOp::LoadEvaluationStateDyn
            | NativeOp::ProductRatio
            | NativeOp::SumProductsDiv(_)
            | NativeOp::TangentProduct(_)
            | NativeOp::TangentCompare(_)
            | NativeOp::CheckedValue
            | NativeOp::CheckedTangent
            | NativeOp::DiscreteValue
            | NativeOp::LoadDiscreteVariableDyn { .. }
            | NativeOp::LoadPackedVariableDyn { .. }
            | NativeOp::CheckedArrayIndex { .. }
            | NativeOp::IntegerCast
            | NativeOp::IntegerBinary(_)
            | NativeOp::IntegerShiftConst(_, _)
            | NativeOp::IntegerBinaryConst(_, _)
            | NativeOp::TableLookup(_)
            | NativeOp::TableGrid { .. }
            | NativeOp::TableDerivativeApply(..)
            | NativeOp::LimiterPrevious(_)
            | NativeOp::LimiterStore(_)
            | NativeOp::LimitState(_)
            | NativeOp::LaplaceState(_)
            | NativeOp::LaplaceStateDerivative(_)
            | NativeOp::ZiState(_)
            | NativeOp::ZiStateDerivative(_)
            | NativeOp::TimerState(_)
            | NativeOp::TransitionState(_)
            | NativeOp::TransitionStateDerivative(_)
            | NativeOp::SlewState(_)
            | NativeOp::SlewStateDerivative(_)
            | NativeOp::AbsDelayState(_)
            | NativeOp::AbsDelayStateMax(_)
            | NativeOp::AbsDelayStateMixedDerivative(_)
            | NativeOp::AbsDelayStateDerivative(_)
            | NativeOp::AbsDelayStateMixedDerivativeMax(_)
            | NativeOp::AbsDelayStateDerivativeMax(_)
            | NativeOp::CrossState(_)
            | NativeOp::AboveState(_)
            | NativeOp::LastCrossingState(_)
            | NativeOp::DdtState(_)
            | NativeOp::IdtState(_)
            | NativeOp::IdtJacobian
            | NativeOp::IdtModState(_)
            | NativeOp::IdtDerivativeState(_)
            | NativeOp::DdtDerivativeState(_)
            | NativeOp::IdtModDerivativeState(_)
    ) || matches!(op, NativeOp::UnaryMath(op) if unary_math_uses_helper(op))
        || matches!(
            op,
            NativeOp::LoadVariableDyn { len, lower, .. }
                if !dynamic_variable_inline_supported(len, lower)
        )
        // Every SPICE function is a helper, or has one on its slow path.
        || matches!(op, NativeOp::SpiceCall(_))
}

fn op_reads_entry_args(op: NativeOp) -> bool {
    // A register helper takes only its operands; every other SPICE call
    // hands its helper the context, to mark a wide result.
    if let NativeOp::SpiceCall(call) = op {
        return !call.uses_register_helper();
    }
    !matches!(
        op,
        NativeOp::Const(_)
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
            | NativeOp::WhiteNoise
            | NativeOp::FlickerNoise
    )
}

fn op_preserves_context_pointer_cache(op: NativeOp) -> bool {
    match op {
        NativeOp::LoadVariableDyn { len, lower, .. } => {
            dynamic_variable_inline_supported(len, lower)
        }
        _ => matches!(
            op,
            NativeOp::Const(_)
                | NativeOp::LoadParam(_)
                | NativeOp::LoadParamGiven(_)
                | NativeOp::LoadPortConnected(_)
                | NativeOp::LoadVoltage { .. }
                | NativeOp::LoadTemperature
                | NativeOp::LoadThermalVoltage
                | NativeOp::LoadThermalVoltagePerKelvin
                | NativeOp::LoadTime
                | NativeOp::Analysis(_)
                | NativeOp::LoadMfactor
                | NativeOp::LoadCurrent(_)
                | NativeOp::LoadPriorCurrent(_)
                | NativeOp::LoadInternalVoltage(_)
                | NativeOp::LoadBranchUnknown(_)
                | NativeOp::LoadVariable(_)
                | NativeOp::LoadPreludeSlot(_)
                | NativeOp::StorePreludeSlot(_)
                | NativeOp::StoreVariable(_)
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
                | NativeOp::UnaryMath(UnaryMathOp::Floor | UnaryMathOp::Ceil)
                | NativeOp::WhiteNoise
                | NativeOp::FlickerNoise
        ),
    }
}

fn op_reads_context(op: NativeOp) -> bool {
    op_reads_entry_args(op)
}

fn op_reads_state(op: NativeOp) -> bool {
    matches!(
        op,
        NativeOp::LimiterPrevious(_)
            | NativeOp::LimiterStore(_)
            | NativeOp::LimitState(_)
            | NativeOp::LaplaceState(_)
            | NativeOp::LaplaceStateDerivative(_)
            | NativeOp::ZiState(_)
            | NativeOp::ZiStateDerivative(_)
            | NativeOp::TimerState(_)
            | NativeOp::TransitionState(_)
            | NativeOp::TransitionStateDerivative(_)
            | NativeOp::SlewState(_)
            | NativeOp::SlewStateDerivative(_)
            | NativeOp::AbsDelayState(_)
            | NativeOp::AbsDelayStateMax(_)
            | NativeOp::AbsDelayStateMixedDerivative(_)
            | NativeOp::AbsDelayStateDerivative(_)
            | NativeOp::AbsDelayStateMixedDerivativeMax(_)
            | NativeOp::AbsDelayStateDerivativeMax(_)
            | NativeOp::CrossState(_)
            | NativeOp::AboveState(_)
            | NativeOp::LastCrossingState(_)
            | NativeOp::DdtState(_)
            | NativeOp::IdtState(_)
            | NativeOp::IdtJacobian
            | NativeOp::IdtModState(_)
            | NativeOp::IdtDerivativeState(_)
            | NativeOp::DdtDerivativeState(_)
            | NativeOp::IdtModDerivativeState(_)
    )
}

fn op_writes_state(op: NativeOp) -> bool {
    matches!(
        op,
        NativeOp::StorePreludeSlot(_)
            | NativeOp::StoreVariable(_)
            | NativeOp::LimiterStore(_)
            | NativeOp::LimitState(_)
            | NativeOp::LaplaceState(_)
            | NativeOp::ZiState(_)
            | NativeOp::ZiStateDerivative(_)
            | NativeOp::TimerState(_)
            | NativeOp::TransitionState(_)
            | NativeOp::SlewState(_)
            | NativeOp::AbsDelayState(_)
            | NativeOp::AbsDelayStateMax(_)
            | NativeOp::AbsDelayStateMixedDerivative(_)
            | NativeOp::AbsDelayStateDerivative(_)
            | NativeOp::AbsDelayStateMixedDerivativeMax(_)
            | NativeOp::AbsDelayStateDerivativeMax(_)
            | NativeOp::CrossState(_)
            | NativeOp::AboveState(_)
            | NativeOp::DdtState(_)
            | NativeOp::IdtState(_)
            | NativeOp::IdtModState(_)
    )
}

fn op_may_fail(op: NativeOp) -> bool {
    matches!(
        op,
        NativeOp::AnalogTaskGuard
            | NativeOp::RecordAnalogCounter
            | NativeOp::AnalogFinish(_)
            | NativeOp::AnalogOutput { .. }
            | NativeOp::SystemCall { .. }
            | NativeOp::LoadParamGiven(_)
            | NativeOp::LoadSimParamValue(_)
            | NativeOp::LoadSimParamPresent(_)
            | NativeOp::LoadEvaluationState(_)
            | NativeOp::LoadEvaluationStateDyn
            | NativeOp::LoadPortConnected(_)
            | NativeOp::LoadCurrent(_)
            | NativeOp::LoadPriorCurrent(_)
            | NativeOp::LoadVariableDyn { .. }
            | NativeOp::LoadDiscreteVariableDyn { .. }
            | NativeOp::LoadPackedVariableDyn { .. }
            | NativeOp::TableLookup(_)
            | NativeOp::TableGrid { .. }
            | NativeOp::TableDerivativeApply(..)
            | NativeOp::LimiterPrevious(_)
            | NativeOp::LimiterStore(_)
            | NativeOp::LimitState(_)
            | NativeOp::LaplaceState(_)
            | NativeOp::LaplaceStateDerivative(_)
            | NativeOp::ZiState(_)
            | NativeOp::ZiStateDerivative(_)
            | NativeOp::TimerState(_)
            | NativeOp::TransitionState(_)
            | NativeOp::TransitionStateDerivative(_)
            | NativeOp::SlewState(_)
            | NativeOp::SlewStateDerivative(_)
            | NativeOp::AbsDelayState(_)
            | NativeOp::AbsDelayStateMax(_)
            | NativeOp::AbsDelayStateMixedDerivative(_)
            | NativeOp::AbsDelayStateDerivative(_)
            | NativeOp::AbsDelayStateMixedDerivativeMax(_)
            | NativeOp::AbsDelayStateDerivativeMax(_)
            | NativeOp::CrossState(_)
            | NativeOp::AboveState(_)
            | NativeOp::LastCrossingState(_)
            | NativeOp::DdtState(_)
            | NativeOp::IdtState(_)
            | NativeOp::IdtJacobian
            | NativeOp::IdtModState(_)
            | NativeOp::IdtDerivativeState(_)
            | NativeOp::DdtDerivativeState(_)
            | NativeOp::IdtModDerivativeState(_)
            | NativeOp::CheckedValue
            | NativeOp::CheckedTangent
            | NativeOp::DiscreteValue
            | NativeOp::CheckedArrayIndex { .. }
            | NativeOp::IntegerCast
            | NativeOp::IntegerBinary(_)
            | NativeOp::IntegerShiftConst(_, _)
            | NativeOp::IntegerBinaryConst(_, _)
    )
}

fn unary_math_uses_helper(op: UnaryMathOp) -> bool {
    !matches!(op, UnaryMathOp::Floor | UnaryMathOp::Ceil)
}

#[cfg(test)]
mod tests {
    use super::register_scan::assert_places_hold_their_values;
    use super::{
        AllocatedInstruction, AssignmentProgram, BlockId, BuilderTerminator, Edge, Effects,
        Instruction, MoveStep, Program, ProgramBuilder, RegisterAllocation, RegisterBank,
        Terminator, ValueId, ValueLocation, ValueType, instruction_required_register_count,
        plan_shared_outputs, scratch_register_count, sequence_parallel_move,
    };
    use crate::jit::expr::{NativeOp, NativeProgram, native_op_stack_effect};
    use std::collections::HashMap;

    /// The bank as a backend that preserves no floating-point register sees
    /// it: AArch64 and System V x64.
    const CALLER_SAVED_BANK: RegisterBank = RegisterBank::all_caller_saved(10);
    /// The same bank as Win64 sees it, where XMM6-XMM9 survive a helper call.
    const WIN64_BANK: RegisterBank = RegisterBank::with_callee_saved_from(10, 6);

    fn program(ops: Vec<NativeOp>, max_stack_depth: usize) -> NativeProgram {
        NativeProgram::from_ops_for_test(ops, max_stack_depth, Vec::new(), Vec::new())
    }

    fn single_block(
        instructions: Vec<Instruction>,
        result: ValueId,
        maximum_stack_depth: usize,
    ) -> Program {
        Program::single_block(instructions, result, maximum_stack_depth)
            .expect("hand-built single-block SSA")
    }

    #[test]
    fn lifts_postfix_values_to_explicit_topological_operands() {
        let lowered = Program::lower(&program(
            vec![
                NativeOp::Const(2.0),
                NativeOp::Const(3.0),
                NativeOp::Mul,
                NativeOp::Const(4.0),
                NativeOp::Add,
            ],
            2,
        ))
        .expect("valid SSA");

        assert_eq!(
            lowered.instructions()[2].operands(),
            &[ValueId(0), ValueId(1)]
        );
        assert_eq!(
            lowered.instructions()[4].operands(),
            &[ValueId(2), ValueId(3)]
        );
        assert_eq!(lowered.blocks().len(), 1);
        assert_eq!(
            lowered.blocks()[0].terminator(),
            &Terminator::Return(ValueId(4))
        );
        assert_eq!(lowered.maximum_stack_depth(), 2);
    }

    #[test]
    fn postfix_references_bind_existing_values_in_the_same_program() {
        use NativeOp::*;
        let lifted = Program::lower(&program(
            vec![Const(2.), SaveTop, Const(3.), SaveTop, Mul, Recall(2), Add],
            2,
        ))
        .unwrap();
        assert_eq!(lifted.instructions().len(), 4);
        assert_eq!(
            lifted.instructions()[3].operands(),
            &[ValueId(2), ValueId(0)]
        );
        for distance in [0, 2, usize::MAX] {
            assert!(
                Program::lower(&program(vec![Const(2.), SaveTop, Recall(distance), Add], 2,))
                    .is_err()
            );
        }
    }

    #[test]
    fn formal_effects_distinguish_pure_math_from_state_and_calls() {
        assert!(Effects::for_op(NativeOp::Mul).is_semantically_pure());
        assert!(
            Effects::for_op(NativeOp::UnaryMath(crate::jit::expr::UnaryMathOp::Exp)).may_call()
        );
        let state = Effects::for_op(NativeOp::IdtState(0));
        assert!(state.may_call());
        assert!(!state.is_semantically_pure());
        assert!(state.clobbers_context_pointer_cache());

        let laplace_derivative = Effects::for_op(NativeOp::LaplaceStateDerivative(0));
        assert!(laplace_derivative.contains(Effects::READ_STATE));
        assert!(!laplace_derivative.contains(Effects::WRITE_STATE));
        assert!(laplace_derivative.may_call());
        assert!(laplace_derivative.may_fail());

        let transition_derivative = Effects::for_op(NativeOp::TransitionStateDerivative(0));
        assert!(transition_derivative.contains(Effects::READ_STATE));
        assert!(!transition_derivative.contains(Effects::WRITE_STATE));
        assert!(transition_derivative.may_call());
        assert!(transition_derivative.may_fail());
    }

    #[test]
    fn ordered_calls_are_never_shared_or_treated_as_analog_history() {
        let effect = Effects::for_op(NativeOp::AnalogFinish(7));
        assert!(effect.writes_journal());
        assert!(!effect.writes_state());
        assert!(!effect.is_semantically_pure());
        assert!(!effect.permits_result_sharing());
        let lowered = Program::lower(&program(
            vec![
                NativeOp::Const(1.0),
                NativeOp::AnalogFinish(7),
                NativeOp::Const(1.0),
                NativeOp::AnalogFinish(7),
                NativeOp::Add,
            ],
            2,
        ))
        .expect("two ordered invocations at the same source site");
        assert_eq!(
            lowered
                .instructions()
                .iter()
                .filter(|i| i.op() == NativeOp::AnalogFinish(7))
                .count(),
            2
        );
        assert_eq!(plan_shared_outputs(&[lowered.clone(), lowered]).len(), 2);
    }

    #[test]
    fn rejects_stack_metadata_that_disagrees_with_explicit_ssa() {
        let invalid = program(vec![NativeOp::Const(1.0)], 2);
        let error = Program::lower(&invalid).expect_err("stale depth metadata must fail");
        assert!(error.to_string().contains("SSA observed stack depth 1"));
    }

    #[test]
    fn local_cse_shares_exact_pure_subexpressions_but_stops_at_effect_barriers() {
        let shared = Program::lower(&program(
            vec![
                NativeOp::LoadVariable(0),
                NativeOp::LoadVariable(1),
                NativeOp::Add,
                NativeOp::LoadVariable(0),
                NativeOp::LoadVariable(1),
                NativeOp::Add,
                NativeOp::Mul,
            ],
            3,
        ))
        .expect("pure CSE program");
        assert_eq!(shared.instructions().len(), 4);

        let barrier = Program::lower(&program(
            vec![
                NativeOp::LoadVariable(0),
                NativeOp::Const(1.0),
                NativeOp::LimiterStore(0),
                NativeOp::LoadVariable(0),
                NativeOp::Add,
            ],
            2,
        ))
        .expect("state barrier program");
        assert_eq!(barrier.instructions().len(), 5);
    }

    /// A block, its two arms and their join, all computing the same root.
    #[test]
    fn a_value_is_shared_where_its_first_computation_dominates() {
        let block = |index| BlockId::new(index).unwrap();
        let mut builder =
            ProgramBuilder::new(&[vec![], vec![], vec![], vec![ValueType::F64]]).unwrap();
        let push = |builder: &mut ProgramBuilder, op, operands: &[_]| {
            builder.push(op, operands, ValueType::F64).unwrap()
        };
        builder.begin_block(block(0)).unwrap();
        let input = push(&mut builder, NativeOp::LoadVariable(0), &[]);
        let root = push(&mut builder, NativeOp::Sqrt, &[input]);
        let zero = push(&mut builder, NativeOp::Const(0.0), &[]);
        let negative_zero = push(&mut builder, NativeOp::Const(-0.0), &[]);
        let sum = push(&mut builder, NativeOp::Add, &[zero, negative_zero]);
        push(&mut builder, NativeOp::StoreVariable(0), &[sum]);
        builder
            .end_block(BuilderTerminator::Branch {
                condition: root,
                then_target: block(1),
                then_arguments: Vec::new(),
                else_target: block(2),
                else_arguments: Vec::new(),
            })
            .unwrap();
        for arm in [1, 2] {
            builder.begin_block(block(arm)).unwrap();
            // The first is computed already, the second only in the other arm,
            // and the variable has been written since it was read.
            let again = push(&mut builder, NativeOp::Sqrt, &[input]);
            let quotient = push(&mut builder, NativeOp::Div, &[again, input]);
            let reread = push(&mut builder, NativeOp::LoadVariable(0), &[]);
            let value = push(&mut builder, NativeOp::Mul, &[quotient, reread]);
            builder
                .end_block(BuilderTerminator::Jump {
                    target: block(3),
                    arguments: vec![value],
                })
                .unwrap();
        }
        builder.begin_block(block(3)).unwrap();
        let joined = builder.parameter(block(3), 0).unwrap();
        let again = push(&mut builder, NativeOp::Sqrt, &[input]);
        let quotient = push(&mut builder, NativeOp::Div, &[again, input]);
        let repeated = push(&mut builder, NativeOp::Div, &[root, input]);
        let sum = push(&mut builder, NativeOp::Add, &[quotient, repeated]);
        let result = push(&mut builder, NativeOp::Add, &[joined, sum]);
        builder
            .end_block(BuilderTerminator::Return(result))
            .unwrap();

        let program = builder.finish(block(0), block(3)).unwrap();
        let shared = program.with_shared_values().unwrap();
        let ops = |index: usize| {
            let block = &shared.blocks()[index];
            shared.instructions()[block.instruction_start()..block.instruction_end()]
                .iter()
                .map(Instruction::op)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ops(0),
            [
                NativeOp::LoadVariable(0),
                NativeOp::Sqrt,
                NativeOp::Const(0.0),
                NativeOp::Const(-0.0),
                NativeOp::Add,
                NativeOp::StoreVariable(0),
            ]
        );
        for arm in [1, 2] {
            assert_eq!(
                ops(arm),
                [NativeOp::Div, NativeOp::LoadVariable(0), NativeOp::Mul]
            );
        }
        assert_eq!(ops(3), [NativeOp::Div, NativeOp::Add, NativeOp::Add]);
        let [quotient, sum, result] = &shared.instructions()[12..] else {
            panic!("three instructions in the join");
        };
        assert_eq!(quotient.operands()[0].index(), 1);
        assert_eq!(sum.operands(), [quotient.result(), quotient.result()]);
        assert_eq!(
            result.operands(),
            [shared.block_parameters[0].value(), sum.result()]
        );
        assert_eq!(shared.result(), result.result());
    }

    #[test]
    fn pure_math_calls_share_results_without_erasing_machine_call_effects() {
        use crate::jit::expr::{BinaryMathOp, UnaryMathOp};

        for op in [
            NativeOp::UnaryMath(UnaryMathOp::Exp),
            NativeOp::UnaryMath(UnaryMathOp::Log),
            NativeOp::UnaryMath(UnaryMathOp::Limexp),
            NativeOp::UnaryMath(UnaryMathOp::LimitedExp),
            NativeOp::UnaryMath(UnaryMathOp::Sin),
            NativeOp::BinaryMath(BinaryMathOp::Pow),
            NativeOp::BinaryMath(BinaryMathOp::Atan2),
            NativeOp::BinaryMath(BinaryMathOp::Hypot),
            NativeOp::BinaryMath(BinaryMathOp::Mod),
            NativeOp::ProductRatio,
            NativeOp::SumProductsDiv(2),
        ] {
            let arity = native_op_stack_effect(&op).0;
            let mut expression: Vec<_> = (0..arity).map(NativeOp::LoadVariable).collect();
            expression.push(op);
            let mut repeated = expression.clone();
            repeated.extend(expression);
            repeated.push(NativeOp::Mul);
            let lowered = Program::lower(&program(repeated, arity + 1)).unwrap();
            assert_eq!(lowered.instructions().len(), arity + 2, "{op:?}");
            let call = &lowered.instructions()[arity];
            assert_eq!(call.op(), op);
            assert!(call.effects.may_call(), "{op:?} still clobbers registers");
            assert!(call.effects.clobbers_context_pointer_cache());
            let groups = plan_shared_outputs(&[lowered.clone(), lowered]);
            assert_eq!(groups.len(), 1, "identical {op:?} outputs share");
        }
    }

    #[test]
    fn pure_math_sharing_stops_at_runtime_checks_and_state_publications() {
        use crate::jit::expr::UnaryMathOp;

        for barrier in [
            NativeOp::CheckedValue,
            NativeOp::IntegerCast,
            NativeOp::LoadParamGiven(0),
            NativeOp::TableLookup(0),
            NativeOp::LimiterStore(0),
            NativeOp::DdtState(0),
            NativeOp::AnalogTasksEnabled,
            NativeOp::AnalogTaskGuard,
            NativeOp::AnalogFinish(0),
        ] {
            let exp = NativeOp::UnaryMath(UnaryMathOp::Exp);
            let prefix = [NativeOp::LoadVariable(0), exp];
            let arity = native_op_stack_effect(&barrier).0;
            let mut ops = prefix.to_vec();
            ops.extend(vec![NativeOp::Const(1.0); arity]);
            ops.extend([barrier, NativeOp::Add]);
            ops.extend(prefix);
            ops.push(NativeOp::Add);
            let lowered = Program::lower(&program(ops, (arity + 1).max(2))).unwrap();
            assert_eq!(
                lowered
                    .instructions()
                    .iter()
                    .filter(|i| i.op() == exp)
                    .count(),
                2,
                "{barrier:?} must invalidate previously shared computations"
            );
            assert_eq!(
                lowered
                    .instructions()
                    .iter()
                    .filter(|i| i.op() == barrier)
                    .count(),
                1,
                "{barrier:?} must retain its runtime evaluation"
            );
        }
    }

    #[test]
    fn identical_if_else_arms_alias_exactly_and_dead_pure_conditions_disappear() {
        let pure = Program::lower(&program(
            vec![
                NativeOp::Const(1.0),
                NativeOp::LoadVariable(0),
                NativeOp::LoadVariable(0),
                NativeOp::IfElse,
            ],
            3,
        ))
        .expect("identical-arm conditional");
        assert_eq!(pure.instructions().len(), 1);
        assert_eq!(pure.instructions()[0].op(), NativeOp::LoadVariable(0));

        let failing_condition = Program::lower(&program(
            vec![
                NativeOp::LoadParamGiven(0),
                NativeOp::LoadVariable(0),
                NativeOp::LoadVariable(0),
                NativeOp::IfElse,
            ],
            3,
        ))
        .expect("effectful identical-arm conditional");
        assert_eq!(failing_condition.instructions().len(), 2);
        assert_eq!(
            failing_condition.instructions()[0].op(),
            NativeOp::LoadParamGiven(0)
        );
    }

    #[test]
    fn assignment_ssa_shares_across_outputs_and_keeps_publication_liveness() {
        let first = program(vec![NativeOp::LoadVariable(7), NativeOp::Square], 1);
        let second = program(
            vec![
                NativeOp::LoadVariable(7),
                NativeOp::Square,
                NativeOp::Const(1.0),
                NativeOp::Add,
            ],
            2,
        );
        let batch =
            AssignmentProgram::lower(&[(0, &first), (1, &second)]).expect("shared assignment SSA");
        assert_eq!(batch.program().instructions().len(), 4);
        assert_eq!(batch.outputs()[0].instruction_end(), 2);
        assert_eq!(batch.outputs()[1].instruction_end(), 4);

        let allocation = RegisterAllocation::build_for_assignments(&batch, CALLER_SAVED_BANK)
            .expect("batch allocation");
        assert_eq!(
            allocation.outputs()[0],
            allocation.instructions()[1].result(),
            "the first output must still occupy its assigned location at publication"
        );
    }

    #[test]
    fn equivalent_same_boundary_outputs_are_grouped_by_target_address() {
        let constant = program(vec![NativeOp::Const(2.0)], 1);
        let batch =
            AssignmentProgram::lower(&[(5000, &constant), (2, &constant), (300, &constant)])
                .expect("constant assignment batch");
        assert_eq!(batch.program().instructions().len(), 1);
        assert_eq!(
            batch
                .outputs()
                .iter()
                .map(|output| output.variable_index())
                .collect::<Vec<_>>(),
            [2, 300, 5000]
        );
    }

    #[test]
    fn shares_identical_effect_safe_jacobian_outputs() {
        let first = Program::lower(&program(
            vec![NativeOp::LoadVariable(0), NativeOp::MulConst(2.0)],
            1,
        ))
        .expect("first SSA program");
        let second = first.clone();
        let distinct = Program::lower(&program(vec![NativeOp::LoadVariable(1)], 1))
            .expect("distinct SSA program");

        let groups = plan_shared_outputs(&[first, second, distinct]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].representative(), 0);
        assert_eq!(groups[0].outputs(), &[0, 1]);
        assert_eq!(groups[1].representative(), 2);
        assert_eq!(groups[1].outputs(), &[2]);
    }

    #[test]
    fn small_and_repetitive_output_rows_need_no_graph_hashes() {
        for (width, unique) in [(32usize, 32usize), (128, 8), (1024, 1)] {
            let row: Vec<_> = (0..width)
                .map(|i| {
                    Program::lower(&program(vec![NativeOp::LoadVariable(i % unique)], 1)).unwrap()
                })
                .collect();
            let groups = super::group_outputs_by(&row, |_| panic!("unexpected graph hash"));
            assert_eq!(groups.len(), unique);
            for (i, group) in groups.iter().enumerate() {
                assert_eq!(group.representative(), i);
                assert_eq!(
                    group.outputs(),
                    (i..width).step_by(unique).collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn wide_output_groups_keep_first_occurrences_even_when_hashes_collide() {
        let row: Vec<_> = (0..256)
            .map(|i| Program::lower(&program(vec![NativeOp::LoadVariable(i % 32)], 1)).unwrap())
            .collect();
        let groups = plan_shared_outputs(&row);
        assert_eq!(groups, super::group_outputs_by(&row, |_| 0));
        assert_eq!(groups.len(), 32);
        for (i, group) in groups.iter().enumerate() {
            assert_eq!(group.representative(), i);
            assert_eq!(group.outputs(), (i..256).step_by(32).collect::<Vec<_>>());
        }
    }

    #[test]
    fn never_shares_context_calls_failures_or_state_writes() {
        for op in [
            NativeOp::LoadParamGiven(0),
            NativeOp::TableLookup(0),
            NativeOp::CheckedValue,
            NativeOp::LimitState(0),
        ] {
            let operand_count = native_op_stack_effect(&op).0;
            let mut ops = vec![NativeOp::Const(1.0); operand_count];
            ops.push(op);
            let first =
                Program::lower(&program(ops, operand_count.max(1))).expect("effectful SSA program");
            let groups = plan_shared_outputs(&[first.clone(), first]);
            assert_eq!(groups.len(), 2, "{op:?} must remain a sharing barrier");
        }
    }

    #[test]
    fn shared_outputs_require_bit_identical_math_operands() {
        use crate::jit::expr::{BinaryMathOp, UnaryMathOp};

        for suffix in [
            vec![],
            vec![NativeOp::UnaryMath(UnaryMathOp::Sin)],
            vec![
                NativeOp::Const(-1.0),
                NativeOp::BinaryMath(BinaryMathOp::Atan2),
            ],
        ] {
            let mut positive = vec![NativeOp::Const(0.0)];
            positive.extend(suffix.clone());
            let mut negative = vec![NativeOp::Const(-0.0)];
            negative.extend(suffix);
            let depth = if positive.len() == 3 { 2 } else { 1 };
            let programs = [
                Program::lower(&program(positive, depth)).unwrap(),
                Program::lower(&program(negative, depth)).unwrap(),
            ];
            assert_eq!(
                plan_shared_outputs(&programs).len(),
                2,
                "opposite signed zeros must remain distinct, including atan2's branch cut"
            );
        }
        let nan = Program::lower(&program(
            vec![NativeOp::Const(f64::from_bits(0x7ff8_0000_0000_0042))],
            1,
        ))
        .unwrap();
        assert_eq!(
            plan_shared_outputs(&[nan.clone(), nan]).len(),
            1,
            "bit-identical NaN operands share without changing their payload"
        );
    }

    #[test]
    fn liveness_allocation_reclaims_registers_at_last_use() {
        let lowered = Program::lower(&program(
            vec![
                NativeOp::Const(2.0),
                NativeOp::Const(3.0),
                NativeOp::Add,
                NativeOp::Const(4.0),
                NativeOp::Mul,
            ],
            2,
        ))
        .expect("valid SSA");
        let allocation =
            RegisterAllocation::build(&lowered, CALLER_SAVED_BANK).expect("register allocation");

        assert_eq!(allocation.used_register_count(), 2);
        assert_eq!(allocation.spill_slot_count(), 0);
        assert_eq!(
            allocation.instructions()[2].result(),
            allocation.instructions()[0].result(),
            "a binary result should reuse its dead left operand register"
        );
        assert_eq!(
            allocation.instructions()[4].result(),
            allocation.instructions()[2].result()
        );
    }

    #[test]
    fn liveness_allocation_preserves_shared_values_until_their_last_use() {
        let instructions = vec![
            Instruction {
                result: ValueId(0),
                value_type: ValueType::F64,
                op: NativeOp::LoadVariable(0),
                operands: Box::new([]),
                effects: Effects::for_op(NativeOp::LoadVariable(0)),
            },
            Instruction {
                result: ValueId(1),
                value_type: ValueType::F64,
                op: NativeOp::Square,
                operands: Box::new([ValueId(0)]),
                effects: Effects::for_op(NativeOp::Square),
            },
            Instruction {
                result: ValueId(2),
                value_type: ValueType::F64,
                op: NativeOp::Add,
                operands: Box::new([ValueId(0), ValueId(1)]),
                effects: Effects::for_op(NativeOp::Add),
            },
        ];
        let shared = single_block(instructions, ValueId(2), 2);
        let allocation =
            RegisterAllocation::build(&shared, CALLER_SAVED_BANK).expect("register allocation");

        assert_ne!(
            allocation.instructions()[0].result(),
            allocation.instructions()[1].result(),
            "the first value is still live when the square is evaluated"
        );
        assert_eq!(
            allocation.instructions()[2].operands(),
            &[
                allocation.instructions()[0].result(),
                allocation.instructions()[1].result(),
            ]
        );
    }

    /// `live` values defined before one `exp()` and folded in after it.
    ///
    /// This is the shape every compact model produces: bias-dependent terms
    /// computed up front, a transcendental in the middle, and the terms
    /// combined once it returns. The call's own operand is loaded last so that
    /// it is consumed before the call rather than living across it.
    fn program_with_values_live_across_a_call(live: usize) -> Program {
        let value = |index: usize| ValueId(u32::try_from(index).expect("test value index"));
        let mut instructions = Vec::new();
        for index in 0..=live {
            instructions.push(Instruction {
                result: value(index),
                value_type: ValueType::F64,
                op: NativeOp::LoadVariable(index),
                operands: Box::new([]),
                effects: Effects::for_op(NativeOp::LoadVariable(index)),
            });
        }
        let exp = NativeOp::UnaryMath(crate::jit::expr::UnaryMathOp::Exp);
        instructions.push(Instruction {
            result: value(live + 1),
            value_type: ValueType::F64,
            op: exp,
            operands: Box::new([value(live)]),
            effects: Effects::for_op(exp),
        });
        let mut accumulator = value(live + 1);
        for index in 0..live {
            let sum = value(live + 2 + index);
            instructions.push(Instruction {
                result: sum,
                value_type: ValueType::F64,
                op: NativeOp::Add,
                operands: Box::new([accumulator, value(index)]),
                effects: Effects::for_op(NativeOp::Add),
            });
            accumulator = sum;
        }

        single_block(instructions, accumulator, 2)
    }

    #[test]
    fn values_live_across_a_call_spill_when_the_bank_preserves_nothing() {
        let across_call = program_with_values_live_across_a_call(1);
        let allocation = RegisterAllocation::build(&across_call, CALLER_SAVED_BANK)
            .expect("register allocation");

        assert!(matches!(
            allocation.instructions()[0].result(),
            ValueLocation::Spill(_)
        ));
        assert_eq!(allocation.spill_slot_count(), 1);
    }

    #[test]
    fn values_live_across_a_call_take_a_preserved_register_when_the_bank_has_one() {
        let across_call = program_with_values_live_across_a_call(1);
        let allocation =
            RegisterAllocation::build(&across_call, WIN64_BANK).expect("register allocation");

        assert_eq!(
            allocation.instructions()[0].result(),
            ValueLocation::Register(6),
            "the first preserved register is where a value live across the call belongs"
        );
        assert_eq!(allocation.spill_slot_count(), 0);
        assert!(
            allocation.required_register_count() > 6,
            "reaching a preserved register has to oblige the prologue to save it"
        );
    }

    #[test]
    fn cross_call_values_spill_once_every_preserved_register_is_taken() {
        let across_call = program_with_values_live_across_a_call(5);
        let allocation =
            RegisterAllocation::build(&across_call, WIN64_BANK).expect("register allocation");

        let results: Vec<ValueLocation> = allocation.instructions()[..5]
            .iter()
            .map(AllocatedInstruction::result)
            .collect();
        assert_eq!(
            results,
            vec![
                ValueLocation::Register(6),
                ValueLocation::Register(7),
                ValueLocation::Register(8),
                ValueLocation::Register(9),
                ValueLocation::Spill(0),
            ],
            "four values fit the preserved registers and the fifth still has to spill"
        );
        assert_eq!(allocation.spill_slot_count(), 1);
    }

    #[test]
    fn a_bank_whose_preserved_registers_start_past_its_end_allocates_as_all_caller_saved() {
        // System V x64 arrives here: it preserves no XMM register at all, so
        // its first nonvolatile index sits past every allocatable one and the
        // allocation it gets has to stay exactly what it was.
        let system_v = RegisterBank::with_callee_saved_from(10, 16);
        assert_eq!(system_v, RegisterBank::all_caller_saved(10));

        let across_call = program_with_values_live_across_a_call(3);
        assert_eq!(
            RegisterAllocation::build(&across_call, system_v).expect("System V allocation"),
            RegisterAllocation::build(&across_call, CALLER_SAVED_BANK)
                .expect("caller-saved allocation"),
        );
    }

    #[test]
    fn legalization_reserves_a_register_result_before_loading_spilled_operands() {
        let instruction = AllocatedInstruction {
            loads: Box::new([]),
            operands: Box::new([ValueLocation::Register(0), ValueLocation::Spill(0)]),
            result: ValueLocation::Register(1),
            home: None,
            live_register_mask: 1,
            first_operand_ends: false,
            only_publishes: false,
        };

        assert_eq!(
            instruction_required_register_count(&instruction, NativeOp::Add),
            4,
            "register 1 is the future result, register 2 materializes the spill, and register 3 remains available for opcode legalization"
        );
    }

    #[test]
    fn extended_range_arithmetic_counts_both_its_scratch_registers() {
        use crate::jit::spice::{ScaledOp, SpiceCall};
        // Its operands in registers 0 and 1 and the result over the first;
        // registers 2-8 hold values live across it, so its two scratch
        // registers are 9 and 10, and a Win64 prologue must preserve both.
        let instruction = AllocatedInstruction {
            loads: Box::new([]),
            operands: Box::new([ValueLocation::Register(0), ValueLocation::Register(1)]),
            result: ValueLocation::Register(0),
            home: None,
            live_register_mask: 0b1_1111_1111,
            first_operand_ends: true,
            only_publishes: false,
        };
        for op in ScaledOp::ALL {
            let scaled = NativeOp::SpiceCall(SpiceCall::scaled(op));
            assert_eq!(scratch_register_count(scaled), 2, "{op:?}");
            assert_eq!(
                instruction_required_register_count(&instruction, scaled),
                11,
                "{op:?} writes registers 9 and 10 above its operands"
            );
        }
        assert_eq!(scratch_register_count(NativeOp::Add), 1);
        assert_eq!(
            instruction_required_register_count(&instruction, NativeOp::Add),
            10
        );
    }

    // ---------------------------------------------------------------- blocks

    fn register(index: usize) -> ValueLocation {
        ValueLocation::Register(index)
    }

    fn moves(pairs: &[(ValueLocation, ValueLocation)]) -> Vec<MoveStep> {
        sequence_parallel_move(pairs).expect("sequenced parallel move")
    }

    /// Replay a move plan against a model of the machine's locations and
    /// report where each destination ends up.
    fn replay(plan: &[MoveStep], initial: &[(ValueLocation, u32)]) -> HashMap<ValueLocation, u32> {
        let mut state: HashMap<ValueLocation, u32> = initial.iter().copied().collect();
        let mut scratch = None;
        for step in plan {
            match *step {
                MoveStep::Move { from, to } => {
                    let value = state
                        .get(&from)
                        .copied()
                        .expect("move reads a live location");
                    state.insert(to, value);
                }
                MoveStep::SaveToScratch { from } => {
                    assert!(scratch.is_none(), "only one value may occupy the scratch");
                    scratch = state.get(&from).copied();
                    assert!(scratch.is_some(), "scratch save reads a live location");
                }
                MoveStep::RestoreFromScratch { to } => {
                    let value = scratch.take().expect("scratch restore follows a save");
                    state.insert(to, value);
                }
            }
        }
        state
    }

    #[test]
    fn parallel_move_orders_chains_and_needs_no_scratch() {
        // r1 <- r0 and r2 <- r1 must run in the order that preserves r1.
        let plan = moves(&[(register(0), register(1)), (register(1), register(2))]);
        assert_eq!(
            plan,
            vec![
                MoveStep::Move {
                    from: register(1),
                    to: register(2)
                },
                MoveStep::Move {
                    from: register(0),
                    to: register(1)
                },
            ]
        );
        let final_state = replay(&plan, &[(register(0), 10), (register(1), 11)]);
        assert_eq!(final_state[&register(1)], 10);
        assert_eq!(final_state[&register(2)], 11);
    }

    #[test]
    fn parallel_move_breaks_a_swap_through_the_scratch_slot() {
        let plan = moves(&[(register(0), register(1)), (register(1), register(0))]);
        assert!(
            plan.iter()
                .any(|step| matches!(step, MoveStep::SaveToScratch { .. })),
            "a two-cycle cannot be realized by sequential moves alone"
        );
        let final_state = replay(&plan, &[(register(0), 10), (register(1), 11)]);
        assert_eq!(final_state[&register(0)], 11);
        assert_eq!(final_state[&register(1)], 10);
    }

    #[test]
    fn parallel_move_rotates_a_three_cycle_and_mixed_locations() {
        let cycle = [
            (register(0), register(1)),
            (register(1), ValueLocation::Spill(0)),
            (ValueLocation::Spill(0), register(0)),
        ];
        let plan = moves(&cycle);
        let final_state = replay(
            &plan,
            &[
                (register(0), 10),
                (register(1), 11),
                (ValueLocation::Spill(0), 12),
            ],
        );
        assert_eq!(final_state[&register(1)], 10);
        assert_eq!(final_state[&ValueLocation::Spill(0)], 11);
        assert_eq!(final_state[&register(0)], 12);
    }

    #[test]
    fn parallel_move_fans_one_source_out_and_drops_identities() {
        let plan = moves(&[
            (register(0), register(1)),
            (register(0), register(2)),
            (register(3), register(3)),
        ]);
        assert_eq!(plan.len(), 2, "a location moved onto itself emits nothing");
        let final_state = replay(&plan, &[(register(0), 7), (register(3), 9)]);
        assert_eq!(final_state[&register(1)], 7);
        assert_eq!(final_state[&register(2)], 7);
    }

    #[test]
    fn parallel_move_rejects_two_parameters_bound_to_one_location() {
        let error =
            sequence_parallel_move(&[(register(0), register(2)), (register(1), register(2))])
                .expect_err("aliased destinations are not a parallel move");
        assert!(error.to_string().contains("two block parameters"));
    }

    /// `variable(0) ? load_dyn : constant`, whose taken arm owns the failing
    /// dynamic load.
    fn conditional_with_a_failing_arm() -> Program {
        Program::lower(&program(
            vec![
                NativeOp::LoadVariable(0),
                NativeOp::LoadVariable(1),
                NativeOp::LoadVariableDyn {
                    base: 4,
                    len: 2,
                    lower: 0,
                },
                NativeOp::Const(0.0),
                NativeOp::IfElse,
            ],
            3,
        ))
        .expect("valid SSA")
    }

    #[test]
    fn conditional_splitting_sinks_an_arm_only_operand_into_its_block() {
        let flat = conditional_with_a_failing_arm();
        assert!(flat.is_single_block());
        let split = flat
            .with_branching_conditionals()
            .expect("split conditional");

        assert_eq!(split.blocks().len(), 4, "branch, then, else, join");
        assert_eq!(split.instructions().len(), flat.instructions().len() - 1);
        assert_eq!(split.block_parameter_count(), 1);

        let then_block = &split.blocks()[1];
        let sunk =
            &split.instructions()[then_block.instruction_start()..then_block.instruction_end()];
        assert_eq!(
            sunk.len(),
            2,
            "the dynamic load and the index it alone consumes both sink"
        );
        assert!(matches!(sunk[0].op(), NativeOp::LoadVariable(1)));
        assert!(matches!(sunk[1].op(), NativeOp::LoadVariableDyn { .. }));
        assert!(
            sunk[1].effects().may_fail(),
            "the point of the branch form is that this runs only when taken"
        );

        let else_block = &split.blocks()[2];
        assert_eq!(
            else_block.instruction_end() - else_block.instruction_start(),
            1,
            "the constant arm keeps its own constant"
        );
        assert!(matches!(
            split.blocks()[0].terminator(),
            Terminator::Branch { .. }
        ));
        assert!(matches!(
            split.blocks()[3].terminator(),
            Terminator::Return(_)
        ));
    }

    #[test]
    fn conditional_splitting_keeps_a_shared_operand_unconditional() {
        // The dynamic load feeds both the arm and the final sum, so it escapes
        // the arm and must stay in the entry block.
        let flat = Program::lower(&program(
            vec![
                NativeOp::LoadVariable(0),
                NativeOp::LoadVariable(1),
                NativeOp::Square,
                NativeOp::Const(0.0),
                NativeOp::IfElse,
                NativeOp::LoadVariable(1),
                NativeOp::Square,
                NativeOp::Add,
            ],
            3,
        ))
        .expect("valid SSA");
        let split = flat
            .with_branching_conditionals()
            .expect("split conditional");
        let entry = &split.blocks()[0];
        assert!(
            split.instructions()[entry.instruction_start()..entry.instruction_end()]
                .iter()
                .any(|instruction| matches!(instruction.op(), NativeOp::Square)),
            "a value read on both paths stays unconditional"
        );
        assert_eq!(
            split.blocks()[1].instruction_end() - split.blocks()[1].instruction_start(),
            0,
            "the taken arm owns nothing of its own"
        );
    }

    #[test]
    fn conditional_splitting_never_sinks_a_state_write_under_a_mutable_guard() {
        let flat = Program::lower(&program(
            vec![
                NativeOp::LoadVariable(0),
                NativeOp::LoadVariable(1),
                NativeOp::DdtState(0),
                NativeOp::Const(0.0),
                NativeOp::IfElse,
            ],
            3,
        ))
        .expect("valid SSA");
        let split = flat
            .with_branching_conditionals()
            .expect("split conditional");
        let entry = &split.blocks()[0];
        assert!(
            split.instructions()[entry.instruction_start()..entry.instruction_end()]
                .iter()
                .any(|instruction| instruction.effects().writes_state()),
            "analog state must advance whichever arm the condition selects"
        );
    }

    #[test]
    fn merging_constants_under_a_mutable_selector_is_not_a_fixed_guard() {
        let mut split = Program::lower(&program(
            vec![
                NativeOp::LoadParam(0),
                NativeOp::Const(1.0),
                NativeOp::Const(0.0),
                NativeOp::IfElse,
                NativeOp::LoadVariable(1),
                NativeOp::DdtState(0),
                NativeOp::Const(0.0),
                NativeOp::IfElse,
            ],
            3,
        ))
        .unwrap()
        .with_branching_conditionals()
        .unwrap();
        split.instructions[0].op = NativeOp::LoadVariable(0);
        split.instructions[0].effects = Effects::for_op(NativeOp::LoadVariable(0));
        assert!(
            split
                .validate()
                .unwrap_err()
                .to_string()
                .contains("writes state")
        );
    }

    #[test]
    fn integration_guards_reject_analysis_phase_and_step_queries() {
        for id in [4, 5, 7, 8, 9] {
            let flat = Program::lower(&program(vec![NativeOp::Analysis(id)], 1)).unwrap();
            assert!(
                !flat.fixed_guard(flat.result(), |_| None),
                "analysis query {id}"
            );
        }
    }

    #[test]
    fn all_enclosing_guards_must_be_fixed_to_skip_an_integration_write() {
        let flat = Program::lower(&program(
            vec![
                NativeOp::LoadParam(0),
                NativeOp::LoadParam(1),
                NativeOp::LoadVariable(1),
                NativeOp::DdtState(0),
                NativeOp::Const(0.0),
                NativeOp::IfElse,
                NativeOp::Const(0.0),
                NativeOp::IfElse,
            ],
            4,
        ))
        .unwrap();
        let mut split = flat.with_branching_conditionals().unwrap();
        let entry = &split.blocks()[0];
        assert!(
            !split.instructions()[entry.instruction_start()..entry.instruction_end()]
                .iter()
                .any(|instruction| instruction.effects().writes_state())
        );
        split.instructions[0].op = NativeOp::LoadVariable(0);
        split.instructions[0].effects = Effects::for_op(NativeOp::LoadVariable(0));
        assert!(
            split
                .validate()
                .unwrap_err()
                .to_string()
                .contains("writes state")
        );
    }

    #[test]
    fn verifier_rejects_a_state_write_on_a_conditional_block() {
        let flat = conditional_with_a_failing_arm();
        let mut split = flat
            .with_branching_conditionals()
            .expect("split conditional");
        let sunk = split.blocks()[1].instruction_start();
        split.instructions[sunk].op = NativeOp::DdtState(0);
        split.instructions[sunk].effects = Effects::for_op(NativeOp::DdtState(0));
        let error = split
            .validate()
            .expect_err("a conditional state write must not verify");
        assert!(error.to_string().contains("writes state"));
    }

    #[test]
    fn verifier_rejects_unstructured_back_edges_unreachable_blocks_and_edge_arity() {
        let split = conditional_with_a_failing_arm()
            .with_branching_conditionals()
            .expect("split conditional");

        // The *second* arm of a diamond jumping back to the block that
        // branched into it is a back edge to a block that dominates it, so it
        // closes a natural loop — but the first arm then sits inside that
        // loop's layout range without belonging to it, which is the shape the
        // contiguity rule exists to refuse. (The first arm jumping back would
        // be an ordinary `while`, and is admitted.)
        let mut back_edge = split.clone();
        back_edge.blocks[2].terminator = Terminator::Jump(Edge::new(BlockId(0), Vec::new()));
        assert!(
            back_edge
                .validate()
                .expect_err("a loop that is not laid out contiguously is refused")
                .to_string()
                .contains("not laid out contiguously")
        );

        let mut arity = split.clone();
        arity.blocks[1].terminator = Terminator::Jump(Edge::new(BlockId(3), Vec::new()));
        assert!(
            arity
                .validate()
                .expect_err("an edge must bind every parameter")
                .to_string()
                .contains("argument(s) to 1 parameter(s)")
        );

        let mut unreachable = split.clone();
        let Terminator::Branch {
            condition,
            else_edge,
            ..
        } = unreachable.blocks[0].terminator.clone()
        else {
            panic!("entry block branches");
        };
        unreachable.blocks[0].terminator = Terminator::Branch {
            condition,
            then_edge: else_edge.clone(),
            else_edge,
        };
        assert!(
            unreachable
                .validate()
                .expect_err("a block nothing reaches is dead code")
                .to_string()
                .contains("unreachable")
        );
    }

    /// A value carried into a loop through an empty block keeps its location.
    ///
    /// The scan asks where a value was defined so that it can hold one that
    /// enters a loop already defined across the whole loop. A block parameter
    /// is bound at its earliest predecessor's terminator, and an empty block
    /// between that terminator and the loop header leaves the two at the same
    /// instruction boundary — so the question has to be asked about blocks. If
    /// it is asked about boundaries the parameter reads as loop-local, its
    /// interval ends at its last read, and the reader inherits the location the
    /// next iteration still needs.
    #[test]
    fn a_value_carried_into_a_loop_through_an_empty_block_keeps_its_location() {
        let program =
            Program::empty_block_loop_fixture_for_test(3.0).expect("build the empty-block loop");
        // Every bank a backend gives this allocator: ones that preserve none
        // of their registers, and one that preserves some. The defect is in
        // the liveness rather than in any bank.
        for bank in [
            CALLER_SAVED_BANK,
            WIN64_BANK,
            RegisterBank::all_caller_saved(15),
        ] {
            let allocation = RegisterAllocation::build(&program, bank).expect("allocate the loop");
            assert_places_hold_their_values(&program, bank, &allocation, &[]);
        }
    }

    #[test]
    fn a_block_parameter_takes_the_register_an_argument_is_in_already() {
        let split = conditional_with_a_failing_arm()
            .with_branching_conditionals()
            .expect("split conditional");
        let allocation =
            RegisterAllocation::build(&split, CALLER_SAVED_BANK).expect("register allocation");
        assert_places_hold_their_values(&split, CALLER_SAVED_BANK, &allocation, &[]);
        for (block, edge) in [(BlockId(0), 0), (BlockId(0), 1), (BlockId(1), 0)] {
            assert!(
                allocation
                    .edge_moves(block, edge)
                    .expect("edge move plan")
                    .is_empty(),
                "edge {edge} of {block:?} has nothing to move"
            );
        }
    }

    #[test]
    fn single_block_allocation_is_unchanged_by_the_block_model() {
        // Every quantity the emitters read is derived from a position axis
        // that collapses to the old instruction indices when there is one
        // block, so a one-block program allocates exactly as it always did.
        let across_call = program_with_values_live_across_a_call(3);
        let allocation =
            RegisterAllocation::build(&across_call, WIN64_BANK).expect("register allocation");
        assert_eq!(
            allocation.instructions().len(),
            across_call.instructions().len()
        );
        assert_eq!(allocation.edge_moves.len(), 1);
        assert!(allocation.edge_moves[0].is_empty());
    }

    #[test]
    fn a_natural_loop_validates_and_reports_its_layout_range() {
        let program = Program::loop_fixture_for_test(20.0, 3.0).expect("validated loop program");
        let loops = program.loop_ranges().expect("loop ranges");
        assert_eq!(loops.len(), 1);
        assert_eq!(loops[0].header(), BlockId::new(1).expect("header"));
        assert_eq!(loops[0].latch(), BlockId::new(2).expect("latch"));
    }

    #[test]
    fn guarded_loop_rejects_an_extra_exit_from_the_body() {
        let mut program = Program::loop_fixture_for_test(20.0, 3.0).unwrap();
        let Terminator::Branch {
            condition,
            else_edge,
            ..
        } = program.blocks[1].terminator.clone()
        else {
            panic!("guard")
        };
        let Terminator::Jump(back) = program.blocks[2].terminator.clone() else {
            panic!("latch")
        };
        program.blocks[2].terminator = Terminator::Branch {
            condition,
            then_edge: back,
            else_edge,
        };
        assert!(
            program
                .validate()
                .unwrap_err()
                .to_string()
                .contains("single exit test")
        );
    }

    #[test]
    fn a_loop_back_edge_is_where_the_allocator_reserves_the_cycle_scratch() {
        let program = Program::loop_fixture_for_test(20.0, 3.0).expect("validated loop program");
        let allocation =
            RegisterAllocation::build(&program, CALLER_SAVED_BANK).expect("allocated loop");
        let latch = BlockId::new(2).expect("latch");
        let moves = allocation.edge_moves(latch, 0).expect("back-edge plan");
        let scratch = allocation.spill_slot_count();
        assert!(scratch > 0, "the cycle reserves one spill slot");
        assert!(
            moves
                .iter()
                .any(|step| step.to() == ValueLocation::Spill(scratch - 1))
                && moves
                    .iter()
                    .any(|step| step.from() == ValueLocation::Spill(scratch - 1)),
            "the back edge stages one value through the reserved slot: {moves:?}"
        );
    }

    #[test]
    fn a_value_read_inside_a_loop_keeps_its_location_across_the_whole_loop() {
        // `k` is defined before the loop and last read in the middle of the
        // body. What the body defines after that read must not take its slot,
        // or the next iteration reads that instead.
        let program = Program::loop_fixture_for_test(20.0, 3.0).expect("validated loop program");
        let allocation =
            RegisterAllocation::build(&program, CALLER_SAVED_BANK).expect("allocated loop");
        assert_places_hold_their_values(&program, CALLER_SAVED_BANK, &allocation, &[]);
    }

    #[test]
    fn an_irreducible_back_edge_is_refused_by_name() {
        // Two entries into one cycle: block 1 and block 2 each branch into the
        // other, and neither dominates the other.
        let mut builder = ProgramBuilder::new(&[Vec::new(), Vec::new(), Vec::new(), Vec::new()])
            .expect("builder");
        let entry = BlockId::new(0).expect("entry");
        let left = BlockId::new(1).expect("left");
        let right = BlockId::new(2).expect("right");
        let exit = BlockId::new(3).expect("exit");
        builder.begin_block(entry).expect("open entry");
        let condition = builder
            .push(NativeOp::Const(1.0), &[], ValueType::F64)
            .expect("condition");
        builder
            .end_block(BuilderTerminator::Branch {
                condition,
                then_target: left,
                then_arguments: Vec::new(),
                else_target: right,
                else_arguments: Vec::new(),
            })
            .expect("close entry");
        builder.begin_block(left).expect("open left");
        builder
            .end_block(BuilderTerminator::Jump {
                target: right,
                arguments: Vec::new(),
            })
            .expect("close left");
        builder.begin_block(right).expect("open right");
        builder
            .end_block(BuilderTerminator::Branch {
                condition,
                then_target: left,
                then_arguments: Vec::new(),
                else_target: exit,
                else_arguments: Vec::new(),
            })
            .expect("close right");
        builder.begin_block(exit).expect("open exit");
        builder
            .end_block(BuilderTerminator::Return(condition))
            .expect("close exit");
        let error = builder
            .finish(entry, exit)
            .expect_err("an irreducible graph is not admitted");
        assert!(
            error.to_string().contains("irreducible"),
            "unexpected refusal: {error}"
        );
    }

    #[test]
    fn a_state_write_inside_a_loop_is_refused_by_name() {
        let mut builder = ProgramBuilder::new(&[Vec::new(), Vec::new(), Vec::new(), Vec::new()])
            .expect("builder");
        let entry = BlockId::new(0).expect("entry");
        let header = BlockId::new(1).expect("header");
        let body = BlockId::new(2).expect("body");
        let exit = BlockId::new(3).expect("exit");
        builder.begin_block(entry).expect("open entry");
        let one = builder
            .push(NativeOp::Const(1.0), &[], ValueType::F64)
            .expect("constant");
        builder
            .end_block(BuilderTerminator::Jump {
                target: header,
                arguments: Vec::new(),
            })
            .expect("close entry");
        builder.begin_block(header).expect("open header");
        builder
            .end_block(BuilderTerminator::Branch {
                condition: one,
                then_target: body,
                then_arguments: Vec::new(),
                else_target: exit,
                else_arguments: Vec::new(),
            })
            .expect("close header");
        builder.begin_block(body).expect("open body");
        builder
            .push(NativeOp::DdtState(0), &[one], ValueType::F64)
            .expect("ddt inside the loop");
        builder
            .end_block(BuilderTerminator::Jump {
                target: header,
                arguments: Vec::new(),
            })
            .expect("close body");
        builder.begin_block(exit).expect("open exit");
        builder
            .end_block(BuilderTerminator::Return(one))
            .expect("close exit");
        let error = builder
            .finish(entry, exit)
            .expect_err("an analog operator's record cannot advance once per iteration");
        assert!(
            error.to_string().contains("once per iteration"),
            "unexpected refusal: {error}"
        );
    }

    #[test]
    fn an_edge_move_plan_that_needs_the_scratch_realizes_it_as_the_reserved_spill_slot() {
        let cycle =
            sequence_parallel_move(&[(register(0), register(1)), (register(1), register(0))])
                .expect("sequenced swap");
        assert!(super::needs_scratch(&cycle));
        let moves = super::realize_edge_moves(&cycle, Some(7)).expect("realized swap");
        assert_eq!(
            moves
                .iter()
                .map(|step| (step.from(), step.to()))
                .collect::<Vec<_>>(),
            vec![
                (register(0), ValueLocation::Spill(7)),
                (register(1), register(0)),
                (ValueLocation::Spill(7), register(1)),
            ],
        );
    }

    #[test]
    fn realizing_a_cycle_without_a_reserved_slot_is_refused_by_name() {
        let cycle =
            sequence_parallel_move(&[(register(0), register(1)), (register(1), register(0))])
                .expect("sequenced swap");
        let error = super::realize_edge_moves(&cycle, None)
            .expect_err("a cycle cannot be realized without the reserved slot");
        assert!(error.to_string().contains("no scratch slot was reserved"));
    }
}
