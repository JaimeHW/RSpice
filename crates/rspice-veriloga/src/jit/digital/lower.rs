//! Lowering one digital CFG function to the LIR.
//!
//! The whole of the compiled path's semantics lives here. Every instruction
//! becomes either inline LIR — for a four-state value of at most 64 bits whose
//! operation this file can state exactly over the two planes — or a call to a
//! helper that performs the instruction through the same shared code the
//! interpreter runs (`digital_eval::operands`, `digital_value`). Nothing is
//! approximated: an inline path that cannot be exact for some operand guards
//! itself and takes the helper for it.
//!
//! What a block entry costs is the interpreter's step: every place the
//! interpreter's block loop counts one — a block, a function's entry, the
//! continuation after a function returns, a resumed analog read — begins with
//! [`Op::Poll`], and nothing else does.

mod queries;

use std::any::Any;
use std::collections::HashMap;

use crate::canonical_ir::cfg::{
    CfgFunction, CfgTerminator, CfgValueKind, DigitalDisableTarget, DigitalWait,
};
use crate::canonical_ir::digital::{
    CanonicalDigitalPlan, DigitalSensitivityTerm, DigitalSignalKind, DigitalWriteSelect,
};
use crate::canonical_ir::digital_eval::analog_samples::AnalogReadPlan;
use crate::canonical_ir::digital_eval::operands::{self, DigitalOperands};
use crate::canonical_ir::digital_eval::{
    DigitalEvalError, DigitalScalar, DigitalTaskControl, MAX_CALL_DEPTH, read_signal,
};
use crate::canonical_ir::digital_progress::{DigitalProgress, blocks_without_progress};
use crate::canonical_ir::digital_value::{
    self, ArithmeticOp, BitwiseOp, DigitalCaseMatch, FourStateValue, LogicalOp, RealArithmeticOp,
    RealCompareOp, RelationalOp, ShiftOp,
};
use crate::canonical_ir::ids::{BlockId, ValueId};
use crate::four_state::FourStateBit;

use super::helpers::{Action, Helper, Node, entry_of, status};
use super::lir::{
    self, BinOp, Block, CmpOp, FloatCmp, FloatOp, Half, Label, Op, Reg, ShiftOp as LirShift,
    Terminator,
};
use super::reads::Reads;
use super::runtime::{CopyLoop, Kernel, KernelContext, Layout, NO_FLAG, Pending, Slot, slot_for};

use Reg::{T0, T1, T2, T3, T4, T5};

/// One compiled function before it has code.
pub(crate) struct LoweredKernel {
    pub(crate) lir: lir::Function,
    pub(crate) kernel: Kernel,
    /// The functions of the event expressions this one evaluates, lowered
    /// too. Their kernels are numbered after every process and routine.
    pub(crate) nested: Vec<LoweredKernel>,
}

/// Lower `function`.
pub(crate) fn lower(plan: &CanonicalDigitalPlan, function: &CfgFunction) -> LoweredKernel {
    let mut lowering = Lowering::new(plan, function);
    lowering.run();
    lowering.finish()
}

/// An exact `assign dst = src` loop, including the directional copies at
/// module boundaries. The empty back edge carries no state across the wait.
fn copy_loop(plan: &CanonicalDigitalPlan, function: &CfgFunction) -> Option<CopyLoop> {
    use crate::canonical_ir::cfg::CfgValueType;
    let [entry, back] = function.blocks.as_slice() else {
        return None;
    };
    let [read, write] = function.values.as_slice() else {
        return None;
    };
    let CfgValueKind::DigitalSignalRead { signal } = read.kind else {
        return None;
    };
    let CfgValueKind::DigitalDriverWrite {
        driver,
        ref target,
        value,
        enable: None,
    } = write.kind
    else {
        return None;
    };
    let CfgTerminator::Wait {
        wait: DigitalWait::Event(terms),
        resume,
        resume_args,
    } = &entry.terminator
    else {
        return None;
    };
    let [load, store] = entry.instructions.as_slice() else {
        return None;
    };
    let src = plan.signal(signal)?;
    let dst = plan.signal(target.signal)?;
    (entry.id == function.entry
        && entry.id != back.id
        && entry.params.is_empty()
        && load.result == read.id
        && store.result == write.id
        && value == read.id
        && read.value_type == (CfgValueType::FourState { width: src.width })
        && write.value_type == CfgValueType::Effect
        && src.kind == DigitalSignalKind::FourState
        && dst.kind == DigitalSignalKind::FourState
        && src.width == dst.width
        && src.width != 0
        && target.signal == driver.signal
        && target.select == DigitalWriteSelect::Whole
        && target.select.checked_width(dst.declared_range()) == Some(src.width)
        && terms.as_slice() == [DigitalSensitivityTerm::whole(signal, None)]
        && *resume == back.id
        && resume_args.is_empty()
        && back.params.is_empty()
        && back.instructions.is_empty()
        && matches!(&back.terminator, CfgTerminator::Jump {target, args} if *target == entry.id && args.is_empty()))
        .then_some(CopyLoop { source: signal, driver, resume: back.id })
}

struct Lowering<'p> {
    plan: &'p CanonicalDigitalPlan,
    function: &'p CfgFunction,
    layout: Layout,
    descriptors: Vec<Box<dyn Any + Send + Sync>>,
    nested: Vec<LoweredKernel>,
    blocks: Vec<Option<Block>>,
    entries: Vec<Label>,
    current: Option<(Label, Vec<Op>)>,
    /// The label of each CFG block's entry.
    block_labels: Vec<Label>,
    /// Cells past the values', for edges that move values past each other.
    scratch_cells: u32,
    /// Where each read can find its value undefined.
    reads: Reads,
    /// The blocks that report a value read undefined, by value, still to
    /// be filled.
    fails: Vec<(ValueId, Label)>,
}

impl<'p> Lowering<'p> {
    fn new(plan: &'p CanonicalDigitalPlan, function: &'p CfgFunction) -> Self {
        let mut wide = Vec::new();
        let slots = function
            .values
            .iter()
            .map(|value| match value.kind {
                CfgValueKind::FourStateConstant(_)
                | CfgValueKind::IntegerConstant(_)
                | CfgValueKind::RealConstant(_) => Slot::Constant,
                _ => slot_for(value.value_type, &mut wide),
            })
            .collect();
        let needs_analog_plan = function
            .values
            .iter()
            .any(|value| matches!(value.kind, CfgValueKind::DigitalAnalogVariable { .. }));
        let analog_captures = if needs_analog_plan {
            AnalogReadPlan::build(function).captures
        } else {
            HashMap::new()
        };
        let reads = Reads::of(function);
        // A value read anywhere it may be undefined carries a flag cell,
        // past the answer cell, set where it is defined.
        let mut flags = Vec::new();
        let mut first_flag = function.values.len() as u32 + 1;
        let mut flag_count = 0;
        for block in &function.blocks {
            let mut flag = |value: ValueId, at: usize| {
                if !reads.safe(value, block.id, at) {
                    if flags.is_empty() {
                        flags = vec![NO_FLAG; function.values.len()];
                    }
                    let index = usize::from(value);
                    if flags[index] == NO_FLAG {
                        flags[index] = first_flag + flag_count;
                        flag_count += 1;
                    }
                }
            };
            for (at, instruction) in block.instructions.iter().enumerate() {
                for value in function.value(instruction.result).kind.operands() {
                    flag(value, at);
                }
            }
            for value in terminator_reads(&block.terminator) {
                flag(value, block.instructions.len());
            }
        }
        if flag_count == 0 {
            first_flag = 0;
        }
        let layout = Layout {
            slots,
            wide,
            cells: function.values.len() as u32,
            analog_entries: HashMap::new(),
            analog_captures,
            no_progress: blocks_without_progress(function, DigitalProgress::Suspends),
            flags,
            first_flag,
            flag_count,
        };
        Self {
            plan,
            function,
            layout,
            descriptors: Vec::new(),
            nested: Vec::new(),
            blocks: Vec::new(),
            entries: Vec::new(),
            current: None,
            block_labels: Vec::new(),
            scratch_cells: 0,
            reads,
            fails: Vec::new(),
        }
    }

