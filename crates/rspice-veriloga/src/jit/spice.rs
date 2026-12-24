//! The SPICE behavioural-expression functions compiled code calls.
//!
//! A compiled behavioural expression reaches every function it cannot write as
//! an IEEE basic operation through one operation, [`NativeOp::SpiceCall`],
//! whose [`SpiceCall`] names the function and its operand count. The function
//! bodies are the ones the expression VM and the derivative evaluator call,
//! in [`rspice_veriloga_runtime::spice_expr`], so compiled code cannot drift
//! from them: [`evaluate`] is the whole meaning of the operation, and every
//! backend either calls it (through a helper) or inlines a sequence the tests
//! hold to it bit for bit.
//!
//! Two kinds of function exist:
//!
//! - **Pure** functions ([`SpiceFunction::Op`], [`SpiceFunction::Waveform`],
//!   [`SpiceFunction::Rounding`] and [`SpiceFunction::SdtRounding`]) depend
//!   only on their operands and return a double for every input, NaN
//!   included.
//! - **Checked** functions ([`SpiceFunction::Scaled`], [`SpiceFunction::Rule`])
//!   compute a derivative in the extended-range arithmetic the derivative
//!   evaluator uses ([`Derivative`]). They return the ordinary double whenever
//!   that arithmetic's result is an ordinary double, and otherwise report
//!   [`Wide`]: the compiled code's plain doubles can no longer stand for the
//!   evaluator's retained exponent, and the caller must run the kernel's
//!   extended-range companion instead.
//!
//! That companion carries each derivative as two doubles, the value and its
//! exponent ([`Derivative::parts`]), and computes each part of a result by a
//! call of its own: [`SpiceFunction::Extended`] and the extended functions of
//! [`TableFunction`], which are pure.
//!
//! One family has an effect: [`SpiceFunction::Jet`] applies a step to the
//! Taylor jets of the call in flight. A kernel threads the status each jet
//! call returns into the next, so they run in program order and none is
//! dropped.
//!
//! [`NativeOp::SpiceCall`]: crate::jit::expr::NativeOp::SpiceCall

use rspice_veriloga_runtime::spice_expr::{
    Derivative, ExpressionDialect, JetOp, LookupTable, SeededRandom, SpiceOp, SpiceWaveform,
    apply_jet, binary_rounding_bound, limit_rounding_bound,
    lookup_table_interpolate_with_derivative, ordered_limit, pwl_interpolate_from_args,
    pwl_points_with_derivative, real_function_pwrs_with_derivative, real_pow_with_derivative,
    sdt_rounding_bound, seeded_random, table_interpolate_from_args, table_points_with_derivative,
    unary_rounding_bound,
};
use std::cell::Cell;

/// One extended-range derivative operation on two ordinary doubles.
///
/// The backends inline the common case, where the plain IEEE result is what
/// the extended-range arithmetic returns too, and call [`evaluate`] for the
/// rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScaledOp {
    /// `a + b`, as `Derivative + Derivative`.
    Add,
    /// `a * b`, as `Derivative * Derivative`.
    Mul,
    /// `a / b`, as `Derivative / Derivative`.
    Div,
}

impl ScaledOp {
    /// Every operation.
    pub const ALL: [Self; 3] = [Self::Add, Self::Mul, Self::Div];

    /// The plain IEEE result, which is the extended-range result whenever
    /// [`Self::plain_is_exact`] holds.
    #[inline]
    pub fn plain(self, a: f64, b: f64) -> f64 {
        match self {
            Self::Add => a + b,
            Self::Mul => a * b,
            Self::Div => a / b,
        }
    }

    /// Whether the plain result `r` of `a op b` is certainly the
    /// extended-range result, judged from `r` alone. This is the test the
    /// backends inline: a sum is exact unless it overflowed, a product or
    /// quotient unless it left the normal range.
    #[inline]
    pub fn plain_is_exact(self, r: f64) -> bool {
        match self {
            Self::Add => r.abs() <= f64::MAX,
            Self::Mul | Self::Div => (f64::MIN_POSITIVE..=f64::MAX).contains(&r.abs()),
        }
    }

    /// `a op b` in the extended-range arithmetic.
    #[inline]
    fn apply(self, a: Derivative, b: Derivative) -> Derivative {
        match self {
            Self::Add => a + b,
            Self::Mul => a * b,
            Self::Div => a / b,
        }
    }
}

/// A derivative rule whose arithmetic is more than one [`ScaledOp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpiceRule {
    /// [`Derivative::product_ratio`] over
    /// `(d0, f0, d1, f1, g0, h0, g1, h1)`: `(d0·f0 + d1·f1) / (g0·h0 + g1·h1)`.
    ProductRatio,
    /// [`Derivative::multiply_exp`] over `(d, argument)`: `d · exp(argument)`.
    MultiplyExp,
    /// The power operator's derivative over `(base, d_base, exponent,
    /// d_exponent)`, as [`real_pow_with_derivative`] gives it outside Xyce.
    PowDerivative,
    /// [`Self::PowDerivative`] as Xyce gives it: zero at a zero base.
    PowDerivativeXyce,
    /// The sign-preserving magnitude power's derivative over `(base, d_base,
    /// exponent, d_exponent)`: ngspice's `pwr` and `pwrs`.
    SignedPowerDerivative,
    /// Xyce's `pwrs` derivative: zero at a zero base, otherwise
    /// [`Self::SignedPowerDerivative`].
    SignedPowerDerivativeXyce,
}

impl SpiceRule {
    /// Every rule.
    pub const ALL: [Self; 6] = [
        Self::ProductRatio,
        Self::MultiplyExp,
        Self::PowDerivative,
        Self::PowDerivativeXyce,
        Self::SignedPowerDerivative,
        Self::SignedPowerDerivativeXyce,
    ];

    const fn arity(self) -> usize {
        match self {
            Self::ProductRatio => 8,
            Self::MultiplyExp => 2,
            Self::PowDerivative
            | Self::PowDerivativeXyce
            | Self::SignedPowerDerivative
            | Self::SignedPowerDerivativeXyce => 4,
        }
    }

    /// How many of the operands are derivatives.
    const fn derivatives(self) -> usize {
        match self {
            Self::MultiplyExp => 1,
            _ => 2,
        }
    }

