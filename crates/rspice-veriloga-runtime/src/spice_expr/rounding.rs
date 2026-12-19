//! Running rounding-error bounds of the expression operations.
//!
//! Each function here takes an operation's computed operands, the value the
//! operation returned and each operand's bound `mu`, and returns the bound of
//! the value. If every operand is within `u * mu` of its exact value (`u` the
//! unit roundoff), the returned value is within `u * mu` of the operation's
//! exact value at the exact operands (Higham, *Accuracy and Stability of
//! Numerical Algorithms*, 2nd ed., section 3.3). Node voltages, branch
//! currents, time, frequency, temperature, GMIN, literals and parameters are
//! exact inputs, `mu = 0`, so the bounds compose over a program.
//!
//! The bound is rigorous apart from three things left to the caller, which
//! [`rounding_bound_inflation`] covers: each rule writes the result's own
//! rounding as `|r|` where the exact statement is `|r| / (1 - u)`, it uses
//! the computed slope or quotient where the exact one may differ by a few
//! `u`, and the rule itself is evaluated in floating point. Each of those is
//! a relative error of at most [`ROUNDING_BOUND_STEP_ULPS`] units of `u` per
//! instruction. Underflow is excluded: its absolute error, at most `2^-1075`
//! per operation, is far below any absolute tolerance the bound is added to.
//!
//! The bytecode VM and every compiled backend call these same functions, so
//! a bound is bit for bit the same whichever evaluator ran. Each function
//! evaluates in the order written, with no fused multiply-add.
//!
//! A bound that comes out infinite or NaN means the operation has no finite
//! bound there (an unbounded slope near the operand, a non-finite operand,
//! or an operation with no rule yet); a caller treats it as no bound at all,
//! never as an infinite one.
//!
//! The rules:
//! - `+ - * /` and `sqrt` are correctly rounded, so each adds `|r|`. A
//!   product adds the second-order term `u * mu_a * mu_b`, and a quotient
//!   divides by the smallest the divisor can be, `|b| - u * mu_b`.
//! - A libm function is assumed within [`LIBM_ULPS`] units in the last place
//!   (one unit is at most `2u|r|`), and its argument's error moves the value
//!   by at most the largest slope over the interval the exact argument lies
//!   in (the mean value theorem). That interval is widened outward by a unit
//!   in the last place at each end, so it contains the exact argument
//!   whatever the rounding of its endpoints.
//! - An operation whose value is piecewise constant (comparisons, logic,
//!   steps, `floor` and its kind) has bound 0, and a conditional carries the
//!   bound of the branch it took: the program's own discontinuities are not
//!   rounding, and no rounding bound describes a crossing of them.
//! - A continuous selection (`min`, `max`, `limit`, `uramp`, `u2`) is
//!   1-Lipschitz in its operands, so it carries the bound of the operand it
//!   returned, or the largest bound of any operand the selection could have
//!   returned instead at the exact operands.

use super::{
    ExpressionDialect, LogarithmDomain, SpiceOp, XYCE_ATANH_EPSILON,
    XYCE_TANH_SATURATION_THRESHOLD, negative_base_sign, ordered_limit, ordered_sign,
};
use crate::Value;

/// The unit roundoff of `Value`.
const U: Value = Value::EPSILON / 2.0;

/// The error, in units in the last place, assumed of every libm function.
///
/// The VM and the native compiled kernels evaluate these functions through
/// [`SpiceOp::eval`] (the kernels' `extern "C"` helpers call it too), which
/// calls Rust's `f64` methods, and those call the platform's libm: the
/// Microsoft UCRT on Windows, the GNU C library on Linux, Apple's libm on
/// macOS. On `wasm32` (the browser build, and the kernels compiled to wasm
/// inside it) the standard library takes them from `compiler_builtins`, the
/// `libm` crate's port of musl. None of these documents a bound on its
/// error. 9 ulp is the largest error the GNU C library's math test suite
/// accepts, the one documented figure: an acceptance threshold, not a
/// proven bound.
pub const LIBM_ULPS: Value = 9.0;

