//! What every SPICE behavioural-expression function computes, written once.
//!
//! The bytecode VM and the analytic derivative evaluator in `rspice-core-base`
//! call these functions, and compiled expression kernels call the very same
//! functions as helpers. A compiled kernel therefore reproduces the
//! interpreter's bits by running the interpreter's code, not a copy of it. That
//! is why this module sits in this crate, below both `rspice-core-base` and the
//! Verilog-A compiler.
//!
//! [`SpiceOp`] lists every fixed-arity function, each with its dialect and
//! logarithm domain already chosen, so a consumer that matches on it
//! exhaustively cannot miss one. The functions with a variable argument list
//! or a precomputed table ([`SpiceWaveform`], [`LookupTable`], `table()` and
//! `pwl()`) and the derivative rules that are more than one chain-rule step
//! (the power family, lookup and piecewise slopes, seeded noise slopes and the
//! waveforms' time derivatives) live in the submodules.

mod derivative;
mod jets;
mod lookup;
mod power;
mod random;
mod rounding;
mod smoothed;
mod waveform;

pub use derivative::{Derivative, derivative_pair};
pub use jets::{FAILED_JET_STATUS, JetOp, JetTape, UNBOUND_JET_STATUS, apply_jet, with_jet_tape};
pub use lookup::{
    LookupInterpolation, LookupTable, lookup_table_interpolate_with_derivative,
    pwl_interpolate_from_args, pwl_points_with_derivative, table_interpolate_from_args,
    table_points_with_derivative,
};
pub use power::{
    XYCE_NONFINITE_REPLACEMENT, negative_base_sign, normalize_expression_boundary, ordered_limit,
    ordered_sign, real_function_pwr, real_function_pwr_with_derivative, real_function_pwrs,
    real_function_pwrs_with_derivative, real_pow, real_pow_with_derivative,
};
pub use random::{DEFAULT_RANDOM_SEED, SeededRandom, seeded_random};
pub use rounding::{
    LIBM_ULPS, ROUNDING_BOUND_STEP_ULPS, binary_rounding_bound, limit_rounding_bound,
    rounding_bound_inflation, sdt_rounding_bound, unary_rounding_bound,
};
pub use smoothed::{SmoothedLaw, SmoothedPwl};
pub use waveform::{
    SpiceWaveform, spice_exp_parameters, spice_waveform_parameters,
    spice_waveform_value_and_time_derivative,
};

use crate::Value;

/// How far apart two values may be and still compare equal under `==`, `!=`
/// and the `eq0` family, and how far above zero `stp` turns on.
pub const EXPR_ZERO_TOLERANCE: Value = 1.0e-12;
/// The smallest argument a guarded logarithm is evaluated at.
pub const LOGARITHM_MIN_ARGUMENT: Value = 1.0e-38;
/// How far inside ±1 Xyce clamps the argument of `atanh`.
pub const XYCE_ATANH_EPSILON: Value = 1.0e-12;
/// Where Xyce's `tanh` saturates to exactly ±1.
pub const XYCE_TANH_SATURATION_THRESHOLD: Value = 20.0;

/// Dialect-specific expression-function semantics.
///
/// It lives here, below the parser and the netlist, because the functions in
/// this module decide their semantics from it: `log(x)` is the natural
/// logarithm in ngspice and base 10 in Xyce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ExpressionDialect {
    /// ngspice-compatible expression functions: `log(x)` is natural log.
    #[default]
    Ngspice,
    /// Xyce-compatible expression functions: `log(x)` is base-10 log.
    Xyce,
}