    /// The rule over its derivative operands and its others, each in the
    /// order the rule takes them.
    fn apply(self, [first, second]: [Derivative; 2], values: &[f64]) -> Derivative {
        match self {
            Self::ProductRatio => {
                let [f0, f1, g0, h0, g1, h1] = *values else {
                    unreachable!("the arity was checked")
                };
                Derivative::product_ratio([(first, f0), (second, f1)], [(g0, h0), (g1, h1)])
            }
            Self::MultiplyExp => first.multiply_exp(values[0]),
            Self::PowDerivative | Self::PowDerivativeXyce => {
                power_derivative(real_pow_with_derivative, self, [first, second], values)
            }
            Self::SignedPowerDerivative | Self::SignedPowerDerivativeXyce => power_derivative(
                real_function_pwrs_with_derivative,
                self,
                [first, second],
                values,
            ),
        }
    }
}

/// A power's value and derivative over `(base, d_base, exponent, d_exponent)`.
type Power = fn(f64, Derivative, f64, Derivative, ExpressionDialect) -> Option<(f64, Derivative)>;

fn power_derivative(
    power: Power,
    rule: SpiceRule,
    [d_base, d_exponent]: [Derivative; 2],
    values: &[f64],
) -> Derivative {
    let [base, exponent] = *values else {
        unreachable!("the arity was checked")
    };
    let dialect = match rule {
        SpiceRule::PowDerivativeXyce | SpiceRule::SignedPowerDerivativeXyce => {
            ExpressionDialect::Xyce
        }
        _ => ExpressionDialect::Ngspice,
    };
    // A power is differentiable at every operand.
    power(base, d_base, exponent, d_exponent, dialect)
        .map_or_else(|| Derivative::from(f64::NAN), |(_, derivative)| derivative)
}

/// Which of the two doubles that carry an extended-range derivative a call
/// returns, as [`Derivative::parts`] orders them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Value,
    Exponent,
}

impl Part {
    /// Both parts.
    pub const ALL: [Self; 2] = [Self::Value, Self::Exponent];

    /// This part of `derivative`.
    #[inline]
    fn of(self, derivative: Derivative) -> f64 {
        derivative.parts()[self as usize]
    }
}

/// One part of a derivative operation whose operands and result may leave the
/// ordinary doubles: a checked function with each derivative operand given as
/// its two parts, or an order between two derivatives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExtendedFunction {
    /// `a op b`, over `(a, a's exponent, b, b's exponent)`.
    Scaled(ScaledOp, Part),
    /// The rule, over its operands with each derivative as its two parts.
    Rule(SpiceRule, Part),
    /// 1 where `a < b`, over `(a, a's exponent, b, b's exponent)`, else 0.
    Less,
    /// 1 where `a > b`, else 0.
    Greater,
    /// 1 where `a == b`, else 0.
    Equal,
}

impl ExtendedFunction {
    const SCALED: usize = ScaledOp::ALL.len() * Part::ALL.len();
    const RULES: usize = SpiceRule::ALL.len() * Part::ALL.len();
    #[cfg(any(feature = "native", target_arch = "wasm32", test))]
    const ORDERS: [Self; 3] = [Self::Less, Self::Greater, Self::Equal];

    /// How many functions there are.
    #[cfg(test)]
    pub(crate) const COUNT: usize = Self::SCALED + Self::RULES + Self::ORDERS.len();

    const fn index(self) -> usize {
        match self {
            Self::Scaled(op, part) => op as usize * Part::ALL.len() + part as usize,
            Self::Rule(rule, part) => {
                Self::SCALED + rule as usize * Part::ALL.len() + part as usize
            }
            Self::Less => Self::SCALED + Self::RULES,
            Self::Greater => Self::SCALED + Self::RULES + 1,
            Self::Equal => Self::SCALED + Self::RULES + 2,
        }
    }

    /// The function whose [`Self::index`] is `index`.
    #[cfg(any(feature = "native", target_arch = "wasm32", test))]
    pub(crate) fn from_index(index: usize) -> Option<Self> {
        let part = |index: usize| Part::ALL[index % Part::ALL.len()];
        Some(if index < Self::SCALED {
            Self::Scaled(ScaledOp::ALL[index / Part::ALL.len()], part(index))
        } else if index < Self::SCALED + Self::RULES {
            let index = index - Self::SCALED;
            Self::Rule(SpiceRule::ALL[index / Part::ALL.len()], part(index))
        } else {
            *Self::ORDERS.get(index - Self::SCALED - Self::RULES)?
        })
    }

    const fn arity(self) -> usize {
        match self {
            Self::Scaled(..) | Self::Less | Self::Greater | Self::Equal => 4,
            // A derivative operand more for each of the rule's.
            Self::Rule(rule, _) => rule.arity() + rule.derivatives(),
        }
    }

    fn eval(self, operands: &[f64]) -> f64 {
        let derivative =
            |index: usize| Derivative::from_parts([operands[index], operands[index + 1]]);
        let truth = |value: bool| if value { 1.0 } else { 0.0 };
        match self {
            Self::Scaled(op, part) => part.of(op.apply(derivative(0), derivative(2))),
            Self::Rule(rule, part) => part.of(match rule {
                SpiceRule::ProductRatio => rule.apply(
                    [derivative(0), derivative(3)],
                    &[
                        operands[2],
                        operands[5],
                        operands[6],
                        operands[7],
                        operands[8],
                        operands[9],
                    ],
                ),
                SpiceRule::MultiplyExp => {
                    rule.apply([derivative(0), Derivative::from(0.0)], &operands[2..])
                }
                _ => rule.apply([derivative(1), derivative(4)], &[operands[0], operands[3]]),
            }),
            Self::Less => truth(derivative(0) < derivative(2)),
            Self::Greater => truth(derivative(0) > derivative(2)),
            Self::Equal => truth(derivative(0) == derivative(2)),
        }
    }
}

/// A pure function of the derivative evaluator's that no table operation
/// computes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LocalFunction {
    /// `x.signum()`: the slope `abs` carries.
    Signum,
    /// `x.hypot(1)`: the denominator of `asinh`'s slope.
    Hypot1,
    /// 1 where Xyce's three-argument `limit(x, lower, upper)` passes `x`
    /// through, and so keeps its derivative, else 0.
    XyceLimitRetains,
    /// `rand(x, seed)`'s slope in `x`, over `(x, seed)`.
    RandSlope,
    /// `random(x, seed)`'s slope in `x`, over `(x, seed)`.
    RandomSlope,
    /// `white(x, seed)`'s slope in `x`, over `(x, seed)`.
    WhiteSlope,
}

