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
//! blocks are laid out in an order where every edge runs forward, which is
//! the only way bytecode jumps.

use super::Instruction;
use crate::canonical_ir::cfg::is_leaf_kind;
use crate::canonical_ir::{
    BlockId, CfgBinaryOp, CfgFunction, CfgIntegerBitwiseOp, CfgTerminator, CfgUnaryOp,
    CfgValueKind, ValueId,
};
use crate::expr_converter::GROUND_NODE;

/// The code computing `outputs` of `function`, leaving them on the stack in
/// order, or `None` for a function this cannot lower: a loop, or a value
/// outside the slice's vocabulary.
pub(crate) fn lower_pure_cfg(
    function: &CfgFunction,
    outputs: &[ValueId],
) -> Option<Vec<Instruction>> {
    let order = forward_order(function)?;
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
                    pending.push((lowering.jump(), Target::Block(*target)));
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
                pending.push((lowering.jump(), Target::Block(*then_target)));
                pending.push((to_else, Target::Here(lowering.code.len())));
                lowering.pass(*else_target, else_args)?;
                if Some(*else_target) != next {
                    pending.push((lowering.jump(), Target::Block(*else_target)));
                }
            }
            CfgTerminator::Return => {
                if next.is_some() {
                    pending.push((lowering.jump(), Target::End));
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

    /// A jump whose distance is filled in once its target is placed.
    fn jump(&mut self) -> usize {
        self.code.push(Instruction::Jump(0));
        self.code.len() - 1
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

/// The blocks reachable from the entry, each after every block with an edge
/// into it, or `None` for a function with a loop.
fn forward_order(function: &CfgFunction) -> Option<Vec<BlockId>> {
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
    // Depth-first, recording each block once all its successors are done;
    // a successor still open is a back edge.
    let mut state = vec![0_u8; function.blocks.len()];
    let mut postorder = Vec::new();
    let mut stack = vec![(function.entry, successors(function.entry), 0_usize)];
    state[usize::from(function.entry)] = 1;
    while let Some((block, next, at)) = stack.last_mut() {
        if let Some(&successor) = next.get(*at) {
            *at += 1;
            match state[usize::from(successor)] {
                0 => {
                    state[usize::from(successor)] = 1;
                    let following = successors(successor);
                    stack.push((successor, following, 0));
                }
                1 => return None,
                _ => {}
            }
        } else {
            state[usize::from(*block)] = 2;
            postorder.push(*block);
            stack.pop();
        }
    }
    postorder.reverse();
    Some(postorder)
}