/// How `ln`, `log` and `log10` treat an argument outside their domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[doc(hidden)]
pub enum LogarithmDomain {
    /// RSpice's guarded logarithm: raise the argument to
    /// [`LOGARITHM_MIN_ARGUMENT`] first, so the result is always finite.
    ///
    /// What actually takes this is every user of this VM that is not a `B`
    /// source, and they are of two kinds. Most have no Newton unknown in them
    /// at all — the file-table lookups (`expr::file_table`), the Taylor jets
    /// of prescribed time expressions (`expr::time_derivatives`) and their
    /// interval enclosures (`expr::time_enclosure`), the breakpoint and
    /// periodicity analyses of a prescribed waveform
    /// (`device::behavioral::breakpoints`, `::periodicity`) — so they have no
    /// iterate to reject, which is why this is the default. The exceptions are
    /// the solution-dependent passive expressions, a behavioral capacitance
    /// and a switch control (`device::passive::capacitor`, `device::switch`):
    /// those do run at a point Newton offered and simply have not been moved,
    /// which is a decision of their own. Their value and their Jacobian share
    /// this switch either way, so neither can fabricate a tangent plane for a
    /// value it never published.
    ///
    /// It is NOT what `.param` gets: a parameter binding is evaluated by
    /// `netlist::expr::eval`'s complex evaluator, whose `LN`/`LOG`/`LOG10` are
    /// the principal branch (`complex_ln`) with the real part taken, so
    /// `.param k={ln(-4.9)}` is `ln(4.9)` = 1.589 and never passes through
    /// here at all.
    ///
    /// Nor is the clamp what SPICE does. ngspice's B-source logarithm
    /// (`PTlog`/`PTlog10`, ptfuncs.c) returns `HUGE_VAL` for a negative
    /// argument — which its caller reports as an error — and `-1e99` at
    /// exactly zero, "when starting iteration for op or dc simulation"; there
    /// is no 1e-38 clamp anywhere in it. The clamp is RSpice's own, and the
    /// finite stand-in at zero is the only part of it this evaluator keeps for
    /// a circuit equation.
    #[default]
    Guarded,
    /// Guard only the removable singularity at zero; evaluate a negative
    /// argument as IEEE does, which is NaN.
    ///
    /// A circuit equation is solved by Newton, and Newton offers points the
    /// equation need not be defined at. `ln(0)` is the boundary of the domain
    /// approached from inside it and is worth a finite stand-in; `ln(-4.9)` is
    /// outside the domain, and clamping it both fabricates a value and hands
    /// the solver a `1/1e-38` slope, which pins the node and makes the
    /// convergence check pass on an unchanged iterate at a point that does not
    /// satisfy KCL. ngspice destroys the same iterate less legibly — `PTlog`
    /// hands `HUGE_VAL` to the matrix — so the clamp was never SPICE
    /// behaviour; R1.14's non-finite trial classification is the channel that
    /// turns the NaN into a rejected iterate rather than a refused run.
    ///
    /// Exactly zero keeps the stand-in, as a convergence convenience and not
    /// as a claim about the equation: the zero initial guess puts an
    /// offset-free `ln(v(a))` at argument 0 on iteration 0, and every rung of
    /// the source-stepping ladder restarts there, so IEEE at zero would refuse
    /// such a deck outright after the whole ladder. Measured, not assumed —
    /// `V1 in 0 DC 5 / R1 in a 1k / B1 a 0 I={ln(v(a))} / .OP` climbs out of
    /// the zero guess to V(a) = 1.0040039906467049 with a KCL residual of
    /// −1.1e-15 (pinned by
    /// `a_logarithm_at_exactly_zero_still_converges_from_the_zero_guess`).
    /// ngspice's `-1e99` at exactly zero is the same convenience for the same
    /// stated reason.
    Ieee,
}

impl LogarithmDomain {
    /// The argument to hand the logarithm, or NaN when the point is outside
    /// its domain.
    #[inline]
    #[doc(hidden)]
    pub fn argument(self, value: Value) -> Value {
        match self {
            Self::Guarded => value.max(LOGARITHM_MIN_ARGUMENT),
            Self::Ieee if value < 0.0 => Value::NAN,
            Self::Ieee => value.max(LOGARITHM_MIN_ARGUMENT),
        }
    }
}

#[inline]
fn truth(value: bool) -> Value {
    if value { 1.0 } else { 0.0 }
}

/// `a + b`.
#[inline]
pub fn add(a: Value, b: Value) -> Value {
    a + b
}

/// `result`, what a sum or a product of `first` and another operand came to,
/// or `first` where both are NaN. IEEE 754 leaves open which of two NaN
/// operands such an operation returns, and the optimizer may swap them; a
/// compiled kernel's instruction returns the first, as Xyce does, and Xyce
/// publishes a NaN's sign. For an evaluation that has already come to a NaN.
#[inline]
#[doc(hidden)]
pub fn first_nan(result: Value, first: Value) -> Value {
    if result.is_nan() && first.is_nan() {
        first
    } else {
        result
    }
}