impl LocalFunction {
    /// Every function.
    pub const ALL: [Self; 6] = [
        Self::Signum,
        Self::Hypot1,
        Self::XyceLimitRetains,
        Self::RandSlope,
        Self::RandomSlope,
        Self::WhiteSlope,
    ];

    const fn arity(self) -> usize {
        match self {
            Self::Signum | Self::Hypot1 => 1,
            Self::XyceLimitRetains => 3,
            Self::RandSlope | Self::RandomSlope | Self::WhiteSlope => 2,
        }
    }

    fn eval(self, operands: &[f64]) -> f64 {
        let truth = |value: bool| if value { 1.0 } else { 0.0 };
        let random = |kind| seeded_random(kind, operands[1], operands[0]).1;
        match self {
            Self::Signum => operands[0].signum(),
            Self::Hypot1 => operands[0].hypot(1.0),
            Self::XyceLimitRetains => {
                let [x, lower, upper] = [operands[0], operands[1], operands[2]];
                truth(ordered_limit(x, lower, upper, ExpressionDialect::Xyce).1)
            }
            Self::RandSlope => random(SeededRandom::Rand),
            Self::RandomSlope => random(SeededRandom::Random),
            Self::WhiteSlope => random(SeededRandom::White),
        }
    }
}

/// An inline `table()` or `pwl()`: the VM's value, the derivative
/// evaluator's value, or the evaluator's derivative along an incoming one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TableFunction {
    /// The VM's `table(x, x1, y1, ...)`.
    Table,
    /// The VM's `pwl(x, x1, y1, ...)`.
    Pwl,
    /// The derivative evaluator's `table()` value.
    TableWalk,
    /// The derivative evaluator's `pwl()` value.
    PwlWalk,
    /// The derivative evaluator's `table()` derivative along `dx`.
    TableDerivative,
    /// The derivative evaluator's `pwl()` derivative along `dx`.
    PwlDerivative,
    /// The value of the `table()` derivative along `dx`, given as its two
    /// parts.
    TableExtended,
    /// The exponent of [`Self::TableExtended`]'s derivative.
    TableExtendedExponent,
    /// The value of the `pwl()` derivative along `dx`, given as its two
    /// parts.
    PwlExtended,
    /// The exponent of [`Self::PwlExtended`]'s derivative.
    PwlExtendedExponent,
}

impl TableFunction {
    /// Every function.
    pub const ALL: [Self; 10] = [
        Self::Table,
        Self::Pwl,
        Self::TableWalk,
        Self::PwlWalk,
        Self::TableDerivative,
        Self::PwlDerivative,
        Self::TableExtended,
        Self::TableExtendedExponent,
        Self::PwlExtended,
        Self::PwlExtendedExponent,
    ];

    /// How many operands the function reads after `x` for the derivative of
    /// `x`: none, the derivative, or its two parts.
    const fn derivative_operands(self) -> usize {
        match self {
            Self::Table | Self::Pwl | Self::TableWalk | Self::PwlWalk => 0,
            Self::TableDerivative | Self::PwlDerivative => 1,
            Self::TableExtended
            | Self::TableExtendedExponent
            | Self::PwlExtended
            | Self::PwlExtendedExponent => 2,
        }
    }

    /// Whether the function is the evaluator's, which reads whole knot pairs.
    const fn reads_pairs(self) -> bool {
        !matches!(self, Self::Table | Self::Pwl)
    }
}

/// Where a table function finds its knots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Knots {
    /// In the operands, after `x` (and its derivative): knots that are
    /// computed.
    Operands,
    /// In the caller's [`KnotTable`] the first operand indexes: knots that
    /// are literals.
    Instance,
    /// In the caller's variables, from the variable the first operand
    /// names for as many as the second operand counts, before `x` (and its
    /// derivative): knots that are computed, as many as a table holds. A
    /// compiled kernel stores each knot there as it computes it, so the
    /// stack a call needs does not grow with its table.
    Variables,
}

impl Knots {
    /// Every place, read back from a call's code by the back ends that
    /// decode one.
    #[cfg(any(feature = "native", target_arch = "wasm32", test))]
    const ALL: [Self; 3] = [Self::Operands, Self::Instance, Self::Variables];
}

/// The knots of one inline table whose knots are literals, as the VM reads
/// them, and as the derivative evaluator's whole pairs.
#[derive(Clone, Debug, PartialEq)]
pub struct KnotTable {
    flat: Box<[f64]>,
    pairs: Box<[(f64, f64)]>,
}

impl KnotTable {
    /// The table of `knots`: `x1, y1, x2, y2, ...`.
    pub fn new(knots: &[f64]) -> Self {
        Self {
            flat: knots.into(),
            pairs: knots
                .chunks_exact(2)
                .map(|pair| (pair[0], pair[1]))
                .collect(),
        }
    }
}

/// A lookup table's value or slope, over `(table, x)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LookupFunction {
    Value,
    ValueXyce,
    Slope,
    SlopeXyce,
}

impl LookupFunction {
    /// Every function.
    pub const ALL: [Self; 4] = [Self::Value, Self::ValueXyce, Self::Slope, Self::SlopeXyce];
}

/// A function compiled code may call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpiceFunction {
    /// A fixed-arity operation of the shared table.
    Op(SpiceOp),
    /// A source waveform: its parameters, then the time.
    Waveform(SpiceWaveform),
    /// One extended-range derivative operation.
    Scaled(ScaledOp),
    /// A compound extended-range derivative rule.
    Rule(SpiceRule),
    /// A pure function of the derivative evaluator's.
    Local(LocalFunction),
    /// An inline table, with its knots where [`Knots`] says.
    Table(TableFunction, Knots),
    /// A lookup table of the caller's.
    Lookup(LookupFunction),
    /// The running rounding-error bound of a table operation's value, over
    /// its operands, the value it returned, then the operands' bounds: the
    /// rule of [`unary_rounding_bound`], [`binary_rounding_bound`] or
    /// [`limit_rounding_bound`] by the operation's arity.
    Rounding(SpiceOp),
    /// The running rounding-error bound of one trapezoidal `sdt` step, over
    /// `(accepted_input, input, dt, value, input_bound)`, as
    /// [`sdt_rounding_bound`] gives it.
    SdtRounding,
    /// One step of a time expression's Taylor jets, applied to the tape
    /// bound for the call in flight, over `[status, step, first operand,
    /// second operand]`, as [`apply_jet`] takes them.
    Jet(JetOp),
    /// One part of a derivative operation in the extended range.
    Extended(ExtendedFunction),
}

