//! Bytecode for a pure slice of the canonical body.
//!
//! A routed model's contributions integrate their own charges (see
//! [`crate::row_charge`]). The rewrite that makes them do so is one function
//! of the canonical CFG ([`crate::canonical_ir::charge::integrate_row_charges`]),
//! and the compiled backends lower the rewritten CFG as they lower any other.
//! The bytecode is lowered from the device IR instead, so it takes the
//! contribution charges, and their derivatives, from that same rewrite, as
//! code this lowers into each contribution's programs.
//!
//! A slice here reads only constants, parameters, node potentials and the
//! temperature, through arithmetic and selection (the row-charge plan admits
//! no other), so the lowering covers exactly those. Each value lives in a
//! local of its own, so a value the slice reads twice is computed once, and
//! each block runs only when the control flow that reached it was taken. The
//! blocks are laid out in reverse postorder, so every edge runs forward but a
//! loop's back edge, which [`Instruction::JumpBack`] takes.

use super::Instruction;
use crate::canonical_ir::cfg::is_leaf_kind;
use crate::canonical_ir::{
    BlockId, CfgBinaryOp, CfgFunction, CfgIntegerBitwiseOp, CfgTerminator, CfgUnaryOp,
    CfgValueKind, ValueId,
};
use crate::expr_converter::GROUND_NODE;

/// The code computing `outputs` of `function`, leaving them on the stack in
/// order, or `None` for a function with a value outside the slice's
/// vocabulary.
pub(crate) fn lower_pure_cfg(
    function: &CfgFunction,
    outputs: &[ValueId],
) -> Option<Vec<Instruction>> {
    let order = block_order(function);
    let mut lowering = Lowering {
        function,
        code: Vec::new(),
        locals: vec![None; function.values.len()],
        next_local: 0,
    };
    // Each block's start, and the jumps that wait for one.
    let mut starts: Vec<Option<usize>> = vec![None; function.blocks.len()];
    let mut pending: Vec<(usize, Target)> = Vec::new();
    for (position, &block) in order.iter().enumerate() {
        starts[usize::from(block)] = Some(lowering.code.len());
        let next = order.get(position + 1).copied();
        let block = function.block(block);
        for instruction in &block.instructions {
            lowering.compute(instruction.result)?;
        }
        match &block.terminator {
            CfgTerminator::Jump { target, args } => {
                lowering.pass(*target, args)?;
                if Some(*target) != next {
                    lowering.jump(*target, &starts, &mut pending);
                }
            }
            CfgTerminator::Branch {
                condition,
                then_target,
                then_args,
                else_target,
                else_args,
            } => {
                lowering.push(*condition)?;
                let to_else = lowering.code.len();
                lowering.code.push(Instruction::JumpIfFalse(0));
                lowering.pass(*then_target, then_args)?;
                lowering.jump(*then_target, &starts, &mut pending);
                pending.push((to_else, Target::Here(lowering.code.len())));
                lowering.pass(*else_target, else_args)?;
                if Some(*else_target) != next {
                    lowering.jump(*else_target, &starts, &mut pending);
                }
            }
            CfgTerminator::Return => {
                if next.is_some() {
                    lowering.code.push(Instruction::Jump(0));
                    pending.push((lowering.code.len() - 1, Target::End));
                }
            }
            CfgTerminator::Wait { .. } | CfgTerminator::Unset => return None,
        }
    }
    let end = lowering.code.len();
    for (at, target) in pending {
        let target = match target {
            Target::Block(block) => starts[usize::from(block)]?,
            Target::Here(position) => position,
            Target::End => end,
        };
        // A jump at `at` resumes at `at + 1 + skip`.
        let skip = target.checked_sub(at + 1)?;
        match &mut lowering.code[at] {
            Instruction::Jump(slot) | Instruction::JumpIfFalse(slot) => *slot = skip,
            _ => return None,
        }
    }
    for &output in outputs {
        lowering.push(output)?;
    }
    Some(lowering.code)
}