/// `a - b`.
#[inline]
pub fn subtract(a: Value, b: Value) -> Value {
    a - b
}

/// `a * b`.
#[inline]
pub fn multiply(a: Value, b: Value) -> Value {
    a * b
}

/// `a / b`, and 0 for a zero divisor.
#[inline]
pub fn divide(a: Value, b: Value) -> Value {
    if b != 0.0 { a / b } else { 0.0 }
}

/// `a % b` (the remainder truncated toward zero), and 0 for a zero divisor.
#[inline]
pub fn modulo(a: Value, b: Value) -> Value {
    if b != 0.0 { a % b } else { 0.0 }
}

/// `a < b` as 1 or 0.
#[inline]
pub fn less(a: Value, b: Value) -> Value {
    truth(a < b)
}

/// `a <= b` as 1 or 0.
#[inline]
pub fn less_equal(a: Value, b: Value) -> Value {
    truth(a <= b)
}

/// `a > b` as 1 or 0.
#[inline]
pub fn greater(a: Value, b: Value) -> Value {
    truth(a > b)
}

/// `a >= b` as 1 or 0.
#[inline]
pub fn greater_equal(a: Value, b: Value) -> Value {
    truth(a >= b)
}

/// `a == b` within [`EXPR_ZERO_TOLERANCE`], as 1 or 0.
#[inline]
pub fn equal(a: Value, b: Value) -> Value {
    truth((a - b).abs() < EXPR_ZERO_TOLERANCE)
}

/// `a != b` beyond [`EXPR_ZERO_TOLERANCE`], as 1 or 0.
#[inline]
pub fn not_equal(a: Value, b: Value) -> Value {
    truth((a - b).abs() >= EXPR_ZERO_TOLERANCE)
}

/// `a && b` as 1 or 0; any nonzero operand is true, NaN included.
#[inline]
pub fn and(a: Value, b: Value) -> Value {
    truth(a != 0.0 && b != 0.0)
}

/// `a || b` as 1 or 0; any nonzero operand is true, NaN included.
#[inline]
pub fn or(a: Value, b: Value) -> Value {
    truth(a != 0.0 || b != 0.0)
}

/// `-a`.
#[inline]
pub fn negate(a: Value) -> Value {
    -a
}

/// `!a`: 1 at exactly zero, else 0.
#[inline]
pub fn not(a: Value) -> Value {
    truth(a == 0.0)
}

/// `abs(a)`.
#[inline]
pub fn abs(a: Value) -> Value {
    a.abs()
}

/// `sqrt(a)`, with a negative argument raised to zero first.
#[inline]
pub fn sqrt(a: Value) -> Value {
    a.max(0.0).sqrt()
}

/// `exp(a)`.
#[inline]
pub fn exp(a: Value) -> Value {
    a.exp()
}

/// `ln(a)` with `domain`'s treatment of an argument outside the domain.
#[inline]
pub fn ln(domain: LogarithmDomain, a: Value) -> Value {
    domain.argument(a).ln()
}

/// `log10(a)` with `domain`'s treatment of an argument outside the domain.
#[inline]
pub fn log10(domain: LogarithmDomain, a: Value) -> Value {
    domain.argument(a).log10()
}

/// `log(a)`: base 10 in Xyce, natural elsewhere.
#[inline]
pub fn log(dialect: ExpressionDialect, domain: LogarithmDomain, a: Value) -> Value {
    if dialect == ExpressionDialect::Xyce {
        log10(domain, a)
    } else {
        ln(domain, a)
    }
}

/// `sin(a)`.
#[inline]
pub fn sin(a: Value) -> Value {
    a.sin()
}

/// `cos(a)`.
#[inline]
pub fn cos(a: Value) -> Value {
    a.cos()
}

/// `tan(a)`.
#[inline]
pub fn tan(a: Value) -> Value {
    a.tan()
}

/// `asin(a)`, with the argument clamped to [-1, 1].
#[inline]
pub fn asin(a: Value) -> Value {
    a.clamp(-1.0, 1.0).asin()
}

/// `acos(a)`, with the argument clamped to [-1, 1].
#[inline]
pub fn acos(a: Value) -> Value {
    a.clamp(-1.0, 1.0).acos()
}