#[cfg(any(feature = "native", target_arch = "wasm32", test))]
const WAVEFORMS: [SpiceWaveform; 4] = [
    SpiceWaveform::Pulse,
    SpiceWaveform::Sin,
    SpiceWaveform::Exp,
    SpiceWaveform::Sffm,
];

const WAVEFORM_CODE: u32 = 0x100;
const SCALED_CODE: u32 = 0x200;
const RULE_CODE: u32 = 0x300;
const LOCAL_CODE: u32 = 0x400;
const TABLE_CODE: u32 = 0x500;
const LOOKUP_CODE: u32 = 0x600;
const ROUNDING_CODE: u32 = 0x700;
const SDT_ROUNDING_CODE: u32 = 0x800;
const JET_CODE: u32 = 0x900;
const EXTENDED_CODE: u32 = 0xa00;
#[cfg(any(feature = "native", target_arch = "wasm32", test))]
const CODE_FAMILY: u32 = 0xff00;
/// A table function's code: the function, then its knots' place.
const TABLE_KNOTS_SHIFT: u32 = 4;

impl SpiceFunction {
    /// The function's number, stable within one build of the crate; the
    /// backends' call descriptors carry it.
    pub(crate) const fn code(self) -> u32 {
        match self {
            Self::Op(op) => op as u32,
            Self::Waveform(waveform) => {
                WAVEFORM_CODE
                    + match waveform {
                        SpiceWaveform::Pulse => 0,
                        SpiceWaveform::Sin => 1,
                        SpiceWaveform::Exp => 2,
                        SpiceWaveform::Sffm => 3,
                    }
            }
            Self::Scaled(op) => SCALED_CODE + op as u32,
            Self::Rule(rule) => RULE_CODE + rule as u32,
            Self::Local(function) => LOCAL_CODE + function as u32,
            Self::Table(function, knots) => {
                TABLE_CODE + function as u32 + ((knots as u32) << TABLE_KNOTS_SHIFT)
            }
            Self::Lookup(function) => LOOKUP_CODE + function as u32,
            Self::Rounding(op) => ROUNDING_CODE + op as u32,
            Self::SdtRounding => SDT_ROUNDING_CODE,
            Self::Jet(op) => JET_CODE + op as u32,
            Self::Extended(function) => EXTENDED_CODE + function.index() as u32,
        }
    }

    #[cfg(any(feature = "native", target_arch = "wasm32", test))]
    pub(crate) fn from_code(code: u32) -> Option<Self> {
        let index = usize::try_from(code & !CODE_FAMILY).ok()?;
        match code & CODE_FAMILY {
            0 => SpiceOp::ALL.get(index).copied().map(Self::Op),
            WAVEFORM_CODE => WAVEFORMS.get(index).copied().map(Self::Waveform),
            SCALED_CODE => ScaledOp::ALL.get(index).copied().map(Self::Scaled),
            RULE_CODE => SpiceRule::ALL.get(index).copied().map(Self::Rule),
            LOCAL_CODE => LocalFunction::ALL.get(index).copied().map(Self::Local),
            TABLE_CODE => {
                let function = *TableFunction::ALL.get(index & ((1 << TABLE_KNOTS_SHIFT) - 1))?;
                let knots = *Knots::ALL.get(index >> TABLE_KNOTS_SHIFT)?;
                Some(Self::Table(function, knots))
            }
            LOOKUP_CODE => LookupFunction::ALL.get(index).copied().map(Self::Lookup),
            ROUNDING_CODE => SpiceOp::ALL.get(index).copied().map(Self::Rounding),
            SDT_ROUNDING_CODE if index == 0 => Some(Self::SdtRounding),
            JET_CODE => JetOp::ALL.get(index).copied().map(Self::Jet),
            EXTENDED_CODE => ExtendedFunction::from_index(index).map(Self::Extended),
            _ => None,
        }
    }

    /// Whether `count` operands is a call of this function.
    fn accepts(self, count: usize) -> bool {
        match self {
            Self::Op(op) => op.arity() == count,
            Self::Waveform(waveform) => count
                .checked_sub(1)
                .is_some_and(|parameters| waveform.accepts(parameters)),
            Self::Scaled(_) => count == 2,
            Self::Rule(rule) => rule.arity() == count,
            Self::Local(function) => function.arity() == count,
            Self::Table(function, Knots::Instance) => count == 2 + function.derivative_operands(),
            Self::Table(function, Knots::Variables) => count == 3 + function.derivative_operands(),
            Self::Table(function, Knots::Operands) => {
                let leading = 1 + function.derivative_operands();
                // The VM interpolates at least two operands after `x`; the
                // evaluator reads one pair or more, and whole pairs only.
                count
                    .checked_sub(leading)
                    .is_some_and(|knots| knots >= 2 && (!function.reads_pairs() || knots % 2 == 0))
            }
            Self::Lookup(_) => count == 2,
            Self::Rounding(op) => count == 2 * op.arity() + 1,
            Self::SdtRounding => count == 5,
            Self::Jet(_) => count == 4,
            Self::Extended(function) => count == function.arity(),
        }
    }
}

/// The extended-range derivative arithmetic left the ordinary doubles: the
/// derivative has to come from the kernel's extended-range companion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wide;

/// One call: the function and how many operands it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SpiceCall {
    function: SpiceFunction,
    arity: u32,
}

impl SpiceCall {
    /// The call of `function` on `arity` operands, or `None` when the
    /// function takes no such count.
    pub fn new(function: SpiceFunction, arity: usize) -> Option<Self> {
        if !function.accepts(arity) {
            return None;
        }
        Some(Self {
            function,
            arity: u32::try_from(arity).ok()?,
        })
    }

    /// The call of a table operation at its own arity.
    pub fn op(op: SpiceOp) -> Self {
        Self::new(SpiceFunction::Op(op), op.arity()).expect("a table operation takes its arity")
    }