enum Target {
    Block(BlockId),
    Here(usize),
    End,
}

struct Lowering<'a> {
    function: &'a CfgFunction,
    code: Vec<Instruction>,
    /// The local each computed value is stored in.
    locals: Vec<Option<usize>>,
    next_local: usize,
}

impl Lowering<'_> {
    fn local(&mut self, value: ValueId) -> usize {
        *self.locals[usize::from(value)].get_or_insert_with(|| {
            self.next_local += 1;
            self.next_local - 1
        })
    }

    /// A jump to `target`: back to a block already placed, or forward by a
    /// distance filled in once it is.
    fn jump(
        &mut self,
        target: BlockId,
        starts: &[Option<usize>],
        pending: &mut Vec<(usize, Target)>,
    ) {
        let at = self.code.len();
        if let Some(start) = starts[usize::from(target)] {
            // A jump at `at` back by `back` resumes at `at + 1 - back`.
            self.code.push(Instruction::JumpBack(at + 1 - start));
        } else {
            self.code.push(Instruction::Jump(0));
            pending.push((at, Target::Block(target)));
        }
    }

    /// Bind `target`'s parameters to `args`, all read before any is written.
    fn pass(&mut self, target: BlockId, args: &[ValueId]) -> Option<()> {
        let params = &self.function.block(target).params;
        if params.len() != args.len() {
            return None;
        }
        for &arg in args {
            self.push(arg)?;
        }
        for &param in params.iter().rev() {
            let local = self.local(param);
            self.code.push(Instruction::StoreLocal(local));
        }
        Some(())
    }

    /// Push `value`: a leaf where it is read, anything else from its local.
    fn push(&mut self, value: ValueId) -> Option<()> {
        let kind = &self.function.value(value).kind;
        if is_leaf_kind(kind) && !matches!(kind, CfgValueKind::BlockParameter) {
            let instruction = self.leaf(kind)?;
            self.code.push(instruction);
            return Some(());
        }
        let local = self.locals[usize::from(value)]?;
        self.code.push(Instruction::LoadLocal(local));
        Some(())
    }

    fn leaf(&self, kind: &CfgValueKind) -> Option<Instruction> {
        Some(match *kind {
            CfgValueKind::RealConstant(value) => Instruction::PushConst(value),
            CfgValueKind::BooleanConstant(value) => {
                Instruction::PushConst(f64::from(u8::from(value)))
            }
            CfgValueKind::IntegerConstant(value) => Instruction::PushConst(f64::from(value)),
            // The plan admits a parameter only as the model's own scalar of
            // the same index.
            CfgValueKind::Parameter(parameter) => Instruction::PushParam(usize::from(parameter)),
            CfgValueKind::ParameterGiven(parameter) => {
                Instruction::PushParamGiven(usize::from(parameter))
            }
            CfgValueKind::PortConnected(port) => {
                Instruction::PushPortConnected(usize::try_from(port).ok()?)
            }
            CfgValueKind::Temperature => Instruction::PushTemperature,
            CfgValueKind::ThermalVoltage => Instruction::PushVt,
            CfgValueKind::ThermalVoltagePerKelvin => Instruction::PushVtPerKelvin,
            CfgValueKind::Multiplicity => Instruction::PushMfactor,
            CfgValueKind::NodePotential(node) => {
                Instruction::PushVoltage(usize::from(node), GROUND_NODE)
            }
            _ => return None,
        })
    }

    /// Compute `value`, an instruction of its block, into its local.
    fn compute(&mut self, value: ValueId) -> Option<()> {
        let kind = &self.function.value(value).kind;
        if is_leaf_kind(kind) {
            // A leaf is pushed where it is read.
            return Some(());
        }
        match kind {
            CfgValueKind::Unary {
                op: CfgUnaryOp::LimitedExpDerivative,
                input,
            } => self.limited_exp_derivative(*input)?,
            CfgValueKind::Unary { op, input } => {
                self.push(*input)?;
                if let Some(instruction) = unary(*op)? {
                    self.code.push(instruction);
                }
            }
            CfgValueKind::Binary { op, left, right } => {
                self.push(*left)?;
                self.push(*right)?;
                self.code.push(binary(*op));
            }
            CfgValueKind::SumProductsDiv { terms, divisor } => {
                for (left, right) in terms {
                    self.push(*left)?;
                    self.push(*right)?;
                }
                self.push(*divisor)?;
                self.code.push(Instruction::SumProductsDiv(terms.len()));
            }
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => {
                self.push(*condition)?;
                self.push(*then_value)?;
                self.push(*else_value)?;
                self.code.push(Instruction::IfElse);
            }
            CfgValueKind::IntegerArithmetic { op, left, right } => {
                self.push(*left)?;
                self.push(*right)?;
                self.code.push(Instruction::IntegerArithmetic(*op));
            }
            CfgValueKind::IntegerBitwise { op, left, right } => {
                self.push(*left)?;
                self.push(*right)?;
                self.code.push(match op {
                    CfgIntegerBitwiseOp::And => Instruction::BitAnd,
                    CfgIntegerBitwiseOp::Or => Instruction::BitOr,
                    CfgIntegerBitwiseOp::Xor => Instruction::BitXor,
                    CfgIntegerBitwiseOp::Shl => Instruction::Shl,
                    CfgIntegerBitwiseOp::Shr => Instruction::Shr,
                });
            }
            CfgValueKind::IntegerBitwiseNot { input } => {
                // `~x` is `x ^ -1` on the signed 32-bit integer.
                self.push(*input)?;
                self.code.push(Instruction::PushConst(-1.0));
                self.code.push(Instruction::BitXor);
            }
            _ => return None,
        }
        let local = self.local(value);
        self.code.push(Instruction::StoreLocal(local));
        Some(())
    }

    /// The clamped exponential's derivative, which the derivative pass
    /// introduces and no instruction spells: the exponential between the
    /// thresholds, zero below and `exp` of the threshold above, as the native
    /// route spells it. Each arm runs only when taken, so an exponential that
    /// overflows in the arm not taken cannot spoil a small-signal program.
    fn limited_exp_derivative(&mut self, input: ValueId) -> Option<()> {
        use rspice_veriloga_runtime::{LIMEXP_MAX, LIMITED_EXP_THRESHOLD};

        self.push(input)?;
        self.code.extend([
            Instruction::PushConst(LIMITED_EXP_THRESHOLD),
            Instruction::Gt,
            Instruction::JumpIfFalse(2),
            Instruction::PushConst(LIMEXP_MAX),
            Instruction::Jump(8),
        ]);
        self.push(input)?;
        self.code.extend([
            Instruction::PushConst(-LIMITED_EXP_THRESHOLD),
            Instruction::Lt,
            Instruction::JumpIfFalse(2),
            Instruction::PushConst(0.0),
            Instruction::Jump(2),
        ]);
        self.push(input)?;
        self.code.push(Instruction::Exp);
        Some(())
    }
}