/// `atan(a)`.
#[inline]
pub fn atan(a: Value) -> Value {
    a.atan()
}

/// `atan2(y, x)`.
#[inline]
pub fn atan2(y: Value, x: Value) -> Value {
    y.atan2(x)
}

/// `sinh(a)`.
#[inline]
pub fn sinh(a: Value) -> Value {
    a.sinh()
}

/// `cosh(a)`.
#[inline]
pub fn cosh(a: Value) -> Value {
    a.cosh()
}

/// `tanh(a)`, saturating as Xyce does in that dialect.
#[inline]
pub fn tanh(dialect: ExpressionDialect, a: Value) -> Value {
    if dialect == ExpressionDialect::Xyce {
        xyce_tanh(a)
    } else {
        a.tanh()
    }
}

/// Xyce's `tanh`: exactly ±1 beyond [`XYCE_TANH_SATURATION_THRESHOLD`].
#[inline]
pub fn xyce_tanh(value: Value) -> Value {
    if value > XYCE_TANH_SATURATION_THRESHOLD {
        1.0
    } else if value < -XYCE_TANH_SATURATION_THRESHOLD {
        -1.0
    } else {
        value.tanh()
    }
}

/// `asinh(a)`.
#[inline]
pub fn asinh(a: Value) -> Value {
    a.asinh()
}

/// `acosh(a)`.
#[inline]
pub fn acosh(a: Value) -> Value {
    a.acosh()
}

/// `atanh(a)`, clamped as Xyce does in that dialect.
#[inline]
pub fn atanh(dialect: ExpressionDialect, a: Value) -> Value {
    if dialect == ExpressionDialect::Xyce {
        xyce_atanh(a)
    } else {
        a.atanh()
    }
}

/// Xyce's `atanh`: the argument clamped [`XYCE_ATANH_EPSILON`] inside ±1.
#[inline]
pub fn xyce_atanh(value: Value) -> Value {
    value
        .clamp(XYCE_ATANH_EPSILON - 1.0, 1.0 - XYCE_ATANH_EPSILON)
        .atanh()
}

/// `int(a)` and `trunc(a)`: rounded toward zero.
#[inline]
pub fn trunc(a: Value) -> Value {
    a.trunc()
}

/// `floor(a)`.
#[inline]
pub fn floor(a: Value) -> Value {
    a.floor()
}

/// `ceil(a)`.
#[inline]
pub fn ceil(a: Value) -> Value {
    a.ceil()
}

/// `round(a)` and `nint(a)`: to the nearest integer, ties to even.
#[inline]
pub fn round(a: Value) -> Value {
    a.round_ties_even()
}

/// `sqr(a)`.
#[inline]
pub fn sqr(a: Value) -> Value {
    a * a
}

/// HSPICE's two-argument `sign(magnitude, polarity)`.
#[inline]
pub fn hspice_sign(magnitude: Value, polarity: Value) -> Value {
    magnitude.abs() * ordered_sign(polarity)
}

/// `uramp(a)`: the positive part.
#[inline]
pub fn uramp(a: Value) -> Value {
    a.max(0.0)
}

/// `stp(a)`: 1 above [`EXPR_ZERO_TOLERANCE`], else 0.
#[inline]
pub fn stp(a: Value) -> Value {
    truth(a > EXPR_ZERO_TOLERANCE)
}

/// `u(a)`: 1 above zero, 0 below it and ½ at it.
#[inline]
pub fn ustep(a: Value) -> Value {
    if a > 0.0 {
        1.0
    } else if a < 0.0 {
        0.0
    } else {
        0.5
    }
}

/// `u2(a)`: the argument clamped to [0, 1].
#[inline]
pub fn u2(a: Value) -> Value {
    a.clamp(0.0, 1.0)
}

/// `eq0(a)`: 1 within [`EXPR_ZERO_TOLERANCE`] of zero.
#[inline]
pub fn eq0(a: Value) -> Value {
    truth(a.abs() < EXPR_ZERO_TOLERANCE)
}

/// `ne0(a)`: 1 beyond [`EXPR_ZERO_TOLERANCE`] of zero.
#[inline]
pub fn ne0(a: Value) -> Value {
    truth(a.abs() >= EXPR_ZERO_TOLERANCE)
}

