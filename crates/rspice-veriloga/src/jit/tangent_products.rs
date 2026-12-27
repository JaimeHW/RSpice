//! A first-order Jacobian is affine in operator actions. A Jacobian of
//! `ddx` can multiply two such actions (or an action and a solver seed).
//! Publish just those products to the AC tape, on both executable routes.

use super::expr::{NativeOp, native_op_stack_effect};
use crate::derivative_rules::SHADOW_MARKER;
use crate::small_signal::Product;
use smol_str::SmolStr;

/// One descriptor for both machine and browser helpers. The operand counts
/// are distinct, since a marked sum has at least one product and a divisor.
pub(crate) fn from_count(n: usize) -> Option<Product> {
    match n {
        1 => Some(Product::Square),
        2 => Some(Product::Multiply),
        4 => Some(Product::Ratio),
        n if n % 2 == 1 => Some(Product::Sum(n / 2)),
        _ => None,
    }
}

/// Shared by the native and browser helper ABIs.
#[cfg(any(feature = "native", target_arch = "wasm32", test))]
pub(crate) fn compare(code: usize, left: f64, right: f64) -> Option<f64> {
    use super::expr::{CompareOp::*, constant_compare};
    let op = *[Gt, Lt, Ge, Le, Eq, Ne].get(code)?;
    Some(u8::from(constant_compare(op, left, right)).into())
}

/// Return whether this result can carry a solver direction. Source ddx
/// readbacks are frozen values, unlike their further derivatives.
pub(super) fn mark(
    op: &mut NativeOp,
    variables: &[SmolStr],
    tangent: impl Fn(usize) -> bool,
) -> bool {
    use NativeOp::*;
    let product = match *op {
        LoadVariable(i) | LoadVariableDyn { base: i, .. } => {
            return variables.get(i).is_some_and(|name| {
                name == crate::ir::CUT_PROBE
                    || name == crate::ir::NOISE_PROBE
                    || name.contains(SHADOW_MARKER)
            });
        }
        DdtDerivativeState(_)
        | IdtDerivativeState(_)
        | IdtModDerivativeState(_)
        | IdtJacobian
        | FramedDerivative { .. }
        | LaplaceStateDerivative(_)
        | ZiStateDerivative(_)
        | AbsDelayStateDerivative(_)
        | AbsDelayStateDerivativeMax(_)
        | AbsDelayStateMixedDerivative(_)
        | AbsDelayStateMixedDerivativeMax(_)
        | TangentProduct(_) => return true,
        // A quotient may choose reciprocal powers of two to scale a tiny
        // tangent. A seed can change that test and break the cancellation.
        Compare(kind) if tangent(0) || tangent(1) => {
            *op = TangentCompare(kind);
            return false;
        }
        CheckedValue | Compare(_) | TangentCompare(_) | CompareConst(..) | Logical(_)
        | LogicalConst(..) => {
            return false;
        }
        CheckedTangent | DiscreteValue => return tangent(1),
        IfElse => return tangent(1) || tangent(2),
        Mul if tangent(0) && tangent(1) => Product::Multiply,
        Square if tangent(0) => Product::Square,
        ProductRatio if tangent(0) && tangent(1) => Product::Ratio,
        SumProductsDiv(n) if (0..n).any(|i| tangent(i * 2) && tangent(i * 2 + 1)) => {
            Product::Sum(n)
        }
        _ => return (0..native_op_stack_effect(op).0).any(tangent),
    };
    *op = TangentProduct(product);
    true
}

/// The postfix lift has already validated these stack effects.
pub(super) fn mark_postfix(ops: &mut [NativeOp], variables: &[SmolStr]) {
    let mut stack = Vec::new();
    let mut saved = Vec::new();
    for op in ops {
        let (pops, pushes) = native_op_stack_effect(op);
        let start = stack.len() - pops;
        let marked = match *op {
            NativeOp::SaveTop => {
                saved.push(stack[start]);
                stack[start]
            }
            NativeOp::Recall(distance) => saved[saved.len() - distance],
            _ => mark(op, variables, |i| stack[start + i]),
        };
        stack.truncate(start);
        stack.resize(start + pushes, marked);
    }
}
