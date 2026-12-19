//! Running rounding-error bounds of the expression operations.
//!
//! Each function here takes an operation's operands, the value the
//! operation returned and each operand's bound `mu`, and returns the bound of
//! the value: `mu` such that the computed value differs from the exact value
//! of the same program on the same inputs by at most `u * mu` to first order,
//! with `u` the unit roundoff (Higham, *Accuracy and Stability of Numerical
//! Algorithms*, 2nd ed., section 3.3). Node voltages, branch currents, time,
//! frequency, temperature, GMIN, literals and parameters are exact inputs,
//! `mu = 0`.
//!
//! The bytecode VM and every compiled backend call these same functions, so
//! a bound is bit for bit the same whichever evaluator ran. Each function
//! evaluates in the order written, with no fused multiply-add.
//!
//! A bound that comes out infinite or NaN means the operation has no finite
//! bound there (an infinite slope, a non-finite operand, or an operation
//! with no rule yet); a caller treats it as no bound at all, never as an
//! infinite one.
//!
//! Each rule is the operation's slope magnitude times its operands' bounds,
//! plus the operation's own rounding: `|r|` for a correctly rounded IEEE
//! operation (`+ - * / sqrt`), `2|r|` for a libm function, which is within
//! one ULP. An operation whose value is piecewise constant (comparisons,
//! logic, steps, `floor` and its kind) has bound 0: rounding can move such a
//! value only by crossing a branch, which no rounding bound describes.
//!
//! A selection (`min`, `max`, `limit`, `uramp`, `u2`) carries the bound of
//! the operand it returned, a constant operand's being 0; where several
//! operands equal the result, the largest of their bounds. A clamp that
//! holds its argument at a finite slope's edge (the guarded logarithm,
//! Xyce's `atanh`) takes the slope at the edge, which covers the argument's
//! exact value on either side of it.

use super::{
    ExpressionDialect, LogarithmDomain, SpiceOp, XYCE_ATANH_EPSILON,
    XYCE_TANH_SATURATION_THRESHOLD, ordered_limit,
};
use crate::Value;

/// A libm function's own rounding, in units of `u`, at value `r`.
#[inline]
fn libm(r: Value) -> Value {
    2.0 * r.abs()
}

/// No finite bound.
const UNBOUNDED: Value = Value::INFINITY;

