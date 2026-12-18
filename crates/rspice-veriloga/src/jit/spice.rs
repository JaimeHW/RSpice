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
//! - **Pure** functions ([`SpiceFunction::Op`], [`SpiceFunction::Waveform`])
//!   depend only on their operands and return a double for every input, NaN
//!   included.
//! - **Checked** functions ([`SpiceFunction::Scaled`], [`SpiceFunction::Rule`])
//!   compute a derivative in the extended-range arithmetic the derivative
//!   evaluator uses ([`Derivative`]). They return the ordinary double whenever
//!   that arithmetic's result is an ordinary double, and otherwise report
//!   [`Wide`]: the compiled code's plain doubles can no longer stand for the
//!   evaluator's retained exponent, and the caller must take the result from
//!   the evaluator instead.
//!
//! [`NativeOp::SpiceCall`]: crate::jit::expr::NativeOp::SpiceCall

use rspice_veriloga_runtime::spice_expr::{Derivative, SpiceOp, SpiceWaveform};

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
}

/// A derivative rule whose arithmetic is more than one [`ScaledOp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpiceRule {
    /// [`Derivative::product_ratio`] over
    /// `(d0, f0, d1, f1, g0, h0, g1, h1)`: `(d0·f0 + d1·f1) / (g0·h0 + g1·h1)`.
    ProductRatio,
    /// [`Derivative::multiply_exp`] over `(d, argument)`: `d · exp(argument)`.
    MultiplyExp,
}

impl SpiceRule {
    /// Every rule.
    pub const ALL: [Self; 2] = [Self::ProductRatio, Self::MultiplyExp];

    const fn arity(self) -> usize {
        match self {
            Self::ProductRatio => 8,
            Self::MultiplyExp => 2,
        }
    }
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
#[cfg(any(feature = "native", target_arch = "wasm32", test))]
const CODE_FAMILY: u32 = 0xff00;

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
        }
    }
}

/// The extended-range derivative arithmetic left the ordinary doubles: the
/// derivative has to come from the evaluator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wide;

/// One call: the function and how many operands it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SpiceCall {
    function: SpiceFunction,
    arity: u8,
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
            arity: u8::try_from(arity).ok()?,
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

    pub fn function(self) -> SpiceFunction {
        self.function
    }

    pub fn arity(self) -> usize {
        usize::from(self.arity)
    }

    /// Whether the call can report [`Wide`].
    pub fn is_checked(self) -> bool {
        matches!(
            self.function,
            SpiceFunction::Scaled(_) | SpiceFunction::Rule(_)
        )
    }

    /// Whether the backends pass the operands in registers to a helper of
    /// one or two doubles, rather than through an operand array: the table
    /// operations of one or two operands.
    pub(crate) fn uses_register_helper(self) -> bool {
        matches!(self.function, SpiceFunction::Op(_)) && self.arity <= 2
    }

    /// The function code and operand count in one word, as the native
    /// operand-array helper receives them.
    #[cfg(feature = "native")]
    pub(crate) fn descriptor(self) -> usize {
        self.function.code() as usize | (usize::from(self.arity) << 16)
    }

    #[cfg(feature = "native")]
    pub(crate) fn from_descriptor(descriptor: usize) -> Option<Self> {
        let code = u32::try_from(descriptor & 0xffff).ok()?;
        Self::new(SpiceFunction::from_code(code)?, descriptor >> 16)
    }
}

/// The call's result at `operands`, which must hold [`SpiceCall::arity`]
/// values.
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
            let (a, b) = (Derivative::from(operands[0]), Derivative::from(operands[1]));
            regular(match op {
                ScaledOp::Add => a + b,
                ScaledOp::Mul => a * b,
                ScaledOp::Div => a / b,
            })
        }
        SpiceFunction::Rule(SpiceRule::ProductRatio) => {
            let [d0, f0, d1, f1, g0, h0, g1, h1] = operands else {
                unreachable!("the arity was checked")
            };
            regular(Derivative::product_ratio(
                [(Derivative::from(*d0), *f0), (Derivative::from(*d1), *f1)],
                [(*g0, *h0), (*g1, *h1)],
            ))
        }
        SpiceFunction::Rule(SpiceRule::MultiplyExp) => {
            regular(Derivative::from(operands[0]).multiply_exp(operands[1]))
        }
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
    use super::{ScaledOp, SpiceCall, SpiceFunction, SpiceRule, WAVEFORMS};
    use rspice_veriloga_runtime::spice_expr::SpiceOp;
    use rspice_veriloga_runtime::spice_expr::grid::{Points, edges};

    /// Random operand tuples per call, beyond the edge products.
    const RANDOM_POINTS: usize = 20_000;

    /// Every call a backend compiles: each table operation, each waveform at
    /// every parameter count it accepts, each scaled operation and each rule.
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
        calls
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