/// The relative error, in units of `u`, an instruction's rule can leave out
/// of its bound: the `1/(1 - 2·LIBM_ULPS·u)` between a libm result and the
/// function's exact value at the computed argument (`2·LIBM_ULPS`), a slope
/// that is itself a libm function of a libm function or a product of two
/// (`2·2·LIBM_ULPS`), and the rule's at most eight correctly rounded
/// operations: `18 + 36 + 8 = 62 <= 64`.
pub const ROUNDING_BOUND_STEP_ULPS: Value = 64.0;

/// The factor that makes a bound computed by these rules over `steps`
/// instructions, and summed with `extra_operations` more correctly rounded
/// operations, a rigorous one: `1 / (1 - k·u)` with `k` the units of `u`
/// all of them can leave out, which bounds the product of the `(1 + δ)`
/// factors (Higham, Lemma 3.1). `None` when `k·u` reaches one half and the
/// lemma gives nothing useful.
pub fn rounding_bound_inflation(steps: usize, extra_operations: usize) -> Option<Value> {
    let units = ROUNDING_BOUND_STEP_ULPS * steps as Value + extra_operations as Value;
    let leftover = units * U;
    (leftover < 0.5).then(|| 1.0 / (1.0 - leftover))
}

/// A libm function's own error, in units of `u`, at value `r`.
#[inline]
fn libm(r: Value) -> Value {
    2.0 * LIBM_ULPS * r.abs()
}

/// No finite bound.
const UNBOUNDED: Value = Value::INFINITY;

/// The interval the exact value of an operand computed as `a` with bound `mu`
/// lies in.
#[inline]
fn widened(a: Value, mu: Value) -> (Value, Value) {
    let width = U * mu;
    ((a - width).next_down(), (a + width).next_up())
}

/// The least and greatest magnitude over `[lo, hi]`.
#[inline]
fn magnitudes(lo: Value, hi: Value) -> (Value, Value) {
    let largest = lo.abs().max(hi.abs());
    if lo <= 0.0 && hi >= 0.0 {
        (0.0, largest)
    } else {
        (lo.abs().min(hi.abs()), largest)
    }
}

/// `(1 - m)(1 + m)`, which is `1 - m²` without the cancellation near
/// `|m| = 1` (`1 - m` is exact there).
#[inline]
fn one_minus_square(m: Value) -> Value {
    (1.0 - m) * (1.0 + m)
}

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
        SpiceOp::Sqr => ((a.abs() * mu_a + a.abs() * mu_a) + r.abs()) + (U * mu_a) * mu_a,
        SpiceOp::Uramp => {
            let (_, hi) = widened(a, mu_a);
            if hi >= 0.0 { mu_a } else { 0.0 }
        }
        SpiceOp::U2 => {
            let (lo, hi) = widened(a, mu_a);
            if hi >= 0.0 && lo <= 1.0 { mu_a } else { 0.0 }
        }
        SpiceOp::Sqrt => {
            if mu_a == 0.0 {
                return r.abs();
            }
            let (lo, hi) = widened(a, mu_a);
            let slope = if hi <= 0.0 {
                0.0
            } else if lo > 0.0 {
                0.5 / lo.sqrt()
            } else {
                UNBOUNDED
            };
            slope * mu_a + r.abs()
        }
        SpiceOp::XyceTanh => {
            let held = a.abs() > XYCE_TANH_SATURATION_THRESHOLD;
            let own = if held { 0.0 } else { libm(r) };
            if mu_a == 0.0 {
                return own;
            }
            let (lo, hi) = widened(a, mu_a);
            let saturated =
                lo > XYCE_TANH_SATURATION_THRESHOLD || hi < -XYCE_TANH_SATURATION_THRESHOLD;
            let slope = if saturated {
                0.0
            } else {
                let cosh = magnitudes(lo, hi).0.cosh();
                1.0 / (cosh * cosh)
            };
            slope * mu_a + own
        }
        SpiceOp::Exp
        | SpiceOp::LnGuarded
        | SpiceOp::LnIeee
        | SpiceOp::Log10Guarded
        | SpiceOp::Log10Ieee
        | SpiceOp::Sin
        | SpiceOp::Cos
        | SpiceOp::Tan
        | SpiceOp::Asin
        | SpiceOp::Acos
        | SpiceOp::Atan
        | SpiceOp::Sinh
        | SpiceOp::Cosh
        | SpiceOp::Tanh
        | SpiceOp::Asinh
        | SpiceOp::Acosh
        | SpiceOp::Atanh
        | SpiceOp::XyceAtanh => {
            let own = libm(r);
            if mu_a == 0.0 {
                return own;
            }
            library_slope(op, a, mu_a) * mu_a + own
        }
        _ => UNBOUNDED,
    }
}