/// The bound of a one-operand operation `op` that returned `r` at `a`,
/// whose bound is `mu_a`.
pub fn unary_rounding_bound(op: SpiceOp, a: Value, r: Value, mu_a: Value) -> Value {
    match op {
        SpiceOp::Negate | SpiceOp::Abs => mu_a,
        SpiceOp::Not
        | SpiceOp::Trunc
        | SpiceOp::Floor
        | SpiceOp::Ceil
        | SpiceOp::Round
        | SpiceOp::Sign
        | SpiceOp::Stp
        | SpiceOp::Ustep
        | SpiceOp::Eq0
        | SpiceOp::Ne0
        | SpiceOp::Gt0
        | SpiceOp::Lt0
        | SpiceOp::Ge0
        | SpiceOp::Le0 => 0.0,
        SpiceOp::Sqr => (a.abs() * mu_a + a.abs() * mu_a) + r.abs(),
        SpiceOp::Uramp => {
            if a >= 0.0 {
                mu_a
            } else {
                0.0
            }
        }
        SpiceOp::U2 => {
            if (0.0..=1.0).contains(&a) {
                mu_a
            } else {
                0.0
            }
        }
        SpiceOp::Sqrt => {
            if a > 0.0 {
                0.5 * mu_a / r + r.abs()
            } else if mu_a == 0.0 {
                0.0
            } else {
                UNBOUNDED
            }
        }
        SpiceOp::Exp => r.abs() * mu_a + libm(r),
        SpiceOp::LnGuarded | SpiceOp::LnIeee => logarithm(op, a, r, mu_a, 1.0),
        SpiceOp::Log10Guarded | SpiceOp::Log10Ieee => {
            logarithm(op, a, r, mu_a, std::f64::consts::LOG10_E)
        }
        SpiceOp::Sin => a.cos().abs() * mu_a + libm(r),
        SpiceOp::Cos => a.sin().abs() * mu_a + libm(r),
        SpiceOp::Tan => (1.0 + r * r) * mu_a + libm(r),
        SpiceOp::Asin | SpiceOp::Acos => {
            if a.abs() < 1.0 {
                mu_a / (1.0 - a * a).sqrt() + libm(r)
            } else if mu_a == 0.0 {
                libm(r)
            } else {
                UNBOUNDED
            }
        }
        SpiceOp::Atan => mu_a / (1.0 + a * a) + libm(r),
        SpiceOp::Sinh => a.cosh() * mu_a + libm(r),
        SpiceOp::Cosh => a.sinh().abs() * mu_a + libm(r),
        SpiceOp::Tanh => (1.0 - r * r) * mu_a + libm(r),
        SpiceOp::XyceTanh => {
            if a.abs() > XYCE_TANH_SATURATION_THRESHOLD {
                0.0
            } else {
                (1.0 - r * r) * mu_a + libm(r)
            }
        }
        SpiceOp::Asinh => mu_a / (a * a + 1.0).sqrt() + libm(r),
        SpiceOp::Acosh => {
            if a > 1.0 {
                mu_a / (a * a - 1.0).sqrt() + libm(r)
            } else if mu_a == 0.0 {
                libm(r)
            } else {
                UNBOUNDED
            }
        }
        SpiceOp::Atanh => {
            if a.abs() < 1.0 {
                mu_a / (1.0 - a * a) + libm(r)
            } else {
                UNBOUNDED
            }
        }
        SpiceOp::XyceAtanh => {
            let held = a.clamp(XYCE_ATANH_EPSILON - 1.0, 1.0 - XYCE_ATANH_EPSILON);
            mu_a / (1.0 - held * held) + libm(r)
        }
        _ => UNBOUNDED,
    }
}

/// `ln` or `log10` (`scale` is `log10(e)` for the latter), with the slope
/// at the argument the domain gave it.
fn logarithm(op: SpiceOp, a: Value, r: Value, mu_a: Value, scale: Value) -> Value {
    let domain = match op {
        SpiceOp::LnGuarded | SpiceOp::Log10Guarded => LogarithmDomain::Guarded,
        _ => LogarithmDomain::Ieee,
    };
    scale * mu_a / domain.argument(a) + libm(r)
}

/// The bound of a two-operand operation `op` that returned `r` at `(a, b)`,
/// whose bounds are `mu_a` and `mu_b`. `Pow` is [`super::real_pow`] and
/// `Pwrs` the signed-magnitude power; `Min` and `Max` are the two-operand
/// folds the VM applies left to right.
pub fn binary_rounding_bound(
    op: SpiceOp,
    a: Value,
    b: Value,
    r: Value,
    mu_a: Value,
    mu_b: Value,
) -> Value {
    match op {
        SpiceOp::Add | SpiceOp::Subtract => (mu_a + mu_b) + r.abs(),
        SpiceOp::Multiply => (b.abs() * mu_a + a.abs() * mu_b) + r.abs(),
        SpiceOp::Divide => {
            if b != 0.0 {
                (mu_a + r.abs() * mu_b) / b.abs() + r.abs()
            } else if mu_b == 0.0 {
                0.0
            } else {
                UNBOUNDED
            }
        }
        SpiceOp::Modulo => {
            if b != 0.0 {
                mu_a + ((a - r) / b).abs() * mu_b
            } else if mu_b == 0.0 {
                0.0
            } else {
                UNBOUNDED
            }
        }
        SpiceOp::Pow | SpiceOp::Pwrs => power(a, b, r, mu_a, mu_b),
        SpiceOp::Atan2 => {
            let radius = a * a + b * b;
            if radius > 0.0 {
                (b.abs() * mu_a + a.abs() * mu_b) / radius + libm(r)
            } else if mu_a == 0.0 && mu_b == 0.0 {
                libm(r)
            } else {
                UNBOUNDED
            }
        }
        SpiceOp::HspiceSign => {
            if super::ordered_sign(b) == 0.0 {
                0.0
            } else {
                mu_a
            }
        }
        SpiceOp::Less
        | SpiceOp::LessEqual
        | SpiceOp::Greater
        | SpiceOp::GreaterEqual
        | SpiceOp::Equal
        | SpiceOp::NotEqual
        | SpiceOp::And
        | SpiceOp::Or => 0.0,
        SpiceOp::Min | SpiceOp::Max => selected(a, b, r, mu_a, mu_b),
        _ => UNBOUNDED,
    }
}