    fn finish(mut self) -> LoweredKernel {
        assert!(self.current.is_none(), "an unterminated LIR block");
        self.layout.cells += 1 + self.layout.flag_count + self.scratch_cells;
        let blocks = self
            .blocks
            .into_iter()
            .map(|block| block.expect("every reserved LIR block is filled"))
            .collect();
        LoweredKernel {
            lir: lir::Function {
                blocks,
                entries: self.entries,
            },
            kernel: Kernel {
                code: None,
                copy_loop: copy_loop(self.plan, self.function),
                layout: self.layout,
                descriptors: self.descriptors,
                nested: Vec::new(),
                #[cfg(any(
                    all(feature = "wasm-jit", target_arch = "wasm32"),
                    feature = "digital-oracle-wasm"
                ))]
                descriptor_table: 0,
                #[cfg(any(
                    all(feature = "wasm-jit", target_arch = "wasm32"),
                    feature = "digital-oracle-wasm"
                ))]
                descriptor_addresses: Box::new([]),
            },
            nested: self.nested,
        }
    }

    // ------------------------------------------------------------------
    // LIR construction
    // ------------------------------------------------------------------

    fn label(&mut self) -> Label {
        self.blocks.push(None);
        (self.blocks.len() - 1) as Label
    }

    fn start(&mut self, label: Label) {
        assert!(self.current.is_none(), "an LIR block left open");
        self.current = Some((label, Vec::new()));
    }

    fn op(&mut self, op: Op) {
        self.current.as_mut().expect("an open LIR block").1.push(op);
    }

    fn end(&mut self, terminator: Terminator) {
        let (label, ops) = self.current.take().expect("an open LIR block");
        self.blocks[label as usize] = Some(Block { ops, terminator });
    }

    fn entry(&mut self, label: Label) -> u32 {
        self.entries.push(label);
        (self.entries.len() - 1) as u32
    }

    fn poll(&mut self, block: BlockId) {
        self.op(Op::Poll {
            function: super::helpers::poll as *const () as usize,
            block: usize::from(block) as u64,
        });
    }

    /// Call helper `h`, leaving the kernel with its status when that is not
    /// [`status::CONTINUE`].
    fn call<H: Helper>(&mut self, helper: H) {
        let boxed = Box::new(helper);
        let arg = &*boxed as *const H as usize as u64;
        self.descriptors.push(boxed);
        self.op(Op::Call {
            function: entry_of::<H>(),
            arg,
        });
        self.op(Op::ExitIfNonZero);
    }

    fn node<F>(&mut self, id: ValueId, compute: F)
    where
        F: Fn(&mut KernelContext<'_>) -> Result<DigitalScalar, DigitalEvalError>
            + Send
            + Sync
            + 'static,
    {
        self.call(Node { id, compute });
    }

    fn action<F>(&mut self, act: F)
    where
        F: Fn(&mut KernelContext<'_>) -> Result<u64, DigitalEvalError> + Send + Sync + 'static,
    {
        self.call(Action { act });
    }

    // ------------------------------------------------------------------
    // Values
    // ------------------------------------------------------------------

    fn slot(&self, id: ValueId) -> Slot {
        self.layout.slots[usize::from(id)]
    }

    /// The width of a four-state operand held as two machine words, or
    /// `None` for anything an inline path cannot read.
    fn narrow(&self, id: ValueId) -> Option<u32> {
        let width = match self.slot(id) {
            Slot::Narrow { width } => width,
            Slot::Constant => match &self.function.value(id).kind {
                CfgValueKind::FourStateConstant(value) if value.width() <= 64 => value.width(),
                _ => return None,
            },
            _ => return None,
        };
        (width >= 1).then_some(width)
    }

    /// Whether `id` stores a four-state value of exactly `width` in its cell.
    fn narrow_result(&self, id: ValueId, width: u32) -> bool {
        width >= 1 && self.slot(id) == Slot::Narrow { width }
    }

    fn cell(id: ValueId) -> u32 {
        usize::from(id) as u32
    }

    /// `dst = id.half`, for an operand [`Self::narrow`] accepted or an
    /// integer or real.
    fn load(&mut self, dst: Reg, id: ValueId, half: Half) {
        match self.slot(id) {
            Slot::Constant => {
                let (a, b) = match &self.function.value(id).kind {
                    CfgValueKind::FourStateConstant(value) => {
                        value.narrow_planes().expect("a narrow constant")
                    }
                    CfgValueKind::IntegerConstant(value) => (u64::from(*value as u32), 0),
                    CfgValueKind::RealConstant(value) => (value.to_bits(), 0),
                    kind => unreachable!("constant slot for {kind:?}"),
                };
                let value = match half {
                    Half::A => a,
                    Half::B => b,
                };
                self.op(Op::Imm { dst, value });
            }
            _ => self.op(Op::Load {
                dst,
                cell: Self::cell(id),
                half,
            }),
        }
    }

    fn store(&mut self, id: ValueId, half: Half, src: Reg) {
        self.op(Op::Store {
            cell: Self::cell(id),
            half,
            src,
        });
    }

    fn imm(&mut self, dst: Reg, value: u64) {
        self.op(Op::Imm { dst, value });
    }

    fn bin(&mut self, op: BinOp, dst: Reg, a: Reg, b: Reg) {
        self.op(Op::Bin { op, dst, a, b });
    }

    /// `reg` is a `width`-bit value in the low bits of a word with zeros
    /// above: extend it to 64 bits as `signed` says.
    fn extend(&mut self, reg: Reg, width: u32, signed: bool) {
        if signed && width < 64 {
            let amount = (64 - width) as u8;
            self.op(Op::ShiftImm {
                op: LirShift::Shl,
                dst: reg,
                a: reg,
                amount,
            });
            self.op(Op::ShiftImm {
                op: LirShift::Sar,
                dst: reg,
                a: reg,
                amount,
            });
        }
    }

    /// `reg &= mask(width)`.
    fn mask(&mut self, reg: Reg, scratch: Reg, width: u32) {
        if width < 64 {
            self.imm(scratch, mask(width));
            self.bin(BinOp::And, reg, reg, scratch);
        }
    }

    /// Store a known value: `aval = reg`, `bval = 0`.
    fn store_known(&mut self, id: ValueId, reg: Reg, zero: Reg) {
        self.store(id, Half::A, reg);
        self.imm(zero, 0);
        self.store(id, Half::B, zero);
    }

    /// Branch on whether either operand has an `x` or `z` bit: the open
    /// block ends, and the two labels returned — unknown, known — are open
    /// for the caller to fill, one after the other.
    fn guard_known(&mut self, operands: &[ValueId]) -> (Label, Label) {
        let mut first = true;
        for id in operands {
            if first {
                self.load(T0, *id, Half::B);
                first = false;
            } else {
                self.load(T1, *id, Half::B);
                self.bin(BinOp::Or, T0, T0, T1);
            }
        }
        let unknown = self.label();
        let known = self.label();
        self.end(Terminator::Branch {
            cond: T0,
            nonzero: unknown,
            zero: known,
        });
        (unknown, known)
    }

    // ------------------------------------------------------------------
    // The function
    // ------------------------------------------------------------------

    fn run(&mut self) {
        let function = self.function;
        self.block_labels = function.blocks.iter().map(|_| 0).collect();
        for index in 0..function.blocks.len() {
            let label = self.label();
            self.block_labels[index] = label;
            let entry = self.entry(label);
            debug_assert_eq!(entry as usize, index);
        }
        for (index, block) in function.blocks.iter().enumerate() {
            let label = self.block_labels[index];
            self.start(label);
            self.poll(block.id);
            for param in &block.params {
                self.mark(*param);
            }
            for (position, instruction) in block.instructions.iter().enumerate() {
                let reads = function.value(instruction.result).kind.operands();
                self.guard(block.id, position, &reads);
                self.instruction(block.id, position, instruction.result);
                self.mark(instruction.result);
            }
            self.terminator(block.id);
        }
        for (value, label) in std::mem::take(&mut self.fails) {
            self.start(label);
            self.action(move |_| Err(DigitalEvalError::UndefinedValue(value)));
            self.end(Terminator::Exit(status::ERROR));
        }
    }

    /// Record `value` defined, if some read of it is checked.
    fn mark(&mut self, value: ValueId) {
        let Some(&cell) = self.layout.flags.get(usize::from(value)) else {
            return;
        };
        if cell != NO_FLAG {
            self.imm(T0, 1);
            self.op(Op::Store {
                cell,
                half: Half::A,
                src: T0,
            });
        }
    }

    /// Refuse, as the interpreter does, each of `values` read in `block` at
    /// `position` where it may not be defined.
    fn guard(&mut self, block: BlockId, position: usize, values: &[ValueId]) {
        if self.layout.flag_count == 0 {
            return;
        }
        for value in values {
            let cell = self.layout.flags[usize::from(*value)];
            if cell == NO_FLAG || self.reads.safe(*value, block, position) {
                continue;
            }
            let fail = match self.fails.iter().find(|(failed, _)| failed == value) {
                Some((_, label)) => *label,
                None => {
                    let label = self.label();
                    self.fails.push((*value, label));
                    label
                }
            };
            let defined = self.label();
            self.op(Op::Load {
                dst: T0,
                cell,
                half: Half::A,
            });
            self.end(Terminator::Branch {
                cond: T0,
                nonzero: defined,
                zero: fail,
            });
            self.start(defined);
        }
    }

    fn instruction(&mut self, block: BlockId, position: usize, id: ValueId) {
        let function = self.function;
        match &function.value(id).kind {
            CfgValueKind::DigitalCall { routine, args } => {
                let (routine, args) = (*routine, args.clone());
                // Answer once while compiling the instruction, keeping the
                // ordinary input-only return path free of parameter scans.
                let copy_out = self
                    .plan
                    .routine(routine)
                    .is_some_and(|r| r.outputs().next().is_some());
                let after = self.label();
                let continuation = self.entry(after);
                self.action(move |cx| {
                    if cx.depth() >= MAX_CALL_DEPTH {
                        return Err(DigitalEvalError::CallDepth);
                    }
                    let inputs = cx.ops().arguments(&args)?;
                    cx.pending = Pending::CallFunction {
                        routine,
                        inputs,
                        copy_out,
                        call: id,
                        continuation,
                    };
                    Ok(status::CALL_FUNCTION)
                });
                self.end(Terminator::ExitT0);
                self.start(after);
                self.poll(block);
            }
            CfgValueKind::DigitalAnalogVariable { probe, array_index } => {
                // The read resumes here, after an analog sample, with the
                // values live across it bound: its own entry, which counts a
                // step, jumping into the straight-line path, which does not.
                let read = self.label();
                self.end(Terminator::Jump(read));
                let resume = self.label();
                self.start(resume);
                self.poll(block);
                self.end(Terminator::Jump(read));
                let entry = self.entry(resume);
                self.layout
                    .analog_entries
                    .insert((usize::from(block) as u32, position as u32), entry);
                self.start(read);
                let (probe, array_index) = (*probe, array_index.clone());
                self.action(move |cx| {
                    let value = operands::analog_variable(
                        cx.plan,
                        &*cx.environment,
                        &cx.ops(),
                        id,
                        probe,
                        array_index.as_ref(),
                    );
                    match value {
                        Ok(value) => {
                            cx.define(id, value)?;
                            Ok(status::CONTINUE)
                        }
                        Err(DigitalEvalError::AnalogProbeUnavailable(probe)) => {
                            cx.pending = Pending::Analog {
                                block,
                                instruction: position,
                                probe,
                            };
                            Ok(status::ANALOG)
                        }
                        Err(error) => Err(error),
                    }
                });
            }
            CfgValueKind::DigitalExpression { .. } => self.expression(id),
            kind => {
                if !self.inline(id, kind) {
                    self.helper(id, kind);
                }
            }
        }
    }

    /// An event expression's value where the process reaches it: its own
    /// compiled function, run to its end.
    fn expression(&mut self, id: ValueId) {
        let CfgValueKind::DigitalExpression { function, result } = &self.function.value(id).kind
        else {
            unreachable!("an expression node")
        };
        let lowered = lower(self.plan, function);
        let index = self.nested.len();
        self.nested.push(lowered);
        let result = *result;
        self.node(id, move |cx| cx.run_expression(id, index, result));
    }

    // ------------------------------------------------------------------
    // Terminators
    // ------------------------------------------------------------------

    fn terminator(&mut self, block: BlockId) {
        let function = self.function;
        let at = function.block(block).instructions.len();
        match &function.block(block).terminator {
            CfgTerminator::Branch { condition, .. } => self.guard(block, at, &[*condition]),
            CfgTerminator::Jump { .. } | CfgTerminator::Return | CfgTerminator::Unset => {}
            CfgTerminator::Wait {
                wait, resume_args, ..
            } => {
                let mut reads = wait.operands();
                reads.extend(resume_args);
                self.guard(block, at, &reads);
            }
        }
        match &function.block(block).terminator {
            CfgTerminator::Return => self.end(Terminator::Exit(status::RETURN)),
            CfgTerminator::Unset => {
                self.action(move |_| Err(DigitalEvalError::UnterminatedBlock(block)));
                self.end(Terminator::Exit(status::ERROR));
            }
            CfgTerminator::Jump { target, args } => {
                self.guard(block, at, args);
                self.edge(*target, args);
            }
            CfgTerminator::Branch {
                condition,
                then_target,
                then_args,
                else_target,
                else_args,
            } => {
                self.truth(*condition);
                let taken = self.label();
                let not_taken = self.label();
                self.end(Terminator::Branch {
                    cond: T0,
                    nonzero: taken,
                    zero: not_taken,
                });
                self.start(taken);
                self.guard(block, at, then_args);
                self.edge(*then_target, then_args);
                self.start(not_taken);
                self.guard(block, at, else_args);
                self.edge(*else_target, else_args);
            }
            CfgTerminator::Wait {
                wait: DigitalWait::Call { routine, args },
                resume,
                resume_args,
            } => {
                let (routine, args, ret, ret_args) =
                    (*routine, args.clone(), *resume, resume_args.clone());
                self.action(move |cx| {
                    if cx.depth() >= MAX_CALL_DEPTH {
                        return Err(DigitalEvalError::CallDepth);
                    }
                    let ops = cx.ops();
                    let inputs = ops.arguments(&args)?;
                    let arguments = ops.arguments(&ret_args)?;
                    let params = cx.function.block(ret).params.len();
                    if arguments.len() != params {
                        return Err(DigitalEvalError::ArgumentArityMismatch {
                            target: ret,
                            expected: params,
                            found: arguments.len(),
                        });
                    }
                    cx.pending = Pending::CallTask {
                        routine,
                        inputs,
                        ret,
                        arguments,
                    };
                    Ok(status::CALL_TASK)
                });
                self.end(Terminator::ExitT0);
            }
            CfgTerminator::Wait {
                wait: DigitalWait::Fork { branches },
                resume,
                resume_args,
            } => {
                let (branches, join, join_args) = (branches.clone(), *resume, resume_args.clone());
                self.action(move |cx| {
                    let arguments = cx.ops().arguments(&join_args)?;
                    cx.pending = Pending::Fork {
                        branches: branches.clone(),
                        join,
                        arguments,
                    };
                    Ok(status::FORK)
                });
                self.end(Terminator::ExitT0);
            }
            CfgTerminator::Wait {
                wait: DigitalWait::Disable { target },
                resume,
                resume_args,
            } => {
                let (target, resume, resume_args): (DigitalDisableTarget, _, _) =
                    (*target, *resume, resume_args.clone());
                self.action(move |cx| {
                    let arguments = cx.ops().arguments(&resume_args)?;
                    cx.pending = Pending::Disable {
                        target,
                        resume,
                        arguments,
                    };
                    Ok(status::DISABLE)
                });
                self.end(Terminator::ExitT0);
            }
            CfgTerminator::Wait {
                wait,
                resume,
                resume_args,
            } => {
                let (wait, resume, args) = (wait.clone(), *resume, resume_args.clone());
                self.action(move |cx| {
                    let Some(wait) = cx.capture_wait(&wait)? else {
                        return Ok(status::CONTINUE);
                    };
                    let mut arguments = cx.take_resume_buffer();
                    {
                        let ops = cx.ops();
                        for arg in &args {
                            match ops.operand(*arg) {
                                Ok(value) => arguments.push(value.into_owned()),
                                Err(error) => {
                                    cx.recycle_resume(arguments);
                                    return Err(error);
                                }
                            }
                        }
                    }
                    let params = cx.function.block(resume).params.len();
                    if arguments.len() != params {
                        let found = arguments.len();
                        cx.recycle_resume(arguments);
                        return Err(DigitalEvalError::ArgumentArityMismatch {
                            target: resume,
                            expected: params,
                            found,
                        });
                    }
                    cx.pending = Pending::Suspend {
                        wait,
                        resume,
                        arguments,
                    };
                    Ok(status::SUSPEND)
                });
                // A repeat whose count is zero goes straight on.
                let resume_args = resume_args.clone();
                self.edge(resume, &resume_args);
            }
        }
    }

    /// `T0` = whether `condition` is true (IEEE 1364-2005 section 9.4: only a
    /// known 1 bit takes the branch).
    fn truth(&mut self, condition: ValueId) {
        if self.narrow(condition).is_some() {
            self.load(T0, condition, Half::A);
            self.load(T1, condition, Half::B);
            self.op(Op::Not { dst: T1, a: T1 });
            self.bin(BinOp::And, T0, T0, T1);
            return;
        }
        // A wider condition: the helper leaves the answer in the answer
        // cell, past the values'.
        let cell = self.answer_cell();
        self.action(move |cx| {
            let ops = cx.ops();
            let value = ops.four_state(condition)?;
            let taken = digital_value::truth(&value) == FourStateBit::One;
            cx.set_cell(cell, u64::from(taken));
            Ok(status::CONTINUE)
        });
        self.op(Op::Load {
            dst: T0,
            cell,
            half: Half::A,
        });
    }

    /// The cell a helper leaves a branch's answer in.
    fn answer_cell(&self) -> u32 {
        self.function.values.len() as u32
    }

    /// Cross the edge to `target`, binding `args` to its parameters, and end
    /// the open block there. Every argument is read before any parameter is
    /// written, as the interpreter's edge buffer does.
    fn edge(&mut self, target: BlockId, args: &[ValueId]) {
        let params = &self.function.block(target).params;
        let label = self.block_labels[usize::from(target)];
        if params.len() != args.len() {
            let (expected, found) = (params.len(), args.len());
            self.action(move |_| {
                Err(DigitalEvalError::ArgumentArityMismatch {
                    target,
                    expected,
                    found,
                })
            });
            self.end(Terminator::Exit(status::ERROR));
            return;
        }
        let pairs: Vec<(ValueId, ValueId)> = params
            .iter()
            .copied()
            .zip(args.iter().copied())
            .filter(|(param, arg)| param != arg)
            .collect();
        if pairs.is_empty() {
            self.end(Terminator::Jump(label));
            return;
        }
        let inline = pairs.iter().all(|(param, arg)| self.copyable(*param, *arg));
        if !inline {
            let args = args.to_vec();
            self.action(move |cx| {
                cx.cross(target, &args)?;
                Ok(status::CONTINUE)
            });
            self.end(Terminator::Jump(label));
            return;
        }
        let written: Vec<ValueId> = pairs.iter().map(|(param, _)| *param).collect();
        let overlapping = pairs.iter().any(|(_, arg)| written.contains(arg));
        if overlapping {
            // Through scratch cells: every argument first, then every
            // parameter.
            let base = self.answer_cell() + 1 + self.layout.flag_count;
            self.scratch_cells = self.scratch_cells.max(pairs.len() as u32);
            for (index, (_, arg)) in pairs.iter().enumerate() {
                self.load(T0, *arg, Half::A);
                self.load(T1, *arg, Half::B);
                self.op(Op::Store {
                    cell: base + index as u32,
                    half: Half::A,
                    src: T0,
                });
                self.op(Op::Store {
                    cell: base + index as u32,
                    half: Half::B,
                    src: T1,
                });
            }
            for (index, (param, _)) in pairs.iter().enumerate() {
                self.op(Op::Load {
                    dst: T0,
                    cell: base + index as u32,
                    half: Half::A,
                });
                self.op(Op::Load {
                    dst: T1,
                    cell: base + index as u32,
                    half: Half::B,
                });
                self.store(*param, Half::A, T0);
                self.store(*param, Half::B, T1);
            }
        } else {
            for (param, arg) in &pairs {
                self.load(T0, *arg, Half::A);
                self.load(T1, *arg, Half::B);
                self.store(*param, Half::A, T0);
                self.store(*param, Half::B, T1);
            }
        }
        self.end(Terminator::Jump(label));
    }

    /// Whether `arg` moves into `param` as two machine words.
    fn copyable(&self, param: ValueId, arg: ValueId) -> bool {
        match (self.slot(param), self.slot(arg)) {
            (Slot::Narrow { width }, Slot::Narrow { width: from }) => width == from,
            (Slot::Narrow { width }, Slot::Constant) => matches!(
                &self.function.value(arg).kind,
                CfgValueKind::FourStateConstant(value) if value.width() == width
            ),
            (Slot::Integer, Slot::Integer) | (Slot::Real, Slot::Real) => true,
            (Slot::Integer, Slot::Constant) => matches!(
                self.function.value(arg).kind,
                CfgValueKind::IntegerConstant(_)
            ),
            (Slot::Real, Slot::Constant) => {
                matches!(self.function.value(arg).kind, CfgValueKind::RealConstant(_))
            }
            _ => false,
        }
    }

    // ------------------------------------------------------------------
    // Inline instructions
    // ------------------------------------------------------------------

    /// Lower `id` inline when its operation is exact over two machine words;
    /// `false` leaves it to the helper.
    fn inline(&mut self, id: ValueId, kind: &CfgValueKind) -> bool {
        match kind {
            CfgValueKind::FourStateConstant(_)
            | CfgValueKind::IntegerConstant(_)
            | CfgValueKind::RealConstant(_) => true,
            CfgValueKind::DigitalArithmetic {
                op,
                left,
                right,
                signed,
            } => self.arithmetic(id, kind, *op, *left, *right, *signed),
            CfgValueKind::DigitalRelational {
                op,
                left,
                right,
                signed,
            } => self.relational(id, kind, *op, *left, *right, *signed),
            CfgValueKind::DigitalEquality {
                left,
                right,
                negate,
                signed,
            } => self.equality(id, kind, *left, *right, *negate, *signed),
            CfgValueKind::DigitalCaseMatch {
                selector,
                label,
                kind: case,
                signed,
            } => self.case_match(id, *case, *selector, *label, *signed),
            CfgValueKind::DigitalBitwise { op, left, right } => {
                self.bitwise(id, kind, *op, *left, *right)
            }
            CfgValueKind::DigitalBitwiseNot { input } => self.bitwise_not(id, *input),
            CfgValueKind::DigitalToTwoState { input } => self.two_state(id, *input),
            CfgValueKind::DigitalPure {
                function: digital_value::DigitalPureFunction::BitQuery(query),
                args,
            } => self.bit_query(id, *query, args),
            CfgValueKind::DigitalPure {
                function: digital_value::DigitalPureFunction::Reduce(op),
                args,
            } => self.reduction(id, kind, *op, args),
            CfgValueKind::DigitalLogicalNot { input } => self.logical_not(id, *input),
            CfgValueKind::DigitalLogical { op, left, right } => {
                self.logical(id, kind, *op, *left, *right)
            }
            CfgValueKind::DigitalShift { op, value, count } => self.shift(id, *op, *value, *count),
            CfgValueKind::DigitalSelect {
                condition,
                then_value,
                else_value,
            } => self.select(id, kind, *condition, *then_value, *else_value),
            CfgValueKind::DigitalPartSelect {
                input, msb, lsb, ..
            } => self.part_select(id, *input, *msb, *lsb),
            CfgValueKind::DigitalConcat { parts } => self.concat(id, parts),
            CfgValueKind::DigitalRealArithmetic { op, left, right } => {
                self.real_arithmetic(id, *op, *left, *right)
            }
            CfgValueKind::DigitalRealCompare { op, left, right } => {
                self.real_compare(id, *op, *left, *right)
            }
            CfgValueKind::DigitalRealNegate { input } => {
                if !(self.real(id) && self.real(*input)) {
                    return false;
                }
                self.inline_real(id, &[*input], |this| {
                    this.imm(T1, 1 << 63);
                    this.bin(BinOp::Xor, T0, T0, T1);
                    this.store(id, Half::A, T0);
                });
                true
            }
            _ => false,
        }
    }

    fn real(&self, id: ValueId) -> bool {
        match self.slot(id) {
            Slot::Real => true,
            Slot::Constant => matches!(self.function.value(id).kind, CfgValueKind::RealConstant(_)),
            _ => false,
        }
    }

    /// The unknown arm of a guarded operation: the helper, then on.
    fn slow(&mut self, id: ValueId, kind: &CfgValueKind, unknown: Label, join: Label) {
        self.start(unknown);
        self.helper(id, kind);
        self.end(Terminator::Jump(join));
    }

    fn arithmetic(
        &mut self,
        id: ValueId,
        _kind: &CfgValueKind,
        op: ArithmeticOp,
        left: ValueId,
        right: ValueId,
        signed: bool,
    ) -> bool {
        let bin = match op {
            ArithmeticOp::Add => BinOp::Add,
            ArithmeticOp::Sub => BinOp::Sub,
            ArithmeticOp::Mul => BinOp::Mul,
            ArithmeticOp::Div | ArithmeticOp::Mod => return false,
        };
        let (Some(lw), Some(rw)) = (self.narrow(left), self.narrow(right)) else {
            return false;
        };
        let width = lw.max(rw);
        if !self.narrow_result(id, width) {
            return false;
        }
        // Section 5.1.5: any unknown operand bit makes the whole result x.
        let (unknown, known) = self.guard_known(&[left, right]);
        let join = self.label();
        self.start(unknown);
        self.imm(T0, mask(width));
        self.store(id, Half::A, T0);
        self.store(id, Half::B, T0);
        self.end(Terminator::Jump(join));
        self.start(known);
        self.load(T0, left, Half::A);
        self.load(T1, right, Half::A);
        self.extend(T0, lw, signed);
        self.extend(T1, rw, signed);
        self.bin(bin, T0, T0, T1);
        self.mask(T0, T2, width);
        self.store_known(id, T0, T3);
        self.end(Terminator::Jump(join));
        self.start(join);
        true
    }

    fn relational(
        &mut self,
        id: ValueId,
        _kind: &CfgValueKind,
        op: RelationalOp,
        left: ValueId,
        right: ValueId,
        signed: bool,
    ) -> bool {
        let (Some(lw), Some(rw)) = (self.narrow(left), self.narrow(right)) else {
            return false;
        };
        if !self.narrow_result(id, 1) {
            return false;
        }
        let (unknown, known) = self.guard_known(&[left, right]);
        let join = self.label();
        self.start(unknown);
        self.imm(T0, 1);
        self.store(id, Half::A, T0);
        self.store(id, Half::B, T0);
        self.end(Terminator::Jump(join));
        self.start(known);
        self.load(T0, left, Half::A);
        self.load(T1, right, Half::A);
        self.extend(T0, lw, signed);
        self.extend(T1, rw, signed);
        let (cmp, a, b) = match (op, signed) {
            (RelationalOp::Lt, false) => (CmpOp::LtU, T0, T1),
            (RelationalOp::Le, false) => (CmpOp::LeU, T0, T1),
            (RelationalOp::Gt, false) => (CmpOp::LtU, T1, T0),
            (RelationalOp::Ge, false) => (CmpOp::LeU, T1, T0),
            (RelationalOp::Lt, true) => (CmpOp::LtS, T0, T1),
            (RelationalOp::Le, true) => (CmpOp::LeS, T0, T1),
            (RelationalOp::Gt, true) => (CmpOp::LtS, T1, T0),
            (RelationalOp::Ge, true) => (CmpOp::LeS, T1, T0),
        };
        self.op(Op::Cmp {
            op: cmp,
            dst: T2,
            a,
            b,
        });
        self.store_known(id, T2, T3);
        self.end(Terminator::Jump(join));
        self.start(join);
        true
    }

    fn equality(
        &mut self,
        id: ValueId,
        kind: &CfgValueKind,
        left: ValueId,
        right: ValueId,
        negate: bool,
        signed: bool,
    ) -> bool {
        let (Some(lw), Some(rw)) = (self.narrow(left), self.narrow(right)) else {
            return false;
        };
        if !self.narrow_result(id, 1) {
            return false;
        }
        let width = lw.max(rw);
        let (unknown, known) = self.guard_known(&[left, right]);
        let join = self.label();
        self.slow(id, kind, unknown, join);
        self.start(known);
        self.load(T0, left, Half::A);
        self.load(T1, right, Half::A);
        self.extend(T0, lw, signed);
        self.extend(T1, rw, signed);
        self.mask(T0, T2, width);
        self.mask(T1, T2, width);
        self.op(Op::Cmp {
            op: if negate { CmpOp::Ne } else { CmpOp::Eq },
            dst: T2,
            a: T0,
            b: T1,
        });
        self.store_known(id, T2, T3);
        self.end(Terminator::Jump(join));
        self.start(join);
        true
    }

    /// `case`, `casez`, `casex` and `===`: exact over both planes, so no
    /// guard.
    fn case_match(
        &mut self,
        id: ValueId,
        case: DigitalCaseMatch,
        selector: ValueId,
        label: ValueId,
        signed: bool,
    ) -> bool {
        let (Some(sw), Some(lw)) = (self.narrow(selector), self.narrow(label)) else {
            return false;
        };
        if !self.narrow_result(id, 1) {
            return false;
        }
        let width = sw.max(lw);
        self.load(T0, selector, Half::A);
        self.load(T1, selector, Half::B);
        self.load(T2, label, Half::A);
        self.load(T3, label, Half::B);
        // Section 9.5 extends both planes with the sign bit, whatever it is.
        self.extend(T0, sw, signed);
        self.extend(T1, sw, signed);
        self.extend(T2, lw, signed);
        self.extend(T3, lw, signed);
        // Differences: T4 = (sa ^ la) | (sb ^ lb).
        self.bin(BinOp::Xor, T4, T0, T2);
        self.bin(BinOp::Xor, T5, T1, T3);
        self.bin(BinOp::Or, T4, T4, T5);
        match case {
            DigitalCaseMatch::Exact => {}
            DigitalCaseMatch::WildcardZ => {
                // A z bit is (a, b) = (0, 1), in either operand.
                self.op(Op::Not { dst: T0, a: T0 });
                self.bin(BinOp::And, T0, T0, T1);
                self.op(Op::Not { dst: T2, a: T2 });
                self.bin(BinOp::And, T2, T2, T3);
                self.bin(BinOp::Or, T0, T0, T2);
                self.op(Op::Not { dst: T0, a: T0 });
                self.bin(BinOp::And, T4, T4, T0);
            }
            DigitalCaseMatch::WildcardXZ => {
                // An x or z bit has b = 1, in either operand.
                self.bin(BinOp::Or, T1, T1, T3);
                self.op(Op::Not { dst: T1, a: T1 });
                self.bin(BinOp::And, T4, T4, T1);
            }
        }
        self.mask(T4, T5, width);
        self.imm(T5, 0);
        self.op(Op::Cmp {
            op: CmpOp::Eq,
            dst: T0,
            a: T4,
            b: T5,
        });
        self.store_known(id, T0, T1);
        true
    }

    fn bitwise(
        &mut self,
        id: ValueId,
        kind: &CfgValueKind,
        op: BitwiseOp,
        left: ValueId,
        right: ValueId,
    ) -> bool {
        let (Some(lw), Some(rw)) = (self.narrow(left), self.narrow(right)) else {
            return false;
        };
        let width = lw.max(rw);
        if !self.narrow_result(id, width) {
            return false;
        }
        let (unknown, known) = self.guard_known(&[left, right]);
        let join = self.label();
        self.slow(id, kind, unknown, join);
        self.start(known);
        // Section 5.4.1 zero-extends both: the planes already are.
        self.load(T0, left, Half::A);
        self.load(T1, right, Half::A);
        match op {
            BitwiseOp::And => self.bin(BinOp::And, T0, T0, T1),
            BitwiseOp::Or => self.bin(BinOp::Or, T0, T0, T1),
            BitwiseOp::Xor => self.bin(BinOp::Xor, T0, T0, T1),
            BitwiseOp::Xnor => {
                self.bin(BinOp::Xor, T0, T0, T1);
                self.op(Op::Not { dst: T0, a: T0 });
                self.mask(T0, T2, width);
            }
        }
        self.store_known(id, T0, T3);
        self.end(Terminator::Jump(join));
        self.start(join);
        true
    }

    /// `~`: 0 and 1 swap, and x and z both become x, which is
    /// `a' = ~a | b`, `b' = b` over the value's bits.
    fn bitwise_not(&mut self, id: ValueId, input: ValueId) -> bool {
        let Some(width) = self.narrow(input) else {
            return false;
        };
        if !self.narrow_result(id, width) {
            return false;
        }
        self.load(T0, input, Half::A);
        self.load(T1, input, Half::B);
        self.op(Op::Not { dst: T0, a: T0 });
        self.bin(BinOp::Or, T0, T0, T1);
        self.mask(T0, T2, width);
        self.store(id, Half::A, T0);
        self.store(id, Half::B, T1);
        true
    }

    /// A known one has A set and B clear. This handles X and Z inline
    /// and preserves the zero padding of the original A plane.
    fn two_state(&mut self, id: ValueId, input: ValueId) -> bool {
        let Some(width) = self.narrow(input) else {
            return false;
        };
        if !self.narrow_result(id, width) {
            return false;
        }
        self.load(T0, input, Half::A);
        self.load(T1, input, Half::B);
        self.op(Op::Not { dst: T1, a: T1 });
        self.bin(BinOp::And, T0, T0, T1);
        self.store_known(id, T0, T1);
        true
    }

    /// `!`: the truth value negated, x where it is ambiguous.
    fn logical_not(&mut self, id: ValueId, input: ValueId) -> bool {
        if self.narrow(input).is_none() || !self.narrow_result(id, 1) {
            return false;
        }
        self.load(T0, input, Half::A);
        self.load(T1, input, Half::B);
        // T2 = a known 1 bit exists.
        self.op(Op::Not { dst: T2, a: T1 });
        self.bin(BinOp::And, T2, T2, T0);
        self.imm(T3, 0);
        self.op(Op::Cmp {
            op: CmpOp::Ne,
            dst: T2,
            a: T2,
            b: T3,
        });
        // T1 = an unknown bit exists.
        self.op(Op::Cmp {
            op: CmpOp::Ne,
            dst: T1,
            a: T1,
            b: T3,
        });
        self.imm(T4, 1);
        self.bin(BinOp::Xor, T2, T2, T4);
        // a = !one; b = unknown && !one.
        self.bin(BinOp::And, T1, T1, T2);
        self.store(id, Half::A, T2);
        self.store(id, Half::B, T1);
        true
    }

    fn logical(
        &mut self,
        id: ValueId,
        kind: &CfgValueKind,
        op: LogicalOp,
        left: ValueId,
        right: ValueId,
    ) -> bool {
        if self.narrow(left).is_none() || self.narrow(right).is_none() || !self.narrow_result(id, 1)
        {
            return false;
        }
        let (unknown, known) = self.guard_known(&[left, right]);
        let join = self.label();
        self.slow(id, kind, unknown, join);
        self.start(known);
        self.load(T0, left, Half::A);
        self.load(T1, right, Half::A);
        self.imm(T2, 0);
        self.op(Op::Cmp {
            op: CmpOp::Ne,
            dst: T0,
            a: T0,
            b: T2,
        });
        self.op(Op::Cmp {
            op: CmpOp::Ne,
            dst: T1,
            a: T1,
            b: T2,
        });
        let bin = match op {
            LogicalOp::And => BinOp::And,
            LogicalOp::Or => BinOp::Or,
        };
        self.bin(bin, T0, T0, T1);
        self.store_known(id, T0, T3);
        self.end(Terminator::Jump(join));
        self.start(join);
        true
    }

    /// Section 5.1.12: an unknown count makes the result x; an x in the
    /// value moves with it.
    fn shift(&mut self, id: ValueId, op: ShiftOp, value: ValueId, count: ValueId) -> bool {
        let (Some(width), Some(_)) = (self.narrow(value), self.narrow(count)) else {
            return false;
        };
        if !self.narrow_result(id, width) {
            return false;
        }
        let join = self.label();
        let (unknown, known) = self.guard_known(&[count]);
        self.start(unknown);
        self.imm(T0, mask(width));
        self.store(id, Half::A, T0);
        self.store(id, Half::B, T0);
        self.end(Terminator::Jump(join));
        self.start(known);
        self.load(T0, value, Half::A);
        self.load(T1, value, Half::B);
        self.load(T2, count, Half::A);
        match op {
            ShiftOp::Left | ShiftOp::Right => {
                // A count of the width or more shifts everything out.
                self.imm(T3, u64::from(width));
                self.op(Op::Cmp {
                    op: CmpOp::LtU,
                    dst: T4,
                    a: T2,
                    b: T3,
                });
                let inside = self.label();
                let outside = self.label();
                self.end(Terminator::Branch {
                    cond: T4,
                    nonzero: inside,
                    zero: outside,
                });
                self.start(outside);
                self.imm(T0, 0);
                self.store(id, Half::A, T0);
                self.store(id, Half::B, T0);
                self.end(Terminator::Jump(join));
                self.start(inside);
                let shift = if op == ShiftOp::Left {
                    LirShift::Shl
                } else {
                    LirShift::Shr
                };
                for reg in [T0, T1] {
                    self.op(Op::Shift {
                        op: shift,
                        dst: reg,
                        a: reg,
                        count: T2,
                    });
                }
                self.mask(T0, T3, width);
                self.mask(T1, T3, width);
            }
            ShiftOp::ArithmeticRight => {
                // Both planes sign-extended, then shifted by at most 63:
                // every count from the width up fills with the sign bit.
                self.imm(T3, 63);
                self.op(Op::Cmp {
                    op: CmpOp::LtU,
                    dst: T4,
                    a: T2,
                    b: T3,
                });
                let small = self.label();
                let large = self.label();
                let shifted = self.label();
                self.end(Terminator::Branch {
                    cond: T4,
                    nonzero: small,
                    zero: large,
                });
                self.start(large);
                self.op(Op::Mov { dst: T2, src: T3 });
                self.end(Terminator::Jump(small));
                self.start(small);
                self.extend(T0, width, true);
                self.extend(T1, width, true);
                for reg in [T0, T1] {
                    self.op(Op::Shift {
                        op: LirShift::Sar,
                        dst: reg,
                        a: reg,
                        count: T2,
                    });
                }
                self.mask(T0, T3, width);
                self.mask(T1, T3, width);
                self.end(Terminator::Jump(shifted));
                self.start(shifted);
            }
        }
        self.store(id, Half::A, T0);
        self.store(id, Half::B, T1);
        self.end(Terminator::Jump(join));
        self.start(join);
        true
    }

    /// `?:` with a known condition copies an arm; an ambiguous one merges
    /// them in the helper.
    fn select(
        &mut self,
        id: ValueId,
        kind: &CfgValueKind,
        condition: ValueId,
        then_value: ValueId,
        else_value: ValueId,
    ) -> bool {
        let (Some(_), Some(tw), Some(ew)) = (
            self.narrow(condition),
            self.narrow(then_value),
            self.narrow(else_value),
        ) else {
            return false;
        };
        if !self.narrow_result(id, tw.max(ew)) {
            return false;
        }
        let join = self.label();
        self.load(T0, condition, Half::A);
        self.load(T1, condition, Half::B);
        self.op(Op::Not { dst: T2, a: T1 });
        self.bin(BinOp::And, T2, T2, T0);
        let then_arm = self.label();
        let not_one = self.label();
        self.end(Terminator::Branch {
            cond: T2,
            nonzero: then_arm,
            zero: not_one,
        });
        self.start(not_one);
        let else_arm = self.label();
        let ambiguous = self.label();
        self.end(Terminator::Branch {
            cond: T1,
            nonzero: ambiguous,
            zero: else_arm,
        });
        self.slow(id, kind, ambiguous, join);
        for (arm, value) in [(then_arm, then_value), (else_arm, else_value)] {
            self.start(arm);
            // Section 5.4.1 zero-extends the narrower arm: the planes
            // already are.
            self.load(T0, value, Half::A);
            self.load(T1, value, Half::B);
            self.store(id, Half::A, T0);
            self.store(id, Half::B, T1);
            self.end(Terminator::Jump(join));
        }
        self.start(join);
        true
    }

    /// A select of positions inside the value; one reaching outside it is
    /// partly x, which the helper builds.
    fn part_select(&mut self, id: ValueId, input: ValueId, msb: i64, lsb: i64) -> bool {
        let Some(width) = self.narrow(input) else {
            return false;
        };
        let (low, high) = if msb <= lsb { (msb, lsb) } else { (lsb, msb) };
        if low < 0 || high >= i64::from(width) {
            return false;
        }
        let out = (high - low + 1) as u32;
        if !self.narrow_result(id, out) {
            return false;
        }
        self.load(T0, input, Half::A);
        self.load(T1, input, Half::B);
        if low > 0 {
            for reg in [T0, T1] {
                self.op(Op::ShiftImm {
                    op: LirShift::Shr,
                    dst: reg,
                    a: reg,
                    amount: low as u8,
                });
            }
        }
        self.mask(T0, T2, out);
        self.mask(T1, T2, out);
        self.store(id, Half::A, T0);
        self.store(id, Half::B, T1);
        true
    }

    fn concat(&mut self, id: ValueId, parts: &[ValueId]) -> bool {
        let mut widths = Vec::with_capacity(parts.len());
        for part in parts {
            match self.narrow(*part) {
                Some(width) => widths.push(width),
                None => return false,
            }
        }
        let total: u32 = widths.iter().sum();
        if total > 64 || !self.narrow_result(id, total) {
            return false;
        }
        // The first part is the most significant.
        self.imm(T0, 0);
        self.imm(T1, 0);
        let mut offset = total;
        for (part, width) in parts.iter().zip(&widths) {
            offset -= width;
            self.load(T2, *part, Half::A);
            self.load(T3, *part, Half::B);
            if offset > 0 {
                for reg in [T2, T3] {
                    self.op(Op::ShiftImm {
                        op: LirShift::Shl,
                        dst: reg,
                        a: reg,
                        amount: offset as u8,
                    });
                }
            }
            self.bin(BinOp::Or, T0, T0, T2);
            self.bin(BinOp::Or, T1, T1, T3);
        }
        self.store(id, Half::A, T0);
        self.store(id, Half::B, T1);
        true
    }

    /// Load real operands into T0/T1. Even an ordinary real can carry a
    /// state tag through `$bitstoreal`, a function argument or a host write.
    /// Test the two reserved bit patterns before any floating operation.
    /// All other values, including numeric NaNs, keep the IEEE fast path.
    fn inline_real(&mut self, id: ValueId, operands: &[ValueId], numeric: impl FnOnce(&mut Self)) {
        use rspice_veriloga_runtime::real_net::RealSlot;
        let mask = !(RealSlot::X.to_bits() ^ RealSlot::Z.to_bits());
        let mut checks = 0;
        for (&input, reg) in operands.iter().zip([T0, T1]) {
            self.load(reg, input, Half::A);
            if let CfgValueKind::RealConstant(value) = self.function.value(input).kind
                && RealSlot::from_abi(value).state().is_none()
            {
                continue;
            }
            if checks == 0 {
                self.imm(T4, mask);
                self.imm(T5, RealSlot::X.to_bits() & mask);
            }
            let dst = if checks == 0 { T2 } else { T3 };
            self.bin(BinOp::And, dst, reg, T4);
            self.op(Op::Cmp {
                op: CmpOp::Eq,
                dst,
                a: dst,
                b: T5,
            });
            checks += 1;
        }
        if checks == 0 {
            numeric(self);
            return;
        }
        if checks == 2 {
            self.bin(BinOp::Or, T2, T2, T3);
        }
        let tagged = self.label();
        let ordinary = self.label();
        let join = self.label();
        self.end(Terminator::Branch {
            cond: T2,
            nonzero: tagged,
            zero: ordinary,
        });
        self.slow(id, &self.function.value(id).kind, tagged, join);
        self.start(ordinary);
        numeric(self);
        self.end(Terminator::Jump(join));
        self.start(join);
    }

    fn real_arithmetic(
        &mut self,
        id: ValueId,
        op: RealArithmeticOp,
        left: ValueId,
        right: ValueId,
    ) -> bool {
        let op = match op {
            RealArithmeticOp::Add => FloatOp::Add,
            RealArithmeticOp::Sub => FloatOp::Sub,
            RealArithmeticOp::Mul => FloatOp::Mul,
            RealArithmeticOp::Div => FloatOp::Div,
            RealArithmeticOp::Mod | RealArithmeticOp::Pow => return false,
        };
        if !(self.real(id) && self.real(left) && self.real(right)) {
            return false;
        }
        self.inline_real(id, &[left, right], |this| {
            this.op(Op::Float {
                op,
                dst: T0,
                a: T0,
                b: T1,
            });
            this.store(id, Half::A, T0);
        });
        true
    }

    fn real_compare(
        &mut self,
        id: ValueId,
        op: RealCompareOp,
        left: ValueId,
        right: ValueId,
    ) -> bool {
        if !(self.narrow_result(id, 1) && self.real(left) && self.real(right)) {
            return false;
        }
        let (cmp, a, b) = match op {
            RealCompareOp::Lt => (FloatCmp::Lt, T0, T1),
            RealCompareOp::Le => (FloatCmp::Le, T0, T1),
            RealCompareOp::Gt => (FloatCmp::Lt, T1, T0),
            RealCompareOp::Ge => (FloatCmp::Le, T1, T0),
            RealCompareOp::Eq => (FloatCmp::Eq, T0, T1),
            RealCompareOp::Ne => (FloatCmp::Ne, T0, T1),
        };
        self.inline_real(id, &[left, right], |this| {
            this.op(Op::FloatCmp {
                op: cmp,
                dst: T2,
                a,
                b,
            });
            this.store_known(id, T2, T3);
        });
        true
    }

    // ------------------------------------------------------------------
    // Helper instructions
    // ------------------------------------------------------------------

    /// Lower `id` as a call to the shared implementation of its kind.
    fn helper(&mut self, id: ValueId, kind: &CfgValueKind) {
        match kind.clone() {
            CfgValueKind::Unary { op, input } => self.node(id, move |cx| {
                Ok(DigitalScalar::Real(operands::real_unary(
                    op,
                    cx.ops().real(input)?,
                )))
            }),
            CfgValueKind::Binary { op, left, right } => self.node(id, move |cx| {
                let ops = cx.ops();
                Ok(DigitalScalar::Real(operands::real_binary(
                    op,
                    ops.real(left)?,
                    ops.real(right)?,
                )))
            }),
            CfgValueKind::DigitalRepeatCount { input, signed } => self.node(id, move |cx| {
                operands::repeat_count(&cx.ops(), id, input, signed)
            }),
            CfgValueKind::DigitalDelayTicks { input, signed } => self.node(id, move |cx| {
                operands::delay_ticks(
                    &cx.ops(),
                    id,
                    input,
                    signed,
                    cx.time_scale,
                    cx.plan.timing.precision_exponent,
                    cx.process.kind,
                )
            }),
            CfgValueKind::DigitalDriverQuery {
                query,
                port,
                index,
                signed,
            } => self.node(id, move |cx| {
                operands::driver_query(&cx.ops(), &*cx.environment, id, query, port, index, signed)
            }),
            CfgValueKind::DigitalResolverDriverCount => self.node(id, move |cx| {
                Ok(operands::resolver_driver_count(&*cx.environment))
            }),
            CfgValueKind::DigitalResolverDriver { index, signed } => self.node(id, move |cx| {
                operands::resolver_driver(&cx.ops(), &*cx.environment, index, signed)
            }),
            CfgValueKind::DigitalTime { query } => self.node(id, move |cx| {
                operands::time_query(&*cx.environment, cx.plan, cx.time_scale, query)
            }),
            CfgValueKind::DigitalArrayOffset {
                dimensions,
                indices,
            } => self.node(id, move |cx| {
                let (ops, _, scratch) = cx.split();
                operands::array_offset(&ops, &mut scratch.array_layouts, id, &dimensions, &indices)
            }),
            CfgValueKind::DigitalArrayRead {
                array,
                index,
                signed,
            } => self.node(id, move |cx| {
                operands::array_read(cx.plan, &*cx.environment, &cx.ops(), array, index, signed)
            }),
            CfgValueKind::DigitalPackedBlockingWrite {
                signal,
                select,
                bounds,
                value,
            } => self.node(id, move |cx| {
                let plan = cx.plan;
                let (ops, environment, _) = cx.split();
                match operands::packed_write_target(plan, &ops, signal, bounds, select)? {
                    Some((target, offset)) => {
                        operands::blocking_write(plan, environment, &ops, (&target, offset), value)
                    }
                    None => Ok(DigitalScalar::Effect),
                }
            }),
            CfgValueKind::DigitalPackedNonblockingWrite {
                signal,
                select,
                bounds,
                value,
                region,
                wait,
            } => self.node(id, move |cx| {
                // Delay and event operands are evaluated even for an ignored
                // target.
                let wait = match &wait {
                    Some(wait) => cx.capture_wait(wait)?,
                    None => None,
                };
                let plan = cx.plan;
                let (ops, environment, _) = cx.split();
                match operands::packed_write_target(plan, &ops, signal, bounds, select)? {
                    Some((target, offset)) => operands::nonblocking_write(
                        plan,
                        environment,
                        &ops,
                        (&target, offset),
                        value,
                        region,
                        wait,
                    ),
                    None => Ok(DigitalScalar::Effect),
                }
            }),
            CfgValueKind::DigitalArrayBlockingWrite {
                array,
                bounds,
                index,
                signed,
                select,
                value,
            } => self.node(id, move |cx| {
                let plan = cx.plan;
                let (ops, environment, _) = cx.split();
                match operands::array_write_target(
                    plan, &ops, array, index, signed, bounds, select,
                )? {
                    Some((target, offset)) => {
                        operands::blocking_write(plan, environment, &ops, (&target, offset), value)
                    }
                    None => Ok(DigitalScalar::Effect),
                }
            }),
            CfgValueKind::DigitalArrayNonblockingWrite {
                array,
                bounds,
                index,
                signed,
                select,
                value,
                region,
                wait,
            } => self.node(id, move |cx| {
                let wait = match &wait {
                    Some(wait) => cx.capture_wait(wait)?,
                    None => None,
                };
                let plan = cx.plan;
                let (ops, environment, _) = cx.split();
                match operands::array_write_target(
                    plan, &ops, array, index, signed, bounds, select,
                )? {
                    Some((target, offset)) => operands::nonblocking_write(
                        plan,
                        environment,
                        &ops,
                        (&target, offset),
                        value,
                        region,
                        wait,
                    ),
                    None => Ok(DigitalScalar::Effect),
                }
            }),
            CfgValueKind::DigitalSignalRead { signal } => self.node(id, move |cx| {
                let signal = operands::declared_signal(cx.plan, signal)?;
                Ok(DigitalScalar::FourState(read_signal(
                    &*cx.environment,
                    signal,
                )?))
            }),
            CfgValueKind::DigitalRealSignalRead { signal } => self.node(id, move |cx| {
                operands::read_real_signal_value(cx.plan, &*cx.environment, signal)
            }),
            CfgValueKind::DigitalAnalogFlow { probe } => self.node(id, move |cx| {
                operands::analog_flow(cx.plan, &*cx.environment, probe)
            }),
            CfgValueKind::DigitalAnalogPotential { probe } => self.node(id, move |cx| {
                operands::analog_potential(cx.plan, &*cx.environment, probe)
            }),
            CfgValueKind::DigitalRealNegate { input } => self.node(id, move |cx| {
                Ok(DigitalScalar::Real(digital_value::real_negate(
                    cx.ops().real(input)?,
                )))
            }),
            CfgValueKind::DigitalRealArithmetic { op, left, right } => self.node(id, move |cx| {
                let ops = cx.ops();
                let left = ops.real(left)?;
                let right = ops.real(right)?;
                Ok(DigitalScalar::Real(digital_value::real_arithmetic(
                    op, left, right,
                )))
            }),
            CfgValueKind::DigitalRealCompare { op, left, right } => self.node(id, move |cx| {
                let ops = cx.ops();
                let left = ops.real(left)?;
                let right = ops.real(right)?;
                Ok(DigitalScalar::FourState(digital_value::real_compare(
                    op, left, right,
                )))
            }),
            CfgValueKind::DigitalIntegerToReal { input, signed } => self.node(id, move |cx| {
                operands::integer_to_real(&cx.ops(), id, input, signed)
            }),
            CfgValueKind::DigitalRealToInteger { input, width } => self.node(id, move |cx| {
                operands::real_to_integer(&cx.ops(), id, input, width)
            }),
            CfgValueKind::DigitalSystemTask { site, args } => self.action(move |cx| {
                let arguments = cx.ops().arguments(&args)?;
                let outcome = cx.environment.system_task(site, &arguments)?;
                cx.define(id, DigitalScalar::Effect)?;
                cx.scratch.call_outputs.push((id, outcome.outputs));
                if outcome.control == DigitalTaskControl::Halt {
                    cx.pending = Pending::Halt(site);
                    return Ok(status::HALT);
                }
                Ok(status::CONTINUE)
            }),
            CfgValueKind::DigitalSystemFunction { site, args } => self.node(id, move |cx| {
                let arguments = cx.ops().arguments(&args)?;
                let outcome = cx.environment.system_function(site, &arguments)?;
                cx.scratch.call_outputs.push((id, outcome.outputs));
                Ok(outcome.value)
            }),
            CfgValueKind::DigitalCallOutput { call, index } => self.node(id, move |cx| {
                cx.scratch
                    .call_outputs
                    .iter()
                    .rev()
                    .find(|(owner, _)| *owner == call)
                    .and_then(|(_, outputs)| outputs.get(index as usize))
                    .cloned()
                    .ok_or(DigitalEvalError::InvalidSystemCall(id))
            }),
            CfgValueKind::DigitalRoutineOutput { index } => self.node(id, move |cx| {
                cx.scratch
                    .routine_outputs
                    .get(index as usize)
                    .cloned()
                    .ok_or(DigitalEvalError::UndefinedValue(id))
            }),
            CfgValueKind::DigitalOverride { site } => self.node(id, move |cx| {
                cx.environment.procedural_override(site)?;
                Ok(DigitalScalar::Effect)
            }),
            CfgValueKind::DigitalRoutineCompleted => self.node(id, move |cx| {
                Ok(DigitalScalar::FourState(FourStateValue::from_u64(
                    1,
                    u64::from(cx.scratch.routine_completed),
                )))
            }),
            CfgValueKind::DigitalUnwinding { scope } => self.node(id, move |cx| {
                let leaving = cx.unwinding == Some(scope);
                if leaving {
                    cx.unwinding = None;
                }
                Ok(DigitalScalar::FourState(FourStateValue::from_u64(
                    1,
                    u64::from(leaving),
                )))
            }),
            CfgValueKind::FrameSlotRead { slot, index } => self.node(id, move |cx| {
                operands::frame_read(&cx.ops(), &cx.slots, id, slot, index)
            }),
            CfgValueKind::FrameSlotWrite { slot, index, value } => self.node(id, move |cx| {
                let Some(slot) = operands::frame_slot(&cx.ops(), slot, index)? else {
                    return Ok(DigitalScalar::Effect);
                };
                let mut value = cx.ops().operand(value)?.into_owned();
                operands::convert_slot(cx.plan, cx.routine, slot, &mut value);
                if cx.depth == 0 {
                    cx.environment.write_fork_slot(slot, &value)?;
                }
                match cx.slots.get_mut(slot as usize) {
                    Some(stored) => *stored = value,
                    None => return Err(DigitalEvalError::UndefinedValue(id)),
                }
                Ok(DigitalScalar::Effect)
            }),
            CfgValueKind::DigitalPure { function, args } => self.node(id, move |cx| {
                operands::pure(&cx.ops(), id, &function, &args)
            }),
            CfgValueKind::DigitalRealToBits { input } => self.node(id, move |cx| {
                let value = cx.ops().real(input)?;
                Ok(DigitalScalar::FourState(FourStateValue::from_u64(
                    64,
                    value.to_bits(),
                )))
            }),
            CfgValueKind::DigitalBitsToReal { input } => {
                self.node(id, move |cx| operands::bits_to_real(&cx.ops(), input))
            }
            CfgValueKind::DigitalRealSelect {
                condition,
                then_value,
                else_value,
            } => self.node(id, move |cx| {
                operands::real_select(&cx.ops(), condition, then_value, else_value)
            }),
            CfgValueKind::DigitalBitwise { op, left, right } => self.node(id, move |cx| {
                let ops = cx.ops();
                let left = ops.four_state(left)?;
                let right = ops.four_state(right)?;
                Ok(DigitalScalar::FourState(digital_value::bitwise(
                    op, &left, &right,
                )))
            }),
            CfgValueKind::DigitalBitwiseNot { input } => self.node(id, move |cx| {
                let input = cx.ops().four_state(input)?.into_owned();
                Ok(DigitalScalar::FourState(digital_value::bitwise_not(&input)))
            }),
            CfgValueKind::DigitalToTwoState { input } => {
                self.node(id, move |cx| operands::to_two_state(&cx.ops(), input))
            }
            CfgValueKind::DigitalLogical { op, left, right } => self.node(id, move |cx| {
                let ops = cx.ops();
                let left = ops.four_state(left)?;
                let right = ops.four_state(right)?;
                Ok(DigitalScalar::FourState(digital_value::logical(
                    op, &left, &right,
                )))
            }),
            CfgValueKind::DigitalLogicalNot { input } => self.node(id, move |cx| {
                let input = cx.ops().four_state(input)?.into_owned();
                Ok(DigitalScalar::FourState(digital_value::logical_not(&input)))
            }),
            CfgValueKind::DigitalEquality {
                left,
                right,
                negate,
                signed,
            } => self.node(id, move |cx| {
                let ops = cx.ops();
                let left = ops.four_state(left)?;
                let right = ops.four_state(right)?;
                Ok(DigitalScalar::FourState(digital_value::equality(
                    &left, &right, negate, signed,
                )))
            }),
            CfgValueKind::DigitalCaseMatch {
                selector,
                label,
                kind,
                signed,
            } => self.node(id, move |cx| {
                let ops = cx.ops();
                let selector = ops.four_state(selector)?;
                let label = ops.four_state(label)?;
                Ok(DigitalScalar::FourState(digital_value::case_match(
                    kind, &selector, &label, signed,
                )))
            }),
            CfgValueKind::DigitalRelational {
                op,
                left,
                right,
                signed,
            } => self.node(id, move |cx| {
                let ops = cx.ops();
                let left = ops.four_state(left)?;
                let right = ops.four_state(right)?;
                Ok(DigitalScalar::FourState(digital_value::relational(
                    op, &left, &right, signed,
                )))
            }),
            CfgValueKind::DigitalArithmetic {
                op,
                left,
                right,
                signed,
            } => self.node(id, move |cx| {
                let ops = cx.ops();
                let left = ops.four_state(left)?;
                let right = ops.four_state(right)?;
                Ok(DigitalScalar::FourState(digital_value::arithmetic(
                    op, &left, &right, signed,
                )))
            }),
            CfgValueKind::DigitalPower {
                base,
                exponent,
                base_signed,
                exponent_signed,
            } => self.node(id, move |cx| {
                let ops = cx.ops();
                let base = ops.four_state(base)?;
                let exponent = ops.four_state(exponent)?;
                Ok(DigitalScalar::FourState(digital_value::power(
                    &base,
                    &exponent,
                    base_signed,
                    exponent_signed,
                )))
            }),
            CfgValueKind::DigitalShift { op, value, count } => self.node(id, move |cx| {
                let ops = cx.ops();
                let value = ops.four_state(value)?;
                let count = ops.four_state(count)?;
                Ok(DigitalScalar::FourState(digital_value::shift(
                    op, &value, &count,
                )))
            }),
            CfgValueKind::DigitalBitSelect {
                input,
                index,
                bounds,
                signed,
            } => self.node(id, move |cx| {
                operands::bit_select(&cx.ops(), input, index, bounds, signed)
            }),
            CfgValueKind::DigitalPackedUpdate {
                input,
                bounds,
                select,
                value,
            } => self.node(id, move |cx| {
                operands::packed_update(&cx.ops(), id, input, bounds, select, value)
            }),
            CfgValueKind::DigitalIndexedPartSelect {
                input,
                base,
                signed,
                bounds,
                width,
                ascending,
                origin,
            } => self.node(id, move |cx| {
                operands::indexed_part_select(
                    &cx.ops(),
                    input,
                    base,
                    signed,
                    bounds,
                    width,
                    ascending,
                    origin,
                )
            }),
            CfgValueKind::DigitalPartSelect {
                input, msb, lsb, ..
            } => self.node(id, move |cx| {
                let input = cx.ops().four_state(input)?.into_owned();
                Ok(DigitalScalar::FourState(digital_value::part_select(
                    &input, msb, lsb,
                )))
            }),
            CfgValueKind::DigitalConcat { parts } => self.node(id, move |cx| {
                let (ops, _, scratch) = cx.split();
                operands::concat(&ops, &parts, &mut scratch.operands)
            }),
            CfgValueKind::DigitalSelect {
                condition,
                then_value,
                else_value,
            } => self.node(id, move |cx| {
                let ops = cx.ops();
                let condition = ops.four_state(condition)?;
                let then_value = ops.four_state(then_value)?;
                let else_value = ops.four_state(else_value)?;
                Ok(DigitalScalar::FourState(digital_value::conditional(
                    &condition,
                    &then_value,
                    &else_value,
                )))
            }),
            CfgValueKind::DigitalBlockingWrite { target, value } => self.node(id, move |cx| {
                let plan = cx.plan;
                let (ops, environment, _) = cx.split();
                operands::blocking_write(plan, environment, &ops, (&target, 0), value)
            }),
            CfgValueKind::DigitalDriverWrite {
                driver,
                target,
                value,
                enable,
            } => self.node(id, move |cx| {
                let plan = cx.plan;
                let (ops, environment, _) = cx.split();
                operands::driver_write(plan, environment, &ops, driver, &target, value, enable)
            }),
            CfgValueKind::DigitalNonblockingWrite {
                target,
                value,
                region,
                wait,
            } => self.node(id, move |cx| {
                let wait = match &wait {
                    Some(wait) => cx.capture_wait(wait)?,
                    None => None,
                };
                let plan = cx.plan;
                let (ops, environment, _) = cx.split();
                operands::nonblocking_write(
                    plan,
                    environment,
                    &ops,
                    (&target, 0),
                    value,
                    region,
                    wait,
                )
            }),
            // A block parameter is defined by the edge that entered its
            // block, so reaching one as an instruction means nothing did.
            CfgValueKind::BlockParameter => {
                self.node(id, move |_| Err(DigitalEvalError::UndefinedValue(id)))
            }
            _ => self.node(id, move |_| Err(DigitalEvalError::AnalogValueInProcess(id))),
        }
    }
}

/// The low `width` bits.
pub(crate) const fn mask(width: u32) -> u64 {
    if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    }
}