    /// The extended-range operation `op`.
    pub fn scaled(op: ScaledOp) -> Self {
        Self::new(SpiceFunction::Scaled(op), 2).expect("a scaled operation takes two operands")
    }

    /// The derivative rule `rule`.
    pub fn rule(rule: SpiceRule) -> Self {
        Self::new(SpiceFunction::Rule(rule), rule.arity()).expect("a rule takes its arity")
    }

    /// The evaluator's function `function`.
    pub fn local(function: LocalFunction) -> Self {
        Self::new(SpiceFunction::Local(function), function.arity())
            .expect("a local function takes its arity")
    }

    pub fn function(self) -> SpiceFunction {
        self.function
    }

    /// A table of computed knots as the call that reads its knots from the
    /// variables instead, and how many of its operands precede the knots:
    /// `x`, and its derivative's when the function reads one.
    pub(crate) fn knots_in_variables(self) -> Option<(Self, usize)> {
        let SpiceFunction::Table(function, Knots::Operands) = self.function else {
            return None;
        };
        let leading = 1 + function.derivative_operands();
        let call = Self::new(
            SpiceFunction::Table(function, Knots::Variables),
            2 + leading,
        )?;
        Some((call, leading))
    }

    pub fn arity(self) -> usize {
        self.arity as usize
    }

    /// Whether the call can report [`Wide`].
    pub fn is_checked(self) -> bool {
        match self.function {
            SpiceFunction::Scaled(_) | SpiceFunction::Rule(_) => true,
            SpiceFunction::Table(function, _) => function.derivative_operands() == 1,
            _ => false,
        }
    }

    /// Whether the backends pass the operands in registers to a helper of
    /// one or two doubles, rather than through an operand array: the table
    /// operations of one or two operands.
    pub(crate) fn uses_register_helper(self) -> bool {
        matches!(self.function, SpiceFunction::Op(_)) && self.arity <= 2
    }

    /// Whether a native backend hands the operands over in an array, one
    /// place at a time: every call but a register helper's and the
    /// extended-range operations, which are emitted inline.
    #[cfg(feature = "native")]
    pub(crate) fn passes_an_operand_array(self) -> bool {
        !self.uses_register_helper() && !matches!(self.function, SpiceFunction::Scaled(_))
    }

    /// The function code and operand count in one word, as the native
    /// operand-array helper receives them.
    #[cfg(feature = "native")]
    pub(crate) fn descriptor(self) -> usize {
        self.function.code() as usize | ((self.arity as usize) << 16)
    }

    #[cfg(feature = "native")]
    pub(crate) fn from_descriptor(descriptor: usize) -> Option<Self> {
        let code = u32::try_from(descriptor & 0xffff).ok()?;
        Self::new(SpiceFunction::from_code(code)?, descriptor >> 16)
    }
}

/// The tables a call in flight reads: the caller's lookup tables and its
/// inline tables of literal knots.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tables<'a> {
    pub lookups: &'a [LookupTable],
    pub knots: &'a [KnotTable],
}

/// What [`evaluate`] reads besides its operands, as raw parts: the tables,
/// and the variables of the kernel call in flight.
#[derive(Clone, Copy)]
struct Bound {
    lookups: (*const LookupTable, usize),
    knots: (*const KnotTable, usize),
    variables: (*const f64, usize),
}

impl Bound {
    const NONE: Self = Self {
        lookups: (std::ptr::null(), 0),
        knots: (std::ptr::null(), 0),
        variables: (std::ptr::null(), 0),
    };
}

thread_local! {
    static BOUND: Cell<Bound> = const { Cell::new(Bound::NONE) };
}

/// Run `f` with `tables` as the tables [`evaluate`] reads on this thread.
pub fn with_tables<R>(tables: Tables<'_>, f: impl FnOnce() -> R) -> R {
    bind(tables, (std::ptr::null(), 0), f)
}

/// [`with_tables`], with the `count` variables at `variables` as those a
/// table of [`Knots::Variables`] reads its knots from. They must stay valid
/// for reads while `f` runs.
#[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
pub(crate) fn with_tables_and_variables<R>(
    tables: Tables<'_>,
    variables: *const f64,
    count: usize,
    f: impl FnOnce() -> R,
) -> R {
    bind(tables, (variables, count), f)
}

fn bind<R>(tables: Tables<'_>, variables: (*const f64, usize), f: impl FnOnce() -> R) -> R {
    struct Restore(Bound);
    impl Drop for Restore {
        fn drop(&mut self) {
            BOUND.with(|cell| cell.set(self.0));
        }
    }
    let bound = Bound {
        lookups: (tables.lookups.as_ptr(), tables.lookups.len()),
        knots: (tables.knots.as_ptr(), tables.knots.len()),
        variables,
    };
    let _restore = Restore(BOUND.with(|cell| cell.replace(bound)));
    f()
}

/// `count` elements at `start`, or none when unbound.
///
/// # Safety
///
/// Bound, `start` must be valid for reads of `count` elements.
unsafe fn bound_slice<'a, T>((start, count): (*const T, usize)) -> &'a [T] {
    if start.is_null() {
        &[]
    } else {
        // SAFETY: the caller's.
        unsafe { std::slice::from_raw_parts(start, count) }
    }
}

/// The tables bound on this thread.
fn bound_tables<R>(f: impl FnOnce(&[LookupTable], &[KnotTable]) -> R) -> R {
    let bound = BOUND.with(Cell::get);
    // SAFETY: `with_tables` binds slices that outlive the call it wraps and
    // unbinds them before they can be dropped; unbound, both are empty.
    let (lookups, knots) = unsafe { (bound_slice(bound.lookups), bound_slice(bound.knots)) };
    f(lookups, knots)
}

/// The variables bound on this thread.
fn bound_variables<R>(f: impl FnOnce(&[f64]) -> R) -> R {
    let bound = BOUND.with(Cell::get);
    // SAFETY: `with_tables_and_variables` binds variables that stay valid
    // for reads while the call it wraps runs, and unbinds them after it;
    // unbound, they are empty.
    f(unsafe { bound_slice(bound.variables) })
}