/// `gt0(a)`.
#[inline]
pub fn gt0(a: Value) -> Value {
    truth(a > 0.0)
}

/// `lt0(a)`.
#[inline]
pub fn lt0(a: Value) -> Value {
    truth(a < 0.0)
}

/// `ge0(a)`.
#[inline]
pub fn ge0(a: Value) -> Value {
    truth(a >= 0.0)
}

/// `le0(a)`.
#[inline]
pub fn le0(a: Value) -> Value {
    truth(a <= 0.0)
}

/// One step of `min(…)`, folded left to right over the arguments.
#[inline]
pub fn min(a: Value, b: Value) -> Value {
    a.min(b)
}

/// One step of `max(…)`, folded left to right over the arguments.
#[inline]
pub fn max(a: Value, b: Value) -> Value {
    a.max(b)
}

/// Three-argument `limit(x, lower, upper)`.
#[inline]
pub fn limit(dialect: ExpressionDialect, value: Value, lower: Value, upper: Value) -> Value {
    ordered_limit(value, lower, upper, dialect).0
}

/// The local slopes the derivative evaluator multiplies an incoming
/// derivative by, for the functions whose rule is exactly that one product.
pub mod slope {
    use crate::Value;

    /// d/dx `exp(x)`.
    #[inline]
    pub fn exp(x: Value) -> Value {
        x.exp()
    }

    /// d/dx `sin(x)`.
    #[inline]
    pub fn sin(x: Value) -> Value {
        x.cos()
    }

    /// d/dx `cos(x)`.
    #[inline]
    pub fn cos(x: Value) -> Value {
        -x.sin()
    }

    /// d/dx `tan(x)`.
    #[inline]
    pub fn tan(x: Value) -> Value {
        let cos_x = x.cos();
        1.0 / (cos_x * cos_x)
    }

    /// d/dx `asin(x)`, unclamped.
    #[inline]
    pub fn asin(x: Value) -> Value {
        1.0 / (1.0 - x * x).sqrt()
    }

    /// d/dx `acos(x)`, unclamped.
    #[inline]
    pub fn acos(x: Value) -> Value {
        -1.0 / (1.0 - x * x).sqrt()
    }

    /// d/dx `sinh(x)`.
    #[inline]
    pub fn sinh(x: Value) -> Value {
        x.cosh()
    }

    /// d/dx `cosh(x)`.
    #[inline]
    pub fn cosh(x: Value) -> Value {
        x.sinh()
    }
}