/// The bound of whichever of `a` and `b` a selection returned as `r`; the
/// larger bound where both are `r`, and the other operand's where one is
/// NaN.
fn selected(a: Value, b: Value, r: Value, mu_a: Value, mu_b: Value) -> Value {
    let from_a = a == r || (a.is_nan() && r.is_nan());
    let from_b = b == r || (b.is_nan() && r.is_nan());
    match (from_a, from_b) {
        (true, true) => mu_a.max(mu_b),
        (true, false) => mu_a,
        (false, true) => mu_b,
        (false, false) => UNBOUNDED,
    }
}

/// `|a|^b` with the sign [`super::real_pow`] or the signed-magnitude power
/// gave `r`: slope `|b·r/a|` along the base and `|r·ln|a||` along the
/// exponent.
fn power(a: Value, b: Value, r: Value, mu_a: Value, mu_b: Value) -> Value {
    if mu_a == 0.0 && mu_b == 0.0 {
        return libm(r);
    }
    if r == 0.0 && a != 0.0 {
        // A negative base under an exponent with no real power: the value
        // is 0 wherever the exponent stays put.
        return if mu_b == 0.0 { 0.0 } else { UNBOUNDED };
    }
    if a == 0.0 {
        return UNBOUNDED;
    }
    let magnitude = a.abs();
    r.abs() * ((b.abs() * mu_a) / magnitude + magnitude.ln().abs() * mu_b) + libm(r)
}

/// The bound of `limit(value, lower, upper)` under `dialect`: the bound of
/// the operand it returned. A non-finite operand the Xyce dialect replaced
/// with its stand-in has no bound.
#[allow(clippy::too_many_arguments)]
pub fn limit_rounding_bound(
    dialect: ExpressionDialect,
    value: Value,
    lower: Value,
    upper: Value,
    mu_value: Value,
    mu_lower: Value,
    mu_upper: Value,
) -> Value {
    if !(value.is_finite() && lower.is_finite() && upper.is_finite()) {
        return UNBOUNDED;
    }
    let (result, _) = ordered_limit(value, lower, upper, dialect);
    [(value, mu_value), (lower, mu_lower), (upper, mu_upper)]
        .into_iter()
        .filter(|&(operand, _)| operand == result)
        .map(|(_, mu)| mu)
        .fold(0.0, Value::max)
}