/// The variables a table of [`Knots::Variables`] reads: from `first`, as
/// many as `count`, when both are whole numbers.
fn knot_range(first: f64, count: f64) -> Option<std::ops::Range<usize>> {
    // Every whole double below 2^53 converts to usize exactly.
    let whole = |value: f64| {
        (value >= 0.0 && value.fract() == 0.0 && value < 9_007_199_254_740_992.0)
            .then_some(value as usize)
    };
    let first = whole(first)?;
    Some(first..first.checked_add(whole(count)?)?)
}

/// The table a table-index operand names, if it names one.
fn table_index(operand: f64, count: usize) -> Option<usize> {
    (operand >= 0.0 && operand.fract() == 0.0 && operand < count as f64).then_some(operand as usize)
}

/// The call's result at `operands`, which must hold [`SpiceCall::arity`]
/// values. Table calls read the tables [`with_tables`] bound.
#[inline]
pub fn evaluate(call: SpiceCall, operands: &[f64]) -> Result<f64, Wide> {
    assert_eq!(operands.len(), call.arity(), "{call:?}");
    match call.function {
        SpiceFunction::Op(op) => Ok(op.eval(operands)),
        SpiceFunction::Waveform(waveform) => {
            let (time, parameters) = operands.split_last().expect("a waveform reads the time");
            Ok(waveform.value(*time, parameters))
        }
        SpiceFunction::Scaled(op) => {
            regular(op.apply(Derivative::from(operands[0]), Derivative::from(operands[1])))
        }
        SpiceFunction::Rule(rule) => {
            let derivative = |index: usize| Derivative::from(operands[index]);
            regular(match rule {
                SpiceRule::ProductRatio => rule.apply(
                    [derivative(0), derivative(2)],
                    &[
                        operands[1],
                        operands[3],
                        operands[4],
                        operands[5],
                        operands[6],
                        operands[7],
                    ],
                ),
                SpiceRule::MultiplyExp => {
                    rule.apply([derivative(0), Derivative::from(0.0)], &operands[1..])
                }
                _ => rule.apply([derivative(1), derivative(3)], &[operands[0], operands[2]]),
            })
        }
        SpiceFunction::Extended(function) => Ok(function.eval(operands)),
        SpiceFunction::Local(function) => Ok(function.eval(operands)),
        SpiceFunction::Table(function, Knots::Operands) => {
            let leading = 1 + function.derivative_operands();
            table_over(function, operands, &operands[leading..])
        }
        SpiceFunction::Table(function, Knots::Variables) => bound_variables(|variables| {
            // A kernel names only variables it stored; nothing else does.
            let Some(knots) =
                knot_range(operands[0], operands[1]).and_then(|range| variables.get(range))
            else {
                return Ok(f64::NAN);
            };
            table_over(function, &operands[2..], knots)
        }),
        SpiceFunction::Table(function, Knots::Instance) => bound_tables(|_, tables| {
            let Some(table) = table_index(operands[0], tables.len()).map(|index| &tables[index])
            else {
                return Ok(f64::NAN);
            };
            let operands = &operands[1..];
            if function.reads_pairs() {
                table_pairs(function, operands, &table.pairs)
            } else {
                Ok(table_flat(function, operands[0], &table.flat))
            }
        }),
        SpiceFunction::Lookup(function) => bound_tables(|tables, _| {
            // The VM reads a table the program does not hold as zero.
            let Some(table) = table_index(operands[0], tables.len()).map(|index| &tables[index])
            else {
                return Ok(0.0);
            };
            let dialect = match function {
                LookupFunction::ValueXyce | LookupFunction::SlopeXyce => ExpressionDialect::Xyce,
                _ => ExpressionDialect::Ngspice,
            };
            let (value, slope) =
                lookup_table_interpolate_with_derivative(operands[1], table, dialect);
            Ok(match function {
                LookupFunction::Value | LookupFunction::ValueXyce => value,
                LookupFunction::Slope | LookupFunction::SlopeXyce => slope,
            })
        }),
        SpiceFunction::Rounding(op) => Ok(rounding_bound(op, operands)),
        SpiceFunction::SdtRounding => {
            let [accepted_input, input, dt, value, input_bound] = *operands else {
                unreachable!("the arity was checked")
            };
            Ok(sdt_rounding_bound(
                accepted_input,
                input,
                dt,
                value,
                input_bound,
            ))
        }
        SpiceFunction::Jet(op) => Ok(apply_jet(op, operands)),
    }
}

/// The rounding bound of `op`'s value over `operands`: its operands, its
/// value, then their bounds.
fn rounding_bound(op: SpiceOp, operands: &[f64]) -> f64 {
    match *operands {
        [a, r, mu_a] => unary_rounding_bound(op, a, r, mu_a),
        [a, b, r, mu_a, mu_b] => binary_rounding_bound(op, a, b, r, mu_a, mu_b),
        [value, lower, upper, _, mu_value, mu_lower, mu_upper] => {
            // Only Xyce limits differently from the other dialects.
            let dialect = match op {
                SpiceOp::Limit => ExpressionDialect::Ngspice,
                SpiceOp::XyceLimit => ExpressionDialect::Xyce,
                _ => return f64::INFINITY,
            };
            limit_rounding_bound(dialect, value, lower, upper, mu_value, mu_lower, mu_upper)
        }
        _ => unreachable!("the arity was checked"),
    }
}

/// A table function of `x` (and `dx`), which `leading` holds, over `knots`.
fn table_over(function: TableFunction, leading: &[f64], knots: &[f64]) -> Result<f64, Wide> {
    if function.reads_pairs() {
        let pairs = knots
            .chunks_exact(2)
            .map(|pair| (pair[0], pair[1]))
            .collect::<Vec<_>>();
        table_pairs(function, leading, &pairs)
    } else {
        Ok(table_flat(function, leading[0], knots))
    }
}

/// The VM's table function at `x` over its knot operands.
fn table_flat(function: TableFunction, x: f64, knots: &[f64]) -> f64 {
    match function {
        TableFunction::Pwl => pwl_interpolate_from_args(x, knots),
        _ => table_interpolate_from_args(x, knots),
    }
}