/// The largest slope of the libm function `op` over the interval the exact
/// argument of `a`, bound `mu_a`, lies in.
fn library_slope(op: SpiceOp, a: Value, mu_a: Value) -> Value {
    let (lo, hi) = widened(a, mu_a);
    let (least, largest) = magnitudes(lo, hi);
    match op {
        SpiceOp::Exp => hi.exp(),
        SpiceOp::LnGuarded | SpiceOp::LnIeee => logarithm_slope(op, lo, hi, 1.0),
        SpiceOp::Log10Guarded | SpiceOp::Log10Ieee => {
            logarithm_slope(op, lo, hi, std::f64::consts::LOG10_E)
        }
        // |cos| and |sin| are 1-Lipschitz.
        SpiceOp::Sin => (a.cos().abs() + (hi - lo)).min(1.0),
        SpiceOp::Cos => (a.sin().abs() + (hi - lo)).min(1.0),
        SpiceOp::Tan => {
            // Increasing on each branch, so a pole between the ends shows as
            // a decrease; an interval of a radian or more may hold a period.
            let (low, high) = (lo.tan(), hi.tan());
            if hi - lo < 1.0 && high >= low {
                1.0 + (low * low).max(high * high)
            } else {
                UNBOUNDED
            }
        }
        // The argument is clamped to [-1, 1] first.
        SpiceOp::Asin | SpiceOp::Acos => {
            if least >= 1.0 {
                0.0
            } else if largest < 1.0 {
                1.0 / one_minus_square(largest).sqrt()
            } else {
                UNBOUNDED
            }
        }
        SpiceOp::Atan => 1.0 / (1.0 + least * least),
        SpiceOp::Sinh => largest.cosh(),
        SpiceOp::Cosh => largest.sinh(),
        SpiceOp::Tanh => {
            let cosh = least.cosh();
            1.0 / (cosh * cosh)
        }
        SpiceOp::Asinh => 1.0 / (1.0 + least * least).sqrt(),
        SpiceOp::Acosh => {
            if lo > 1.0 {
                1.0 / ((lo - 1.0) * (lo + 1.0)).sqrt()
            } else {
                UNBOUNDED
            }
        }
        SpiceOp::Atanh => {
            if largest < 1.0 {
                1.0 / one_minus_square(largest)
            } else {
                UNBOUNDED
            }
        }
        SpiceOp::XyceAtanh => {
            let edge = 1.0 - XYCE_ATANH_EPSILON;
            if least >= edge {
                0.0
            } else {
                1.0 / one_minus_square(largest.min(edge))
            }
        }
        _ => UNBOUNDED,
    }
}