/// The bound of one trapezoidal `sdt` step, `accepted_integral +
/// 0.5·(accepted_input + input)·dt`, as the VM evaluates it. The accepted
/// integral and input are state, exact inputs; `input` has bound
/// `mu_input`; the step `dt` is the difference of two exact times, so its
/// bound is `|dt|`.
pub fn sdt_rounding_bound(
    accepted_input: Value,
    input: Value,
    dt: Value,
    r: Value,
    mu_input: Value,
) -> Value {
    let sum = accepted_input + input;
    let product = 0.5 * sum * dt;
    ((0.5 * dt.abs()) * (mu_input + 2.0 * sum.abs()) + product.abs()) + r.abs()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The memristor rate below its threshold is 0 exactly, from terms of
    /// about 1e8: its computed value is rounding noise, which the bound
    /// covers, and the bound is the size of those terms.
    #[test]
    fn a_cancelling_rate_is_bounded_by_its_terms() {
        for &v in &[0.124_f64, 0.5, -1.2, 1.599_999] {
            let (k, h, t) = (5.0e7, 2.5e7, 1.6);
            let a = k * v;
            let mu_a = binary_rounding_bound(SpiceOp::Multiply, k, v, a, 0.0, 0.0);
            let up = v + t;
            let mu_up = binary_rounding_bound(SpiceOp::Add, v, t, up, 0.0, 0.0);
            let down = v - t;
            let mu_down = binary_rounding_bound(SpiceOp::Subtract, v, t, down, 0.0, 0.0);
            let (abs_up, abs_down) = (up.abs(), down.abs());
            let width = abs_up - abs_down;
            let mu_width =
                binary_rounding_bound(SpiceOp::Subtract, abs_up, abs_down, width, mu_up, mu_down);
            let b = h * width;
            let mu_b = binary_rounding_bound(SpiceOp::Multiply, h, width, b, 0.0, mu_width);
            let rate = a - b;
            let mu = binary_rounding_bound(SpiceOp::Subtract, a, b, rate, mu_a, mu_b);
            let u = Value::EPSILON / 2.0;
            assert!(
                rate.abs() <= u * mu,
                "rate {rate:e} at {v} beyond u*mu = {:e}",
                u * mu
            );
            assert!(mu > 4.0e7 && mu < 4.0e8, "mu {mu:e} at {v}");
        }
    }

    #[test]
    fn a_selection_carries_the_bound_of_the_operand_it_returned() {
        assert_eq!(
            binary_rounding_bound(SpiceOp::Min, 1.0, 2.0, 1.0, 3.0, 5.0),
            3.0
        );
        assert_eq!(
            binary_rounding_bound(SpiceOp::Max, 1.0, 2.0, 2.0, 3.0, 5.0),
            5.0
        );
        assert_eq!(
            binary_rounding_bound(SpiceOp::Max, 2.0, 2.0, 2.0, 3.0, 5.0),
            5.0
        );
        assert_eq!(
            limit_rounding_bound(ExpressionDialect::Ngspice, 5.0, 0.0, 1.0, 7.0, 2.0, 3.0),
            3.0
        );
        assert_eq!(
            limit_rounding_bound(ExpressionDialect::Ngspice, 0.5, 0.0, 1.0, 7.0, 2.0, 3.0),
            7.0
        );
        assert_eq!(
            limit_rounding_bound(ExpressionDialect::Ngspice, 1.0, 0.0, 1.0, 2.0, 7.0, 3.0),
            3.0
        );
        assert_eq!(unary_rounding_bound(SpiceOp::Uramp, 0.0, 0.0, 4.0), 4.0);
        assert_eq!(unary_rounding_bound(SpiceOp::Uramp, -1.0, 0.0, 4.0), 0.0);
        assert_eq!(
            binary_rounding_bound(SpiceOp::HspiceSign, 0.0, 1.0, 0.0, 4.0, 0.0),
            4.0
        );
    }

    #[test]
    fn an_infinite_slope_has_no_bound() {
        assert!(!unary_rounding_bound(SpiceOp::Sqrt, 0.0, 0.0, 1.0).is_finite());
        assert_eq!(unary_rounding_bound(SpiceOp::Sqrt, 0.0, 0.0, 0.0), 0.0);
        assert!(!binary_rounding_bound(SpiceOp::Divide, 1.0, 0.0, 0.0, 0.0, 1.0).is_finite());
        assert!(!unary_rounding_bound(SpiceOp::Rand, 0.0, 0.0, 0.0).is_finite());
    }
}