/// The instruction applying `op`, `Some(None)` for one that keeps its
/// operand's value, and `None` for one bytecode does not spell.
fn unary(op: CfgUnaryOp) -> Option<Option<Instruction>> {
    Some(Some(match op {
        CfgUnaryOp::FreezeDerivative => return Some(None),
        CfgUnaryOp::Neg => Instruction::Neg,
        CfgUnaryOp::Not => Instruction::Not,
        CfgUnaryOp::Exp => Instruction::Exp,
        CfgUnaryOp::LimExp => Instruction::Limexp,
        CfgUnaryOp::LimitedExp => Instruction::LimitedExp,
        // Spelled out by `Lowering::limited_exp_derivative`.
        CfgUnaryOp::LimitedExpDerivative => return None,
        CfgUnaryOp::Ln => Instruction::Log,
        CfgUnaryOp::Log10 => Instruction::Log10,
        CfgUnaryOp::Sqrt => Instruction::Sqrt,
        CfgUnaryOp::Abs => Instruction::Abs,
        CfgUnaryOp::Sin => Instruction::Sin,
        CfgUnaryOp::Cos => Instruction::Cos,
        CfgUnaryOp::Tan => Instruction::Tan,
        CfgUnaryOp::Sinh => Instruction::Sinh,
        CfgUnaryOp::Cosh => Instruction::Cosh,
        CfgUnaryOp::Tanh => Instruction::Tanh,
        CfgUnaryOp::Asin => Instruction::Asin,
        CfgUnaryOp::Acos => Instruction::Acos,
        CfgUnaryOp::Atan => Instruction::Atan,
        CfgUnaryOp::Asinh => Instruction::Asinh,
        CfgUnaryOp::Acosh => Instruction::Acosh,
        CfgUnaryOp::Atanh => Instruction::Atanh,
        CfgUnaryOp::ExpM1 => Instruction::ExpM1,
        CfgUnaryOp::Ln1p => Instruction::Ln1p,
        CfgUnaryOp::Floor => Instruction::Floor,
        CfgUnaryOp::Ceil => Instruction::Ceil,
    }))
}