/// The values a terminator reads, in the order the interpreter reads them.
fn terminator_reads(terminator: &CfgTerminator) -> Vec<ValueId> {
    match terminator {
        CfgTerminator::Jump { args, .. } => args.clone(),
        CfgTerminator::Branch {
            condition,
            then_args,
            else_args,
            ..
        } => std::iter::once(*condition)
            .chain(then_args.iter().copied())
            .chain(else_args.iter().copied())
            .collect(),
        CfgTerminator::Wait {
            wait, resume_args, ..
        } => {
            let mut reads = wait.operands();
            reads.extend(resume_args);
            reads
        }
        CfgTerminator::Return | CfgTerminator::Unset => Vec::new(),
    }
}

#[test]
fn copy_loop_requires_a_whole_unmodified_signal() {
    let plan = crate::VerilogACompiler::new(crate::CompilerOptions::default())
        .compile_canonical_ir_module(
            "module dut; reg [3:0] a; wire [3:0] plain, inverted; wire narrow;
             assign plain = a; assign inverted = ~a; assign narrow = a[2]; endmodule",
            None,
        )
        .unwrap()
        .digital;
    let copies = plan
        .processes
        .iter()
        .filter_map(|p| copy_loop(&plan, &p.function))
        .collect::<Vec<_>>();
    assert_eq!(copies.len(), 1);
    let copy = copies[0];
    assert_eq!(plan.signal(copy.source).unwrap().name, "a");
    assert_eq!(plan.signal(copy.driver.signal).unwrap().name, "plain");
}