/// The derivative evaluator's table function over `(x[, dx])` and `pairs`.
fn table_pairs(
    function: TableFunction,
    operands: &[f64],
    pairs: &[(f64, f64)],
) -> Result<f64, Wide> {
    let x = operands[0];
    let dx = match function.derivative_operands() {
        0 => Derivative::from(0.0),
        1 => Derivative::from(operands[1]),
        _ => Derivative::from_parts([operands[1], operands[2]]),
    };
    let evaluator = match function {
        TableFunction::Pwl
        | TableFunction::PwlWalk
        | TableFunction::PwlDerivative
        | TableFunction::PwlExtended
        | TableFunction::PwlExtendedExponent => pwl_points_with_derivative,
        _ => table_points_with_derivative,
    };
    let Some((value, derivative)) = evaluator(x, dx, pairs) else {
        return Err(Wide);
    };
    match function {
        TableFunction::TableDerivative | TableFunction::PwlDerivative => regular(derivative),
        TableFunction::TableExtended | TableFunction::PwlExtended => Ok(Part::Value.of(derivative)),
        TableFunction::TableExtendedExponent | TableFunction::PwlExtendedExponent => {
            Ok(Part::Exponent.of(derivative))
        }
        _ => Ok(value),
    }
}

#[inline]
fn regular(derivative: Derivative) -> Result<f64, Wide> {
    derivative.regular().ok_or(Wide)
}

/// Native helpers: one function per register-passed call, and one
/// operand-array helper for the rest.
#[cfg(feature = "native")]
pub(crate) mod native {
    use super::{SpiceCall, SpiceFunction, evaluate};
    use crate::native::EvalContext;
    use rspice_veriloga_runtime::spice_expr::SpiceOp;

    pub(crate) type UnaryHelper = extern "C" fn(f64) -> f64;
    pub(crate) type BinaryHelper = extern "C" fn(f64, f64) -> f64;

    extern "C" fn unary<const INDEX: usize>(a: f64) -> f64 {
        SpiceOp::ALL[INDEX].eval(&[a])
    }

    extern "C" fn binary<const INDEX: usize>(a: f64, b: f64) -> f64 {
        SpiceOp::ALL[INDEX].eval(&[a, b])
    }

    /// The register helper of a one-operand table operation.
    pub(crate) fn unary_helper(call: SpiceCall) -> Option<UnaryHelper> {
        let SpiceFunction::Op(op) = call.function else {
            return None;
        };
        if op.arity() != 1 {
            return None;
        }
        let index = op as usize;
        Some(match index {
            0 => unary::<0>,
            1 => unary::<1>,
            2 => unary::<2>,
            3 => unary::<3>,
            4 => unary::<4>,
            5 => unary::<5>,
            6 => unary::<6>,
            7 => unary::<7>,
            8 => unary::<8>,
            9 => unary::<9>,
            10 => unary::<10>,
            11 => unary::<11>,
            12 => unary::<12>,
            13 => unary::<13>,
            14 => unary::<14>,
            15 => unary::<15>,
            16 => unary::<16>,
            17 => unary::<17>,
            18 => unary::<18>,
            19 => unary::<19>,
            20 => unary::<20>,
            21 => unary::<21>,
            22 => unary::<22>,
            23 => unary::<23>,
            24 => unary::<24>,
            25 => unary::<25>,
            26 => unary::<26>,
            27 => unary::<27>,
            28 => unary::<28>,
            29 => unary::<29>,
            30 => unary::<30>,
            31 => unary::<31>,
            32 => unary::<32>,
            33 => unary::<33>,
            34 => unary::<34>,
            35 => unary::<35>,
            36 => unary::<36>,
            37 => unary::<37>,
            38 => unary::<38>,
            _ => return None,
        })
    }

    /// The register helper of a two-operand table operation.
    pub(crate) fn binary_helper(call: SpiceCall) -> Option<BinaryHelper> {
        let SpiceFunction::Op(op) = call.function else {
            return None;
        };
        if op.arity() != 2 {
            return None;
        }
        Some(match op as usize {
            39 => binary::<39>,
            40 => binary::<40>,
            41 => binary::<41>,
            42 => binary::<42>,
            43 => binary::<43>,
            44 => binary::<44>,
            45 => binary::<45>,
            46 => binary::<46>,
            47 => binary::<47>,
            48 => binary::<48>,
            49 => binary::<49>,
            50 => binary::<50>,
            51 => binary::<51>,
            52 => binary::<52>,
            53 => binary::<53>,
            54 => binary::<54>,
            55 => binary::<55>,
            56 => binary::<56>,
            57 => binary::<57>,
            60 => binary::<60>,
            61 => binary::<61>,
            62 => binary::<62>,
            _ => return None,
        })
    }

    /// The operand-array helper: every call [`SpiceCall::uses_register_helper`]
    /// refuses. A [`super::Wide`] result marks the evaluation failed, which
    /// the kernel's caller reads once the kernel returns.
    ///
    /// # Safety
    ///
    /// `operands` points at the call's operands and `ctx` at the dispatching
    /// context, as the generated call site passes them.
    pub(crate) unsafe extern "C" fn operand_array_helper(
        operands: *const f64,
        ctx: *const EvalContext,
        descriptor: usize,
    ) -> f64 {
        let Some(call) = SpiceCall::from_descriptor(descriptor) else {
            mark_wide(ctx);
            return f64::NAN;
        };
        // SAFETY: the call site stores exactly `arity` operands there.
        let operands = unsafe { std::slice::from_raw_parts(operands, call.arity()) };
        evaluate(call, operands).unwrap_or_else(|_| {
            mark_wide(ctx);
            f64::NAN
        })
    }

    fn mark_wide(ctx: *const EvalContext) {
        // SAFETY: a non-null context is the dispatching one, exclusively ours.
        if let Some(ctx) = unsafe { ctx.as_ref() } {
            ctx.runtime_status.mark_failed();
        }
    }
}

/// The calls and operands every backend's differential check visits.
#[cfg(test)]
pub(crate) mod differential {
    use super::{
        ExtendedFunction, KnotTable, Knots, LocalFunction, LookupFunction, ScaledOp, SpiceCall,
        SpiceFunction, SpiceRule, TableFunction, WAVEFORMS,
    };
    use rspice_veriloga_runtime::spice_expr::grid::{Points, edges};
    use rspice_veriloga_runtime::spice_expr::{JetOp, LookupInterpolation, LookupTable, SpiceOp};
    use std::sync::Arc;

    /// Random operand tuples per call, beyond the edge products.
    const RANDOM_POINTS: usize = 20_000;