fn binary(op: CfgBinaryOp) -> Instruction {
    match op {
        CfgBinaryOp::Add => Instruction::Add,
        CfgBinaryOp::Sub => Instruction::Sub,
        CfgBinaryOp::Mul => Instruction::Mul,
        CfgBinaryOp::Div => Instruction::Div,
        CfgBinaryOp::Mod => Instruction::Mod,
        CfgBinaryOp::RemainderQuotient => Instruction::RemainderQuotient,
        CfgBinaryOp::ExpTail => Instruction::ExpTail,
        CfgBinaryOp::Pow => Instruction::Pow,
        CfgBinaryOp::Min => Instruction::Min,
        CfgBinaryOp::Max => Instruction::Max,
        CfgBinaryOp::Hypot => Instruction::Hypot,
        CfgBinaryOp::Atan2 => Instruction::Atan2,
        CfgBinaryOp::Eq => Instruction::Eq,
        CfgBinaryOp::Ne => Instruction::Ne,
        CfgBinaryOp::Lt => Instruction::Lt,
        CfgBinaryOp::Le => Instruction::Le,
        CfgBinaryOp::Gt => Instruction::Gt,
        CfgBinaryOp::Ge => Instruction::Ge,
        CfgBinaryOp::And => Instruction::And,
        CfgBinaryOp::Or => Instruction::Or,
        CfgBinaryOp::CheckedValue => Instruction::CheckedValue,
        CfgBinaryOp::DiscreteValue => Instruction::DiscreteValue,
    }
}

/// The blocks reachable from the entry in reverse postorder: each after
/// every block with an edge into it, except the block whose edge closes a
/// loop.
fn block_order(function: &CfgFunction) -> Vec<BlockId> {
    let successors = |block: BlockId| -> Vec<BlockId> {
        match &function.block(block).terminator {
            CfgTerminator::Jump { target, .. } => vec![*target],
            CfgTerminator::Branch {
                then_target,
                else_target,
                ..
            } => vec![*then_target, *else_target],
            _ => Vec::new(),
        }
    };
    // Depth-first, recording each block once all its successors are done; a
    // successor already seen, still open or not, is not entered again.
    let mut seen = vec![false; function.blocks.len()];
    let mut postorder = Vec::new();
    let mut stack = vec![(function.entry, successors(function.entry), 0_usize)];
    seen[usize::from(function.entry)] = true;
    while let Some((block, next, at)) = stack.last_mut() {
        if let Some(&successor) = next.get(*at) {
            *at += 1;
            if !seen[usize::from(successor)] {
                seen[usize::from(successor)] = true;
                let following = successors(successor);
                stack.push((successor, following, 0));
            }
        } else {
            postorder.push(*block);
            stack.pop();
        }
    }
    postorder.reverse();
    postorder
}
