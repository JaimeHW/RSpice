//! Scalar math shared by JIT constant folding and the small-signal
//! gain analysis. Keep both on the runtime's portable operations.

use super::Instruction;
use rspice_veriloga_runtime::PortableMath as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnaryMathOp {
    Exp,
    Log,
    Log10,
    Sin,
    Cos,
    Tan,
    Sinh,
    Cosh,
    Tanh,
    Asinh,
    Acosh,
    Atanh,
    Limexp,
    LimitedExp,
    Asin,
    Acos,
    Atan,
    Floor,
    Ceil,
    ExpM1,
    Ln1p,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinaryMathOp {
    Pow,
    Atan2,
    Hypot,
    Mod,
    RemainderQuotient,
    ExpTail,
}

pub(crate) fn unary_math_op(instruction: &Instruction) -> Option<UnaryMathOp> {
    Some(match instruction {
        Instruction::Exp => UnaryMathOp::Exp,
        Instruction::Log => UnaryMathOp::Log,
        Instruction::Log10 => UnaryMathOp::Log10,
        Instruction::Sin => UnaryMathOp::Sin,
        Instruction::Cos => UnaryMathOp::Cos,
        Instruction::Tan => UnaryMathOp::Tan,
        Instruction::Sinh => UnaryMathOp::Sinh,
        Instruction::Cosh => UnaryMathOp::Cosh,
        Instruction::Tanh => UnaryMathOp::Tanh,
        Instruction::Limexp => UnaryMathOp::Limexp,
        Instruction::LimitedExp => UnaryMathOp::LimitedExp,
        Instruction::Asin => UnaryMathOp::Asin,
        Instruction::Acos => UnaryMathOp::Acos,
        Instruction::Atan => UnaryMathOp::Atan,
        Instruction::Asinh => UnaryMathOp::Asinh,
        Instruction::Acosh => UnaryMathOp::Acosh,
        Instruction::Atanh => UnaryMathOp::Atanh,
        Instruction::ExpM1 => UnaryMathOp::ExpM1,
        Instruction::Ln1p => UnaryMathOp::Ln1p,
        Instruction::Floor => UnaryMathOp::Floor,
        Instruction::Ceil => UnaryMathOp::Ceil,
        _ => return None,
    })
}

pub(crate) fn binary_math_op(instruction: &Instruction) -> Option<BinaryMathOp> {
    Some(match instruction {
        Instruction::Pow | Instruction::FnPow => BinaryMathOp::Pow,
        Instruction::Atan2 => BinaryMathOp::Atan2,
        Instruction::Hypot => BinaryMathOp::Hypot,
        Instruction::Mod => BinaryMathOp::Mod,
        Instruction::RemainderQuotient => BinaryMathOp::RemainderQuotient,
        Instruction::ExpTail => BinaryMathOp::ExpTail,
        _ => return None,
    })
}

pub(crate) fn constant_unary_math(op: UnaryMathOp, value: f64) -> f64 {
    match op {
        UnaryMathOp::Exp => value.va_exp(),
        UnaryMathOp::Log => value.va_ln(),
        UnaryMathOp::Log10 => value.va_log10(),
        UnaryMathOp::Sin => value.va_sin(),
        UnaryMathOp::Cos => value.va_cos(),
        UnaryMathOp::Tan => value.va_tan(),
        UnaryMathOp::Sinh => value.va_sinh(),
        UnaryMathOp::Cosh => value.va_cosh(),
        UnaryMathOp::Tanh => value.va_tanh(),
        UnaryMathOp::Asinh => value.va_asinh(),
        UnaryMathOp::Acosh => value.va_acosh(),
        UnaryMathOp::Atanh => value.va_atanh(),
        UnaryMathOp::ExpM1 => value.va_exp_m1(),
        UnaryMathOp::Ln1p => value.va_ln_1p(),
        UnaryMathOp::Limexp => rspice_veriloga_runtime::rspice_limexp(value),
        UnaryMathOp::LimitedExp => rspice_veriloga_runtime::rspice_limited_exp(value),
        UnaryMathOp::Asin => value.va_asin(),
        UnaryMathOp::Acos => value.va_acos(),
        UnaryMathOp::Atan => value.va_atan(),
        UnaryMathOp::Floor => value.floor(),
        UnaryMathOp::Ceil => value.ceil(),
    }
}

pub(crate) fn constant_binary_math(op: BinaryMathOp, left: f64, right: f64) -> f64 {
    match op {
        BinaryMathOp::Pow => left.va_powf(right),
        BinaryMathOp::Atan2 => left.va_atan2(right),
        BinaryMathOp::Hypot => left.va_hypot(right),
        BinaryMathOp::Mod => left % right,
        BinaryMathOp::ExpTail => crate::derivative_rules::exp_tail(left, right),
        BinaryMathOp::RemainderQuotient => {
            rspice_veriloga_runtime::arithmetic::remainder_quotient(left, right)
        }
    }
}