    /// Every call a backend compiles: each table operation, each waveform at
    /// every parameter count it accepts, each scaled operation, each rule,
    /// each local function, each inline-table function at a few knot counts
    /// and against the caller's tables, each lookup, and each rounding bound.
    pub(crate) fn calls() -> Vec<SpiceCall> {
        let mut calls = SpiceOp::ALL
            .iter()
            .map(|&op| SpiceCall::op(op))
            .collect::<Vec<_>>();
        for waveform in WAVEFORMS {
            calls.extend(
                (0..=u8::MAX as usize)
                    .filter_map(|arity| SpiceCall::new(SpiceFunction::Waveform(waveform), arity)),
            );
        }
        calls.extend(ScaledOp::ALL.map(SpiceCall::scaled));
        calls.extend(SpiceRule::ALL.map(SpiceCall::rule));
        calls.extend(LocalFunction::ALL.map(SpiceCall::local));
        for function in TableFunction::ALL {
            for arity in 0..=10 {
                calls.extend(SpiceCall::new(
                    SpiceFunction::Table(function, Knots::Operands),
                    arity,
                ));
            }
            calls.extend((0..=3).filter_map(|arity| {
                SpiceCall::new(SpiceFunction::Table(function, Knots::Instance), arity)
            }));
        }
        calls.extend(
            LookupFunction::ALL
                .map(|function| SpiceCall::new(SpiceFunction::Lookup(function), 2).expect("two")),
        );
        calls.extend(SpiceOp::ALL.iter().map(|&op| {
            SpiceCall::new(SpiceFunction::Rounding(op), 2 * op.arity() + 1).expect("its arity")
        }));
        calls.push(SpiceCall::new(SpiceFunction::SdtRounding, 5).expect("five"));
        // With no tape bound, as in these checks, a jet call answers a fixed
        // status.
        calls.extend(JetOp::ALL.map(|op| SpiceCall::new(SpiceFunction::Jet(op), 4).expect("four")));
        calls.extend((0..ExtendedFunction::COUNT).map(|index| {
            let function = ExtendedFunction::from_index(index).expect("a function's number");
            assert_eq!(function.index(), index);
            SpiceCall::new(SpiceFunction::Extended(function), function.arity()).expect("its arity")
        }));
        calls
    }

    /// The lookup tables the differential checks bind: each interpolation,
    /// at one knot and more.
    pub(crate) fn lookup_tables() -> Vec<LookupTable> {
        let points = |points: &[(f64, f64)]| Arc::<[(f64, f64)]>::from(points);
        let four = [(-1.0, 2.0), (0.0, -0.5), (0.5, 1.0e-3), (2.0, 4.0)];
        let coefficients = |count: usize| -> Arc<[[f64; 3]]> {
            (0..count)
                .map(|index| {
                    let index = index as f64;
                    [0.5 - index, 0.25 * index, -0.125]
                })
                .collect()
        };
        let table = |points, interpolation| LookupTable {
            points,
            interpolation,
            transient_breakpoints: false,
        };
        vec![
            table(points(&[(0.0, 1.5)]), LookupInterpolation::Linear),
            table(points(&four), LookupInterpolation::Linear),
            table(
                points(&four),
                LookupInterpolation::NaturalCubic {
                    second_derivatives: Arc::from([0.0, 1.5, -2.0, 0.0].as_slice()),
                },
            ),
            table(
                points(&four),
                LookupInterpolation::Akima {
                    coefficients: coefficients(3),
                },
            ),
            table(
                points(&four),
                LookupInterpolation::Wodicka {
                    coefficients: coefficients(3),
                },
            ),
            table(
                points(&four),
                LookupInterpolation::Barycentric {
                    weights: Arc::from([1.0, -3.0, 3.0, -1.0].as_slice()),
                },
            ),
        ]
    }

    /// The inline tables of literal knots the differential checks bind:
    /// ascending, descending, repeated and NaN knots, and a trailing half
    /// pair the VM ignores.
    pub(crate) fn knot_tables() -> Vec<KnotTable> {
        [
            &[0.0, 1.0, 1.0, 3.0][..],
            &[-2.0, 0.5, -1.0, -1.0, 0.0, 0.0, 1.0, 2.5, 3.0, 2.5][..],
            &[2.0, 1.0, 0.0, -1.0, -2.0, 4.0][..],
            &[0.0, 1.0, 0.0, 2.0, 1.0, 3.0][..],
            &[0.0, f64::NAN, 1.0, 2.0][..],
            &[-1.0, 1.0, 1.0, -1.0, 7.0][..],
        ]
        .map(KnotTable::new)
        .to_vec()
    }

    /// The operand tuples `call` is checked on: [`points`], with a table
    /// index as the first operand of a call that reads one, the last index
    /// naming no table.
    pub(crate) fn operands(call: SpiceCall, seed: u64) -> Vec<Vec<f64>> {
        let tables = match call.function() {
            SpiceFunction::Table(_, Knots::Instance) => knot_tables().len(),
            SpiceFunction::Lookup(_) => lookup_tables().len(),
            _ => return points(call.arity(), seed),
        };
        let mut tuples = points(call.arity(), seed);
        for (index, tuple) in tuples.iter_mut().enumerate() {
            tuple[0] = (index % (tables + 1)) as f64;
        }
        tuples
    }

    /// The operand tuples `arity` operands are checked on: every tuple of
    /// edges up to three operands, then random tuples drawing each operand
    /// from the edges one time in four and from [`Points`] otherwise.
    pub(crate) fn points(arity: usize, seed: u64) -> Vec<Vec<f64>> {
        let edges = edges();
        let mut tuples = Vec::new();
        if arity <= 3 {
            let mut tuple = vec![0usize; arity];
            loop {
                tuples.push(tuple.iter().map(|&index| edges[index]).collect());
                let Some(position) = tuple.iter().rposition(|&index| index + 1 < edges.len())
                else {
                    break;
                };
                tuple[position] += 1;
                tuple[position + 1..].fill(0);
            }
        }
        let mut random = Points::new(seed);
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        for _ in 0..RANDOM_POINTS {
            tuples.push(
                (0..arity)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        if state & 3 == 0 {
                            edges[(state >> 2) as usize % edges.len()]
                        } else {
                            random.next().expect("an endless stream")
                        }
                    })
                    .collect(),
            );
        }
        tuples
    }
}