macro_rules! spice_ops {
    ($($(#[$doc:meta])* $name:ident = $arity:literal,)*) => {
        /// Every fixed-arity expression function, with its dialect and
        /// logarithm domain already chosen.
        ///
        /// [`SpiceOp::ALL`] is generated with the enum, so a new operation is
        /// listed the moment it exists, and [`SpiceOp::eval`] matches without
        /// a wildcard, so it cannot exist without a value.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum SpiceOp {
            $($(#[$doc])* $name,)*
        }

        impl SpiceOp {
            /// Every operation.
            pub const ALL: &'static [SpiceOp] = &[$(SpiceOp::$name,)*];

            /// How many operands the operation reads.
            #[inline]
            pub const fn arity(self) -> usize {
                match self {
                    $(SpiceOp::$name => $arity,)*
                }
            }
        }
    };
}

spice_ops! {
    /// [`negate`].
    Negate = 1,
    /// [`not`].
    Not = 1,
    /// [`abs`].
    Abs = 1,
    /// [`sqrt`].
    Sqrt = 1,
    /// [`exp`].
    Exp = 1,
    /// [`ln`] under [`LogarithmDomain::Guarded`].
    LnGuarded = 1,
    /// [`ln`] under [`LogarithmDomain::Ieee`].
    LnIeee = 1,
    /// [`log10`] under [`LogarithmDomain::Guarded`].
    Log10Guarded = 1,
    /// [`log10`] under [`LogarithmDomain::Ieee`].
    Log10Ieee = 1,
    /// [`sin`].
    Sin = 1,
    /// [`cos`].
    Cos = 1,
    /// [`tan`].
    Tan = 1,
    /// [`asin`].
    Asin = 1,
    /// [`acos`].
    Acos = 1,
    /// [`atan`].
    Atan = 1,
    /// [`sinh`].
    Sinh = 1,
    /// [`cosh`].
    Cosh = 1,
    /// `tanh` outside the Xyce dialect.
    Tanh = 1,
    /// [`xyce_tanh`].
    XyceTanh = 1,
    /// [`asinh`].
    Asinh = 1,
    /// [`acosh`].
    Acosh = 1,
    /// `atanh` outside the Xyce dialect.
    Atanh = 1,
    /// [`xyce_atanh`].
    XyceAtanh = 1,
    /// [`trunc`].
    Trunc = 1,
    /// [`floor`].
    Floor = 1,
    /// [`ceil`].
    Ceil = 1,
    /// [`round`].
    Round = 1,
    /// [`sqr`].
    Sqr = 1,
    /// [`ordered_sign`].
    Sign = 1,
    /// [`uramp`].
    Uramp = 1,
    /// [`stp`].
    Stp = 1,
    /// [`ustep`].
    Ustep = 1,
    /// [`u2`].
    U2 = 1,
    /// [`eq0`].
    Eq0 = 1,
    /// [`ne0`].
    Ne0 = 1,
    /// [`gt0`].
    Gt0 = 1,
    /// [`lt0`].
    Lt0 = 1,
    /// [`ge0`].
    Ge0 = 1,
    /// [`le0`].
    Le0 = 1,
    /// [`add`].
    Add = 2,
    /// [`subtract`].
    Subtract = 2,
    /// [`multiply`].
    Multiply = 2,
    /// [`divide`].
    Divide = 2,
    /// [`modulo`].
    Modulo = 2,
    /// [`real_pow`]: `^`, `**`, `pow`, and `pwr` in the Xyce dialect.
    Pow = 2,
    /// [`real_function_pwrs`]: `pwrs`, and `pwr` outside the Xyce dialect.
    Pwrs = 2,
    /// [`atan2`].
    Atan2 = 2,
    /// [`hspice_sign`].
    HspiceSign = 2,
    /// [`less`].
    Less = 2,
    /// [`less_equal`].
    LessEqual = 2,
    /// [`greater`].
    Greater = 2,
    /// [`greater_equal`].
    GreaterEqual = 2,
    /// [`equal`].
    Equal = 2,
    /// [`not_equal`].
    NotEqual = 2,
    /// [`and`].
    And = 2,
    /// [`or`].
    Or = 2,
    /// [`min`].
    Min = 2,
    /// [`max`].
    Max = 2,
    /// [`limit`] outside the Xyce dialect: `(x, lower, upper)`.
    Limit = 3,
    /// [`limit`] in the Xyce dialect, non-finite operands replaced first.
    XyceLimit = 3,
    /// `rand(x, seed)`.
    Rand = 2,
    /// `random(x, seed)`.
    Random = 2,
    /// `white(x, seed)`.
    White = 2,
}

impl SpiceOp {
    /// `ln` under `domain`.
    #[inline]
    pub const fn ln(domain: LogarithmDomain) -> Self {
        match domain {
            LogarithmDomain::Guarded => Self::LnGuarded,
            LogarithmDomain::Ieee => Self::LnIeee,
        }
    }

    /// `log10` under `domain`.
    #[inline]
    pub const fn log10(domain: LogarithmDomain) -> Self {
        match domain {
            LogarithmDomain::Guarded => Self::Log10Guarded,
            LogarithmDomain::Ieee => Self::Log10Ieee,
        }
    }

    /// `log` in `dialect` under `domain`.
    #[inline]
    pub const fn log(dialect: ExpressionDialect, domain: LogarithmDomain) -> Self {
        match dialect {
            ExpressionDialect::Xyce => Self::log10(domain),
            ExpressionDialect::Ngspice => Self::ln(domain),
        }
    }

    /// `tanh` in `dialect`.
    #[inline]
    pub const fn tanh(dialect: ExpressionDialect) -> Self {
        match dialect {
            ExpressionDialect::Xyce => Self::XyceTanh,
            ExpressionDialect::Ngspice => Self::Tanh,
        }
    }

    /// `atanh` in `dialect`.
    #[inline]
    pub const fn atanh(dialect: ExpressionDialect) -> Self {
        match dialect {
            ExpressionDialect::Xyce => Self::XyceAtanh,
            ExpressionDialect::Ngspice => Self::Atanh,
        }
    }

    /// `pwr` in `dialect`: the power operator in Xyce, the signed magnitude
    /// power elsewhere.
    #[inline]
    pub const fn pwr(dialect: ExpressionDialect) -> Self {
        match dialect {
            ExpressionDialect::Xyce => Self::Pow,
            ExpressionDialect::Ngspice => Self::Pwrs,
        }
    }

    /// Three-argument `limit` in `dialect`.
    #[inline]
    pub const fn limit(dialect: ExpressionDialect) -> Self {
        match dialect {
            ExpressionDialect::Xyce => Self::XyceLimit,
            ExpressionDialect::Ngspice => Self::Limit,
        }
    }

    /// The seeded noise function `kind`.
    #[inline]
    pub const fn seeded_random(kind: SeededRandom) -> Self {
        match kind {
            SeededRandom::Rand => Self::Rand,
            SeededRandom::Random => Self::Random,
            SeededRandom::White => Self::White,
        }
    }

    /// The operation's value at `args`, which must hold [`Self::arity`]
    /// operands.
    #[inline]
    pub fn eval(self, args: &[Value]) -> Value {
        assert_eq!(
            args.len(),
            self.arity(),
            "{self:?} takes {} operands",
            self.arity()
        );
        let a = args[0];
        let b = || args[1];
        let c = || args[2];
        match self {
            Self::Negate => negate(a),
            Self::Not => not(a),
            Self::Abs => abs(a),
            Self::Sqrt => sqrt(a),
            Self::Exp => exp(a),
            Self::LnGuarded => ln(LogarithmDomain::Guarded, a),
            Self::LnIeee => ln(LogarithmDomain::Ieee, a),
            Self::Log10Guarded => log10(LogarithmDomain::Guarded, a),
            Self::Log10Ieee => log10(LogarithmDomain::Ieee, a),
            Self::Sin => sin(a),
            Self::Cos => cos(a),
            Self::Tan => tan(a),
            Self::Asin => asin(a),
            Self::Acos => acos(a),
            Self::Atan => atan(a),
            Self::Sinh => sinh(a),
            Self::Cosh => cosh(a),
            Self::Tanh => tanh(ExpressionDialect::Ngspice, a),
            Self::XyceTanh => xyce_tanh(a),
            Self::Asinh => asinh(a),
            Self::Acosh => acosh(a),
            Self::Atanh => atanh(ExpressionDialect::Ngspice, a),
            Self::XyceAtanh => xyce_atanh(a),
            Self::Trunc => trunc(a),
            Self::Floor => floor(a),
            Self::Ceil => ceil(a),
            Self::Round => round(a),
            Self::Sqr => sqr(a),
            Self::Sign => ordered_sign(a),
            Self::Uramp => uramp(a),
            Self::Stp => stp(a),
            Self::Ustep => ustep(a),
            Self::U2 => u2(a),
            Self::Eq0 => eq0(a),
            Self::Ne0 => ne0(a),
            Self::Gt0 => gt0(a),
            Self::Lt0 => lt0(a),
            Self::Ge0 => ge0(a),
            Self::Le0 => le0(a),
            Self::Add => add(a, b()),
            Self::Subtract => subtract(a, b()),
            Self::Multiply => multiply(a, b()),
            Self::Divide => divide(a, b()),
            Self::Modulo => modulo(a, b()),
            Self::Pow => real_pow(a, b()),
            Self::Pwrs => real_function_pwrs(a, b()),
            Self::Atan2 => atan2(a, b()),
            Self::HspiceSign => hspice_sign(a, b()),
            Self::Less => less(a, b()),
            Self::LessEqual => less_equal(a, b()),
            Self::Greater => greater(a, b()),
            Self::GreaterEqual => greater_equal(a, b()),
            Self::Equal => equal(a, b()),
            Self::NotEqual => not_equal(a, b()),
            Self::And => and(a, b()),
            Self::Or => or(a, b()),
            Self::Min => min(a, b()),
            Self::Max => max(a, b()),
            Self::Limit => limit(ExpressionDialect::Ngspice, a, b(), c()),
            Self::XyceLimit => limit(ExpressionDialect::Xyce, a, b(), c()),
            Self::Rand => seeded_random(SeededRandom::Rand, b(), a).0,
            Self::Random => seeded_random(SeededRandom::Random, b(), a).0,
            Self::White => seeded_random(SeededRandom::White, b(), a).0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_operation_is_listed_once_and_evaluates_at_its_arity() {
        let mut seen = std::collections::HashSet::new();
        for &op in SpiceOp::ALL {
            assert!(seen.insert(op), "{op:?} is listed twice");
            let args = vec![0.25; op.arity()];
            let _ = op.eval(&args);
        }
    }

    #[test]
    fn dialect_constructors_choose_the_dialects_function() {
        use ExpressionDialect::{Ngspice, Xyce};
        use LogarithmDomain::{Guarded, Ieee};
        assert_eq!(SpiceOp::log(Xyce, Ieee), SpiceOp::Log10Ieee);
        assert_eq!(SpiceOp::log(Ngspice, Guarded), SpiceOp::LnGuarded);
        assert_eq!(SpiceOp::pwr(Xyce), SpiceOp::Pow);
        assert_eq!(SpiceOp::pwr(Ngspice), SpiceOp::Pwrs);
        let x = -3.5;
        assert_eq!(
            SpiceOp::pwr(Ngspice).eval(&[x, 1.5]).to_bits(),
            real_function_pwr(x, 1.5, Ngspice).to_bits()
        );
        assert_eq!(
            SpiceOp::pwr(Xyce).eval(&[x, 1.5]).to_bits(),
            real_function_pwr(x, 1.5, Xyce).to_bits()
        );
    }
}

/// The argument grid every differential check of these functions visits.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod grid {
    use super::{
        EXPR_ZERO_TOLERANCE, LOGARITHM_MIN_ARGUMENT, XYCE_ATANH_EPSILON,
        XYCE_TANH_SATURATION_THRESHOLD,
    };
    use crate::Value;

    /// Whether two results are the same: equal bits, or both NaN whatever
    /// their payloads.
    #[inline]
    pub fn same_bits(a: Value, b: Value) -> bool {
        a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
    }

    /// Signed zeros, subnormals, the ends of the normal range, the
    /// functions' own thresholds and the values a step away from each, the
    /// infinities and NaN.
    pub fn edges() -> Vec<Value> {
        let magnitudes = [
            0.0,
            Value::from_bits(1),
            Value::MIN_POSITIVE,
            1.0e-300,
            LOGARITHM_MIN_ARGUMENT,
            1.0e-14,
            EXPR_ZERO_TOLERANCE.next_down(),
            EXPR_ZERO_TOLERANCE,
            EXPR_ZERO_TOLERANCE.next_up(),
            1.0 / 3.0,
            0.5,
            1.0 - XYCE_ATANH_EPSILON,
            1.0f64.next_down(),
            1.0,
            1.0f64.next_up(),
            std::f64::consts::FRAC_PI_2,
            2.0,
            3.0,
            XYCE_TANH_SATURATION_THRESHOLD.next_down(),
            XYCE_TANH_SATURATION_THRESHOLD,
            XYCE_TANH_SATURATION_THRESHOLD.next_up(),
            709.78,
            1.0e300,
            Value::MAX,
            Value::INFINITY,
        ];
        let mut values: Vec<Value> = magnitudes
            .iter()
            .flat_map(|&magnitude| [magnitude, -magnitude])
            .collect();
        values.push(Value::NAN);
        values
    }

    /// A seeded stream of arguments: half log-uniform in magnitude across the
    /// normal range, half uniform in [-4, 4], with random signs.
    pub struct Points(u64);

    impl Points {
        /// The stream for `seed`.
        pub fn new(seed: u64) -> Self {
            Self(seed | 1)
        }

        fn bits(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn unit(&mut self) -> Value {
            (self.bits() >> 11) as Value / (1u64 << 53) as Value
        }
    }

    impl Iterator for Points {
        type Item = Value;

        fn next(&mut self) -> Option<Value> {
            let sign = if self.bits() & 1 == 0 { 1.0 } else { -1.0 };
            let magnitude = if self.bits() & 2 == 0 {
                10f64.powf(self.unit() * 616.0 - 308.0)
            } else {
                4.0 * self.unit()
            };
            Some(sign * magnitude)
        }
    }
}