/// The largest slope of `ln` or `log10` (`scale` is `log10(e)` for the
/// latter) over `[lo, hi]`, after the domain raised the argument: 0 where
/// the guard holds the whole interval, none where the exact argument may be
/// negative under the IEEE domain.
fn logarithm_slope(op: SpiceOp, lo: Value, hi: Value, scale: Value) -> Value {
    let domain = match op {
        SpiceOp::LnGuarded | SpiceOp::Log10Guarded => LogarithmDomain::Guarded,
        _ => LogarithmDomain::Ieee,
    };
    let (low, high) = (domain.argument(lo), domain.argument(hi));
    if low.is_nan() || low <= 0.0 {
        UNBOUNDED
    } else if high == low {
        0.0
    } else {
        scale / low
    }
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
        SpiceOp::Multiply => ((b.abs() * mu_a + a.abs() * mu_b) + r.abs()) + (U * mu_a) * mu_b,
        SpiceOp::Divide => {
            if b == 0.0 {
                return if mu_b == 0.0 { 0.0 } else { UNBOUNDED };
            }
            let divisor = b.abs() - U * mu_b;
            if divisor > 0.0 {
                (mu_a + r.abs() * mu_b) / divisor + r.abs()
            } else {
                UNBOUNDED
            }
        }
        // The remainder is exact; its integer quotient is a branch.
        SpiceOp::Modulo => {
            if b == 0.0 {
                return if mu_b == 0.0 { 0.0 } else { UNBOUNDED };
            }
            mu_a + ((a - r) / b).abs() * mu_b
        }
        SpiceOp::Pow => power(a, b, r, mu_a, mu_b, false),
        SpiceOp::Pwrs => power(a, b, r, mu_a, mu_b, true),
        SpiceOp::Atan2 => {
            let own = libm(r);
            if mu_a == 0.0 && mu_b == 0.0 {
                return own;
            }
            let (a_low, a_high) = widened(a, mu_a);
            let (b_low, b_high) = widened(b, mu_b);
            let (a_least, a_largest) = magnitudes(a_low, a_high);
            let (b_least, b_largest) = magnitudes(b_low, b_high);
            let radius = a_least * a_least + b_least * b_least;
            if radius > 0.0 {
                (b_largest * mu_a + a_largest * mu_b) / radius + own
            } else {
                UNBOUNDED
            }
        }
        SpiceOp::HspiceSign => {
            if ordered_sign(b) == 0.0 {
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
        SpiceOp::Min | SpiceOp::Max => selected(r, &[(a, mu_a), (b, mu_b)]),
        _ => UNBOUNDED,
    }
}

/// The bound of a continuous selection that returned `r` from `operands`:
/// the bound of the operand equal to `r`, or the largest bound of any
/// operand whose exact value could be the selection's instead, which is
/// within the two operands' bounds of `r`. The test allows twice that
/// distance, so its own rounding cannot drop an operand that belongs. No
/// operand equal to `r` (a NaN) has no bound.
fn selected(r: Value, operands: &[(Value, Value)]) -> Value {
    let Some(returned) = operands
        .iter()
        .filter(|&&(value, _)| value == r)
        .map(|&(_, mu)| mu)
        .reduce(Value::max)
    else {
        return UNBOUNDED;
    };
    operands
        .iter()
        .filter(|&&(value, mu)| (value - r).abs() <= 2.0 * U * (mu + returned))
        .map(|&(_, mu)| mu)
        .fold(returned, Value::max)
}

/// `|a|^b`, signed as [`super::real_pow`] or (`signed`) the signed-magnitude
/// power signs it, which returned `r`. The slopes `|β|·ξ^(β-1)` along the
/// base and `ξ^β·|ln ξ|` along the exponent are largest at a corner of the
/// box the exact operands lie in: each factor is monotone in each variable.
fn power(a: Value, b: Value, r: Value, mu_a: Value, mu_b: Value, signed: bool) -> Value {
    let own = libm(r);
    if mu_a == 0.0 && mu_b == 0.0 {
        return own;
    }
    if a < 0.0 && !signed {
        if mu_b != 0.0 {
            // The exponent's class (integer, odd root, other) picks the
            // sign, and any perturbation of it changes class.
            return UNBOUNDED;
        }
        if negative_base_sign(b) == 0.0 {
            // No real power: the value is 0 whatever the base.
            return 0.0;
        }
    }
    let magnitude = a.abs();
    let (base_low, base_high) = if mu_a == 0.0 {
        (magnitude, magnitude)
    } else {
        widened(magnitude, mu_a)
    };
    let (exponent_low, exponent_high) = if mu_b == 0.0 {
        (b, b)
    } else {
        widened(b, mu_b)
    };
    if base_low <= 0.0 {
        return if magnitude == 0.0 && mu_a == 0.0 && exponent_low > 0.0 {
            // 0^β is 0 for every β the exponent can be.
            0.0
        } else {
            UNBOUNDED
        };
    }
    let mut power = 0.0;
    let mut reduced = 0.0;
    for base in [base_low, base_high] {
        for exponent in [exponent_low, exponent_high] {
            power = Value::max(power, base.powf(exponent));
            reduced = Value::max(reduced, base.powf(exponent - 1.0));
        }
    }
    let exponent_largest = exponent_low.abs().max(exponent_high.abs());
    let logarithm_largest = base_low.ln().abs().max(base_high.ln().abs());
    ((exponent_largest * reduced) * mu_a + (power * logarithm_largest) * mu_b) + own
}

/// The bound of `limit(value, lower, upper)` under `dialect`. Non-finite
/// operands, which the Xyce dialect replaces with a stand-in, have no bound.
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
    selected(
        result,
        &[(value, mu_value), (lower, mu_lower), (upper, mu_upper)],
    )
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
    let mu_sum = mu_input + sum.abs();
    let product = 0.5 * sum * dt;
    ((0.5 * dt.abs()) * ((mu_sum + sum.abs()) + U * mu_sum) + product.abs()) + r.abs()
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
            assert!(
                rate.abs() <= U * mu,
                "rate {rate:e} at {v} beyond u*mu = {:e}",
                U * mu
            );
            assert!(mu > 4.0e7 && mu < 4.0e8, "mu {mu:e} at {v}");
        }
    }

    /// A product of two values that cancelled to exactly zero still carries
    /// the product of their bounds.
    #[test]
    fn a_product_of_noise_carries_the_product_of_the_bounds() {
        let mu = binary_rounding_bound(SpiceOp::Multiply, 0.0, 0.0, 0.0, 3.0, 5.0);
        assert_eq!(mu, U * 15.0);
    }

    #[test]
    fn a_selection_carries_the_bound_of_every_operand_it_could_return() {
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
        let close = 1.0 + 4.0 * Value::EPSILON;
        assert_eq!(
            binary_rounding_bound(SpiceOp::Min, 1.0, close, 1.0, 3.0, 5.0),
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

    /// A libm function's bound covers its value at every argument in the
    /// interval the exact argument lies in.
    #[test]
    fn a_function_bound_covers_its_value_across_the_argument_interval() {
        type Case = (SpiceOp, fn(Value) -> Value, Value);
        let cases: &[Case] = &[
            (SpiceOp::Exp, Value::exp, 3.0),
            (SpiceOp::LnGuarded, Value::ln, 0.25),
            (SpiceOp::Sin, Value::sin, 1.2),
            (SpiceOp::Cos, Value::cos, 0.4),
            (SpiceOp::Tan, Value::tan, 1.5),
            (SpiceOp::Atan, Value::atan, -0.3),
            (SpiceOp::Sinh, Value::sinh, 2.0),
            (SpiceOp::Cosh, Value::cosh, -2.0),
            (SpiceOp::Tanh, Value::tanh, 0.7),
            (SpiceOp::Asinh, Value::asinh, 5.0),
            (SpiceOp::Acosh, Value::acosh, 1.5),
            (SpiceOp::Atanh, Value::atanh, 0.9),
            (SpiceOp::Asin, Value::asin, 0.99),
        ];
        let mu_a = 1.0e10;
        for &(op, f, a) in cases {
            let r = f(a);
            let mu = unary_rounding_bound(op, a, r, mu_a);
            let width = U * mu_a;
            for step in -8..=8 {
                let exact = a + width * Value::from(step) / 8.0;
                assert!(
                    (f(exact) - r).abs() <= U * mu,
                    "{op:?} at {a}: f({exact}) moves {:e} beyond u*mu {:e}",
                    (f(exact) - r).abs(),
                    U * mu
                );
            }
        }
    }

    #[test]
    fn an_unbounded_slope_has_no_bound() {
        assert!(!unary_rounding_bound(SpiceOp::Sqrt, 0.0, 0.0, 1.0).is_finite());
        assert_eq!(unary_rounding_bound(SpiceOp::Sqrt, 0.0, 0.0, 0.0), 0.0);
        assert!(!binary_rounding_bound(SpiceOp::Divide, 1.0, 0.0, 0.0, 0.0, 1.0).is_finite());
        assert!(!binary_rounding_bound(SpiceOp::Divide, 1.0, U, 1.0 / U, 0.0, 2.0).is_finite());
        assert!(!unary_rounding_bound(SpiceOp::Tan, 1.57, 1.57_f64.tan(), 1.0e14).is_finite());
        assert!(!unary_rounding_bound(SpiceOp::Rand, 0.0, 0.0, 0.0).is_finite());
    }

    #[test]
    fn the_inflation_is_near_one_and_refuses_runaway_counts() {
        let inflation = rounding_bound_inflation(100, 50).expect("small count");
        assert!(inflation > 1.0 && inflation < 1.0 + 1.0e-11);
        assert_eq!(rounding_bound_inflation(usize::MAX / 2, 0), None);
    }
}
