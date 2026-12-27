//! Reference interpreter for a [`CfgFunction`].
//!
//! The thing every backend is checked against. A generated device is fast and
//! opaque; this is slow and obviously correct, so a disagreement between them
//! is a backend bug by construction rather than an argument about which one to
//! believe.
//!
//! It is generic over the scalar so the same walk serves two purposes: `f64`
//! evaluates the primal, and a dual or complex-step scalar gives derivatives
//! that were computed by a *different* mechanism than the derivative pass —
//! which is the only kind of check on an AD implementation worth having.
//!
//! ## Leaves are computed on demand
//!
//! Constants, parameters, node potentials and the like belong to no block, by
//! design: every block may read them and none owns them. So a read that finds
//! no value asks whether the value is a leaf before reporting it undefined.

use rspice_veriloga_runtime::PortableMath as _;
use rspice_veriloga_runtime::{LIMEXP_MAX, LIMEXP_THRESHOLD, LIMITED_EXP_THRESHOLD};
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet};

use super::cfg::{
    CfgBinaryOp, CfgFunction, CfgLaplaceTransfer, CfgTerminator, CfgUnaryOp, CfgValueKind,
    CfgZiPolynomial, is_leaf_kind,
};
use super::{BlockId, ExprId, ValueId};

/// The arithmetic a CFG needs from its scalar type.
///
/// Predicates go through [`Self::real`] rather than being part of the trait, so
/// a derivative-carrying scalar branches on its value and not on its
/// infinitesimal part — which is what makes a dual number reproduce the primal
/// walk exactly.
pub trait CfgScalar: Copy {
    fn from_f64(value: f64) -> Self;
    fn real(self) -> f64;

    /// The primal keeps the first operand's signed zero. Scalars carrying
    /// a tangent use the second operand's perturbation (LRM 2.4 §4.3.1).
    fn extremum_tie(self, _second: Self) -> Self {
        self
    }

    /// A proven zero, including every derivative component. A zero real
    /// part alone does not make a complex-step coefficient inactive.
    fn is_exact_zero(self) -> bool {
        false
    }

    fn neg(self) -> Self;
    fn add(self, rhs: Self) -> Self;
    fn sub(self, rhs: Self) -> Self;
    fn mul(self, rhs: Self) -> Self;
    fn div(self, rhs: Self) -> Self;
    /// Product ratio with no binary64 intermediate product range restriction.
    fn product_ratio(self, b: Self, c: Self, d: Self) -> Self {
        scaled_product_ratio(self, b, c, d)
    }
    fn sum_products_div(terms: &[[Self; 2]], divisor: Self) -> Self {
        scaled_sum_products_div(terms, divisor)
    }
    fn rem(self, rhs: Self) -> Self;
    fn powf(self, rhs: Self) -> Self;
    fn hypot(self, rhs: Self) -> Self;
    /// `self.atan2(rhs)`, with `self` the ordinate and `rhs` the abscissa.
    fn atan2(self, rhs: Self) -> Self;

    fn exp(self) -> Self;
    fn exp_m1(self) -> Self;
    fn ln_1p(self) -> Self;
    fn ln(self) -> Self;
    fn log10(self) -> Self;
    fn sqrt(self) -> Self;
    fn abs(self) -> Self;
    fn sin(self) -> Self;
    fn cos(self) -> Self;
    fn tan(self) -> Self;
    fn sinh(self) -> Self;
    fn cosh(self) -> Self;
    fn tanh(self) -> Self;
    fn asin(self) -> Self;
    fn acos(self) -> Self;
    fn atan(self) -> Self;
    fn asinh(self) -> Self;
    fn acosh(self) -> Self;
    fn atanh(self) -> Self;
    fn floor(self) -> Self;
    fn ceil(self) -> Self;

    /// `exp`, made linear past the threshold: the generic reading of
    /// [`rspice_veriloga_runtime::rspice_limexp`], whose two constants it
    /// shares.
    fn limexp(self) -> Self {
        if self.real() < LIMEXP_THRESHOLD {
            self.exp()
        } else {
            let scale = Self::from_f64(LIMEXP_MAX);
            let excess = self.sub(Self::from_f64(LIMEXP_THRESHOLD));
            scale.mul(excess.add(Self::from_f64(1.0)))
        }
    }

    /// The compact-model bounded exponential, clamped at both ends.
    fn limited_exp(self) -> Self {
        if self.real() > LIMITED_EXP_THRESHOLD {
            let scale = Self::from_f64(LIMEXP_MAX);
            let excess = self.sub(Self::from_f64(LIMITED_EXP_THRESHOLD));
            scale.mul(excess.add(Self::from_f64(1.0)))
        } else if self.real() < -LIMITED_EXP_THRESHOLD {
            Self::from_f64(LIMITED_EXP_FLOOR)
        } else {
            self.exp()
        }
    }

    fn limited_exp_derivative(self) -> Self {
        if self.real() > LIMITED_EXP_THRESHOLD {
            Self::from_f64(LIMEXP_MAX)
        } else if self.real() < -LIMITED_EXP_THRESHOLD {
            Self::from_f64(0.0)
        } else {
            self.exp()
        }
    }
}

/// Normalize each factor by an exact power of two before performing arithmetic
/// in a derivative-carrying or wider reference scalar. The scale depends only
/// on the real projection and is fixed for the scalar's infinitesimal part.
pub(crate) fn scaled_product_ratio<S: CfgScalar>(a: S, b: S, c: S, d: S) -> S {
    let factors = [a, b, c, d];
    if factors.iter().any(|value| !value.real().is_finite()) || c.real() == 0.0 || d.real() == 0.0 {
        return a.mul(b).div(c.mul(d));
    }
    let mut exponent = 0;
    let normalized = factors.map(|value| {
        let power = reference_exponent(value.real());
        (scale_reference(value, -power), power)
    });
    for (index, (_, power)) in normalized.iter().enumerate() {
        exponent += if index < 2 { *power } else { -*power };
    }
    scale_reference(
        normalized[0]
            .0
            .mul(normalized[1].0)
            .div(normalized[2].0.mul(normalized[3].0)),
        exponent,
    )
}

fn scaled_sum_products_div<S: CfgScalar>(terms: &[[S; 2]], divisor: S) -> S {
    if !divisor.real().is_finite()
        || divisor.real() == 0.0
        || terms.iter().flatten().any(|x| !x.real().is_finite())
    {
        return terms
            .iter()
            .map(|&[a, b]| a.mul(b))
            .reduce(|a, b| a.add(b))
            .unwrap_or_else(|| S::from_f64(0.0))
            .div(divisor);
    }
    let powers = terms
        .iter()
        .map(|&[a, b]| (reference_exponent(a.real()), reference_exponent(b.real())))
        .collect::<Vec<_>>();
    let largest = powers.iter().map(|&(a, b)| a + b).max().unwrap_or(0);
    let sum = terms
        .iter()
        .zip(powers)
        .map(|(&[a, b], (pa, pb))| {
            let product = scale_reference(a, -pa).mul(scale_reference(b, -pb));
            scale_reference(product, pa + pb - largest)
        })
        .reduce(|a, b| a.add(b))
        .unwrap_or_else(|| S::from_f64(0.0));
    let denominator_power = reference_exponent(divisor.real());
    scale_reference(
        sum.div(scale_reference(divisor, -denominator_power)),
        largest - denominator_power,
    )
}

fn reference_exponent(value: f64) -> i32 {
    let bits = value.abs().to_bits();
    let biased = (bits >> 52) as i32;
    if bits == 0 {
        0
    } else if biased == 0 {
        63 - bits.leading_zeros() as i32 - 1074
    } else {
        biased - 1023
    }
}

fn scale_reference<S: CfgScalar>(mut value: S, mut power: i32) -> S {
    while power != 0 {
        let step = power.clamp(-512, 512);
        value = value.mul(S::from_f64(f64::from_bits(((step + 1023) as u64) << 52)));
        power -= step;
    }
    value
}

const LIMITED_EXP_FLOOR: f64 = rspice_veriloga_runtime::LIMITED_EXP_FLOOR;

impl CfgScalar for f64 {
    fn from_f64(value: f64) -> Self {
        value
    }
    fn real(self) -> f64 {
        self
    }
    fn is_exact_zero(self) -> bool {
        self == 0.0
    }
    fn neg(self) -> Self {
        -self
    }
    fn add(self, rhs: Self) -> Self {
        self + rhs
    }
    fn sub(self, rhs: Self) -> Self {
        self - rhs
    }
    fn mul(self, rhs: Self) -> Self {
        self * rhs
    }
    fn div(self, rhs: Self) -> Self {
        self / rhs
    }
    fn product_ratio(self, b: Self, c: Self, d: Self) -> Self {
        rspice_veriloga_runtime::arithmetic::product_ratio(self, b, c, d)
    }
    fn sum_products_div(terms: &[[Self; 2]], divisor: Self) -> Self {
        rspice_veriloga_runtime::arithmetic::sum_products_div(terms, divisor)
    }
    fn rem(self, rhs: Self) -> Self {
        self % rhs
    }
    fn powf(self, rhs: Self) -> Self {
        self.va_powf(rhs)
    }
    fn hypot(self, rhs: Self) -> Self {
        self.va_hypot(rhs)
    }
    fn atan2(self, rhs: Self) -> Self {
        self.va_atan2(rhs)
    }
    fn exp(self) -> Self {
        self.va_exp()
    }
    fn exp_m1(self) -> Self {
        self.va_exp_m1()
    }
    fn ln_1p(self) -> Self {
        self.va_ln_1p()
    }
    fn ln(self) -> Self {
        self.va_ln()
    }
    fn log10(self) -> Self {
        self.va_log10()
    }
    fn sqrt(self) -> Self {
        f64::sqrt(self)
    }
    fn abs(self) -> Self {
        f64::abs(self)
    }
    fn sin(self) -> Self {
        self.va_sin()
    }
    fn cos(self) -> Self {
        self.va_cos()
    }
    fn tan(self) -> Self {
        self.va_tan()
    }
    fn sinh(self) -> Self {
        self.va_sinh()
    }
    fn cosh(self) -> Self {
        self.va_cosh()
    }
    fn tanh(self) -> Self {
        self.va_tanh()
    }
    fn asin(self) -> Self {
        self.va_asin()
    }
    fn acos(self) -> Self {
        self.va_acos()
    }
    fn atan(self) -> Self {
        self.va_atan()
    }
    fn asinh(self) -> Self {
        self.va_asinh()
    }
    fn acosh(self) -> Self {
        self.va_acosh()
    }
    fn atanh(self) -> Self {
        self.va_atanh()
    }
    fn floor(self) -> Self {
        f64::floor(self)
    }
    fn ceil(self) -> Self {
        f64::ceil(self)
    }
}

/// Everything a CFG can read that is not defined inside it.
#[derive(Debug, Clone, Default)]
pub struct CfgEvalInputs<S> {
    /// Parameter values, indexed by `ParamId`.
    pub parameters: Vec<S>,
    /// Which parameters the instance set, indexed by `ParamId`.
    pub parameter_given: Vec<bool>,
    /// External-terminal connection state, indexed by canonical port ordinal.
    pub port_connected: Vec<bool>,
    /// Accepted event-controlled procedural state, in dense generated slot
    /// order.
    pub event_state: Vec<S>,
    /// Node potentials, indexed by `NodeId`.
    pub node_potentials: Vec<S>,
    /// Declared-branch flows, indexed by `BranchId`.
    pub branch_flows: Vec<S>,
    /// Branch-unknown flows, indexed by `BranchUnknownId`.
    pub branch_unknown_flows: Vec<S>,
    pub temperature: S,
    pub thermal_voltage: S,
    /// k/q, which `$vt(T)` multiplies its temperature by.
    pub thermal_voltage_per_kelvin: S,
    pub multiplicity: S,
    pub time: S,
    /// Analysis names that are active, lowercased.
    pub analyses: HashSet<SmolStr>,
    /// Simulator values and availability, shared with executable backends.
    pub simparams: rspice_veriloga_runtime::GeneratedSimulationParameters,
    /// What `ddt` returns. Zero for a static evaluation, which is what the
    /// primal goldens are; the transient companion form is the backend's job,
    /// not the interpreter's.
    pub ddt: S,
    /// The integration rule's `d/dt` coefficient. Zero alongside [`Self::ddt`]
    /// for a static evaluation, so a reactive branch contributes nothing to
    /// either the residual or the Jacobian.
    pub ddt_scale: S,
    /// What `idt` returns, and the `dt` it accumulates by. Zero alongside
    /// [`Self::ddt`] for the same reason: a static evaluation has no step to
    /// integrate over, and the running total is per-instance history the
    /// interpreter does not keep.
    pub idt: S,
    pub idt_scale: S,
    /// Optional per-site local weights for integrand, initial-condition and
    /// modulus derivatives. DDT sites use the first weight for their input.
    /// With no history owner, omitted sites retain the supplied `ddt_scale`
    /// or `idt_scale` and zero initial-condition/modulus weights.
    pub integral_derivatives: HashMap<ExprId, [S; 3]>,
    /// Results supplied for stateful event controls, keyed by their canonical
    /// call expression. The reference interpreter has no accepted-history
    /// owner, so omitted sites evaluate false while still evaluating every
    /// operand on the executed path.
    pub event_controls: HashMap<ExprId, S>,
    /// What coarser invalidation stages cached, by slot. Empty for a whole
    /// unsplit function, which reads no slot.
    pub staged: Vec<S>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CfgEvalSnapshot<S> {
    /// Every scalar value that the executed path defined.
    pub values: Vec<Option<S>>,
    /// Every packed derivative the executed path defined, laid out over the
    /// value's shape. Held apart from the scalars rather than in one enum so
    /// reading a scalar stays a `Copy`.
    pub lanes: Vec<Option<Vec<S>>>,
}

impl<S: Copy> CfgEvalSnapshot<S> {
    pub fn value(&self, id: ValueId) -> Option<S> {
        self.values.get(usize::from(id)).copied().flatten()
    }

    /// A packed derivative, in its shape's layout order.
    pub fn lanes(&self, id: ValueId) -> Option<&[S]> {
        self.lanes.get(usize::from(id))?.as_deref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CfgEvalError {
    CircularIntegration(rspice_veriloga_runtime::GeneratedIdtModCandidateError),
    SimulationParameter(rspice_veriloga_runtime::SimulationParameter),
    InvalidDiscreteValue {
        reason: &'static str,
    },
    InvalidDerivative {
        reason: &'static str,
    },
    AnalogEffectInNumericalEvaluation(ValueId),
    UndefinedValue(ValueId),
    UnterminatedBlock(BlockId),
    MissingInput(&'static str, usize),
    /// A `ddx` reached evaluation, which means the derivative pass has not run.
    UndifferentiatedDdx(ValueId),
    /// The path did not reach a `Return` within the step budget, which for a
    /// well-formed model means a loop whose condition never falsifies.
    StepLimitExceeded(usize),
    /// A discrete-domain construct reached the analog interpreter.
    ///
    /// This interpreter evaluates one analog body to a number. A process is
    /// not that: it suspends, it reads signals that change while it is
    /// suspended, and it has no single value to return. Running one needs the
    /// event kernel, so meeting one here is a routing bug rather than a model
    /// the interpreter merely does not support, and it says so.
    DigitalConstructInAnalogEvaluation {
        what: &'static str,
    },
    /// A runtime index violates conversion, declared bounds or storage limits.
    ArrayIndex(String),
    /// An analog bitwise or shift operand is not a representable `integer`.
    ///
    /// Reported rather than substituted. Verilog-AMS defines these operators
    /// over signed 32-bit values, and an operand that is infinite or past
    /// `i32::MAX` names no such value — clamping it would answer the question
    /// with a number the standard does not license.
    ///
    /// The reason is a fixed string rather than the runtime's own error type:
    /// `crate::integer_runtime` is a private module, and widening it to carry
    /// one variant of a public error would put its whole vocabulary on this
    /// crate's surface.
    IntegerOperand {
        reason: &'static str,
    },
    /// A filter's transfer function has no finite zero-frequency gain, so its
    /// equilibrium value is not a number.
    ///
    /// Refused rather than substituted, for the reason a singular DC operating
    /// point is refused: a filter whose denominator vanishes at zero frequency
    /// is an integrator, and an integrator has no equilibrium to report.
    SingularFilterGain(ValueId),
    /// A steady transition still requires valid operands.
    InvalidTransition(String),
    /// The device could not read a filter.
    Filter(String),
}

impl std::fmt::Display for CfgEvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidTransition(reason) | Self::Filter(reason) => f.write_str(reason),
            Self::CircularIntegration(source) => write!(f, "{source}"),
            Self::SimulationParameter(parameter) => write!(
                f,
                "simulation parameter '{}' is unavailable and has no fallback",
                parameter.name()
            ),
            Self::InvalidDiscreteValue { reason } => write!(f, "{reason}"),
            Self::InvalidDerivative { reason } => {
                write!(f, "derivative evaluation failed: {reason}")
            }
            Self::AnalogEffectInNumericalEvaluation(value) => write!(
                f,
                "ordered analog task {value} reached a numerical-only evaluation"
            ),
            Self::UndefinedValue(value) => write!(f, "{value} was read before it was defined"),
            Self::UnterminatedBlock(block) => write!(f, "{block} has no terminator"),
            Self::MissingInput(what, index) => write!(f, "no input supplied for {what} {index}"),
            Self::UndifferentiatedDdx(value) => {
                write!(f, "{value} is a ddx the derivative pass has not resolved")
            }
            Self::StepLimitExceeded(limit) => {
                write!(f, "evaluation did not return within {limit} blocks")
            }
            Self::DigitalConstructInAnalogEvaluation { what } => write!(
                f,
                "{what} is a discrete-domain construct and cannot be evaluated \
                 as part of an analog body"
            ),
            Self::ArrayIndex(reason) => write!(f, "runtime array index failed: {reason:?}"),
            Self::IntegerOperand { reason } => {
                write!(f, "an analog integer operator operand is {reason}")
            }
            Self::SingularFilterGain(value) => write!(
                f,
                "{value} is a filter with no finite zero-frequency gain, so it has no \
                 equilibrium value"
            ),
        }
    }
}

impl std::error::Error for CfgEvalError {}

/// How many block entries one evaluation may make.
///
/// Generous for any compact model — the deepest run-time loops in the shipped
/// corpus iterate in the tens — and finite so a malformed back edge reports
/// rather than hangs.
pub const DEFAULT_STEP_LIMIT: usize = 1_000_000;

#[cfg_attr(feature = "vm-census", track_caller)]
pub fn evaluate<S: CfgScalar>(
    function: &CfgFunction,
    inputs: &CfgEvalInputs<S>,
) -> Result<CfgEvalSnapshot<S>, CfgEvalError> {
    evaluate_with_limit(function, inputs, DEFAULT_STEP_LIMIT)
}

#[cfg_attr(feature = "vm-census", track_caller)]
pub fn evaluate_with_limit<S: CfgScalar>(
    function: &CfgFunction,
    inputs: &CfgEvalInputs<S>,
    step_limit: usize,
) -> Result<CfgEvalSnapshot<S>, CfgEvalError> {
    evaluate_with_outputs(function, inputs, &[], None, step_limit)
}

/// Reads a filter, by the operator that owns its record, from its operands in
/// the order the runtime takes them.
pub(crate) type FilterReader<'a> = dyn FnMut(ExprId, &[f64]) -> Result<f64, String> + 'a;

/// [`evaluate`] on a device: with the outputs a periodic frame supplies, by the
/// index [`CfgValueKind::PeriodicSiteOutput`] names its site by, where a site
/// with none reads its operating-point value, and with every filter read
/// through `filters` instead of at its equilibrium.
#[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
#[cfg_attr(feature = "vm-census", track_caller)]
pub(crate) fn evaluate_on_device<S: CfgScalar>(
    function: &CfgFunction,
    inputs: &CfgEvalInputs<S>,
    periodic_outputs: &[Option<S>],
    filters: &mut FilterReader<'_>,
) -> Result<CfgEvalSnapshot<S>, CfgEvalError> {
    evaluate_with_outputs(
        function,
        inputs,
        periodic_outputs,
        Some(filters),
        DEFAULT_STEP_LIMIT,
    )
}

#[cfg_attr(feature = "vm-census", track_caller)]
fn evaluate_with_outputs<S: CfgScalar>(
    function: &CfgFunction,
    inputs: &CfgEvalInputs<S>,
    periodic_outputs: &[Option<S>],
    filters: Option<&mut FilterReader<'_>>,
    step_limit: usize,
) -> Result<CfgEvalSnapshot<S>, CfgEvalError> {
    rspice_veriloga_runtime::vm_census!("Verilog-A canonical IR interpreter");
    let mut evaluator = Evaluator {
        function,
        inputs,
        periodic_outputs,
        filters,
        values: vec![None; function.values.len()],
        lanes: vec![None; function.values.len()],
    };
    evaluator.run(step_limit)?;
    Ok(CfgEvalSnapshot {
        values: evaluator.values,
        lanes: evaluator.lanes,
    })
}

/// The operator and the operands, in the order the runtime takes them, of a
/// filter or a `last_crossing`: what a device reads from a record of its own.
fn filter_operands(kind: &CfgValueKind) -> Option<(ExprId, Vec<ValueId>)> {
    Some(match kind {
        CfgValueKind::Transition {
            operator,
            input,
            timing: [delay, rise, fall],
        } => (*operator, vec![*input, *delay, *rise, *fall]),
        CfgValueKind::Slew {
            operator,
            input,
            max_rise,
            max_fall,
        } => (
            *operator,
            [*input, *max_rise].into_iter().chain(*max_fall).collect(),
        ),
        CfgValueKind::AbsDelay {
            operator,
            input,
            delay,
            max_delay,
        } => (
            *operator,
            [*input, *delay].into_iter().chain(*max_delay).collect(),
        ),
        CfgValueKind::Laplace {
            operator, input, ..
        } => (*operator, vec![*input]),
        CfgValueKind::Zi {
            operator,
            input,
            numerator,
            denominator,
            period,
            transition,
            first_transition,
            ..
        } => (
            *operator,
            numerator
                .operands()
                .into_iter()
                .chain(denominator.operands())
                .chain([*period, *first_transition, *input, *transition])
                .collect(),
        ),
        CfgValueKind::LastCrossing {
            operator,
            input,
            direction,
        } => (*operator, vec![*input, *direction]),
        _ => return None,
    })
}

struct Evaluator<'a, 'f, S> {
    function: &'a CfgFunction,
    inputs: &'a CfgEvalInputs<S>,
    periodic_outputs: &'a [Option<S>],
    filters: Option<&'a mut FilterReader<'f>>,
    values: Vec<Option<S>>,
    lanes: Vec<Option<Vec<S>>>,
}

impl<S: CfgScalar> Evaluator<'_, '_, S> {
    /// The static solve has no ddt Jacobian, even when the charge has a
    /// singular slope. Multiplying that slope by zero would manufacture
    /// a NaN. Keep per-site integration weights authoritative.
    fn ddt_weight(&self, operator: ExprId) -> Option<S> {
        if let Some(weights) = self.inputs.integral_derivatives.get(&operator) {
            return Some(weights[0]);
        }
        let inputs = self.inputs;
        if inputs.ddt_scale.is_exact_zero() && inputs.ddt.is_exact_zero() {
            None
        } else {
            Some(inputs.ddt_scale)
        }
    }

    fn run(&mut self, step_limit: usize) -> Result<(), CfgEvalError> {
        // A local copy of the shared reference, so walking the graph does not
        // borrow `self` while the value table is being written.
        let function = self.function;

        // Leaves first, all of them, because they belong to no block.
        //
        // Realising them lazily on first reference is enough to compute the
        // graph, but it leaves a leaf that nothing references — a residual or a
        // Jacobian entry that simplified down to a bare node potential —
        // without a value, while the emitter, which writes every leaf into a
        // prologue, produces one. Two backends that disagree about which values
        // exist disagree about the answer, and `bsimbulk` is where that showed.
        for value in &function.values {
            if !is_leaf_kind(&value.kind) {
                continue;
            }
            if value.value_type.shape().is_some() {
                let lanes = self.compute_lanes(value.id)?;
                self.lanes[usize::from(value.id)] = Some(lanes);
            } else {
                let realised = self.compute(value.id)?;
                self.values[usize::from(value.id)] = Some(realised);
            }
        }

        let mut block = function.entry;
        for _ in 0..step_limit {
            for instruction in &function.block(block).instructions {
                let result = instruction.result;
                if function.value(result).value_type.shape().is_some() {
                    let lanes = self.compute_lanes(result)?;
                    self.lanes[usize::from(result)] = Some(lanes);
                } else {
                    let value = self.compute(result)?;
                    self.values[usize::from(result)] = Some(value);
                }
            }

            match &function.block(block).terminator {
                CfgTerminator::Return => return Ok(()),
                CfgTerminator::Unset => return Err(CfgEvalError::UnterminatedBlock(block)),
                CfgTerminator::Wait { .. } => {
                    return Err(CfgEvalError::DigitalConstructInAnalogEvaluation {
                        what: "a process suspension",
                    });
                }
                CfgTerminator::Jump { target, args } => {
                    self.pass_arguments(*target, args)?;
                    block = *target;
                }
                CfgTerminator::Branch {
                    condition,
                    then_target,
                    then_args,
                    else_target,
                    else_args,
                } => {
                    let taken = self.read(*condition)?.real() != 0.0;
                    let (target, args) = if taken {
                        (*then_target, then_args)
                    } else {
                        (*else_target, else_args)
                    };
                    self.pass_arguments(target, args)?;
                    block = target;
                }
            }
        }
        Err(CfgEvalError::StepLimitExceeded(step_limit))
    }

    /// Bind a successor's parameters to the arguments on the edge.
    ///
    /// Read every argument before writing any parameter: a loop that swaps two
    /// carried variables passes each one's old value, and writing in place
    /// would feed the first write into the second read.
    fn pass_arguments(&mut self, target: BlockId, args: &[ValueId]) -> Result<(), CfgEvalError> {
        let mut incoming = Vec::with_capacity(args.len());
        for arg in args {
            if self.function.value(*arg).value_type.shape().is_some() {
                incoming.push(Carried::Lanes(self.read_lanes(*arg)?));
            } else {
                incoming.push(Carried::Scalar(self.read(*arg)?));
            }
        }
        for (param, value) in self.function.block(target).params.iter().zip(incoming) {
            match value {
                Carried::Scalar(value) => self.values[usize::from(*param)] = Some(value),
                Carried::Lanes(lanes) => self.lanes[usize::from(*param)] = Some(lanes),
            }
        }
        Ok(())
    }

    fn read(&mut self, id: ValueId) -> Result<S, CfgEvalError> {
        if let Some(value) = self.values[usize::from(id)] {
            return Ok(value);
        }
        // Leaves live in no block, so this is where they are realised.
        let value = self.compute(id)?;
        self.values[usize::from(id)] = Some(value);
        Ok(value)
    }

    fn transition_input(
        &mut self,
        input: ValueId,
        [delay, rise, fall]: [ValueId; 3],
    ) -> Result<S, CfgEvalError> {
        let value = self.read(input)?;
        rspice_veriloga_runtime::timing_filters::TransitionFilter::validate_operands(
            value.real(),
            0.0,
            self.read(delay)?.real(),
            self.read(rise)?.real(),
            self.read(fall)?.real(),
        )
        .map_err(CfgEvalError::InvalidTransition)?;
        Ok(value)
    }

    /// `H(1)` of a sampled filter, evaluated from its operands.
    ///
    /// In scalar arithmetic rather than from constants, because a `zi_*`
    /// coefficient is an expression — see the contract on
    /// [`CfgValueKind::Zi`]. Both operand forms reduce to a product or a sum
    /// evaluated at `z = 1`: the coefficient form's polynomial is its
    /// coefficient sum there, and the root form's is the product of `1 - r` over
    /// its roots, which is real because the root multiset is conjugate-closed.
    fn zi_dc_gain(
        &mut self,
        id: ValueId,
        numerator: &CfgZiPolynomial,
        denominator: &CfgZiPolynomial,
    ) -> Result<S, CfgEvalError> {
        let numerator = self.zi_polynomial_at_unit_circle(numerator)?;
        let denominator = self.zi_polynomial_at_unit_circle(denominator)?;
        if denominator.real() == 0.0 || !denominator.real().is_finite() {
            return Err(CfgEvalError::SingularFilterGain(id));
        }
        Ok(numerator.div(denominator))
    }

    fn zi_polynomial_at_unit_circle(
        &mut self,
        polynomial: &CfgZiPolynomial,
    ) -> Result<S, CfgEvalError> {
        match polynomial {
            CfgZiPolynomial::Coefficients(values) => {
                let mut total = S::from_f64(0.0);
                for value in values {
                    total = total.add(self.read(*value)?);
                }
                Ok(total)
            }
            CfgZiPolynomial::Roots(values) => {
                let (mut real, mut imaginary) = (S::from_f64(1.0), S::from_f64(0.0));
                for (root_real, root_imaginary) in values {
                    let factor_real = S::from_f64(1.0).sub(self.read(*root_real)?);
                    let factor_imaginary = self.read(*root_imaginary)?.neg();
                    let next_real = real.mul(factor_real).sub(imaginary.mul(factor_imaginary));
                    let next_imaginary = real.mul(factor_imaginary).add(imaginary.mul(factor_real));
                    real = next_real;
                    imaginary = next_imaginary;
                }
                Ok(real)
            }
        }
    }

    fn read_lanes(&mut self, id: ValueId) -> Result<Vec<S>, CfgEvalError> {
        if let Some(lanes) = &self.lanes[usize::from(id)] {
            return Ok(lanes.clone());
        }
        let lanes = self.compute_lanes(id)?;
        self.lanes[usize::from(id)] = Some(lanes.clone());
        Ok(lanes)
    }

    /// A packed derivative, in its shape's layout order.
    fn compute_lanes(&mut self, id: ValueId) -> Result<Vec<S>, CfgEvalError> {
        let width = self
            .function
            .lanes_of(id)
            .ok_or(CfgEvalError::UndefinedValue(id))?
            .len();
        let kind = self.function.value(id).kind.clone();
        Ok(match kind {
            CfgValueKind::IdtModBranchDerivative {
                primal,
                ic,
                modulus,
                offset,
                integral_derivative,
                modulus_derivative,
            } => {
                let [primal, ic, modulus, offset] = [
                    self.read(primal)?.real(),
                    self.read(ic)?.real(),
                    self.read(modulus)?.real(),
                    self.read(offset)?.real(),
                ];
                let integral = self.read_lanes(integral_derivative)?;
                let period = self.read_lanes(modulus_derivative)?;
                integral
                    .into_iter()
                    .zip(period)
                    .map(|(integral, period)| {
                        rspice_veriloga_runtime::evaluate_generated_idtmod_branch_derivative(
                            primal,
                            ic,
                            modulus,
                            offset,
                            integral.real(),
                            period.real(),
                        )
                        .map(S::from_f64)
                        .map_err(CfgEvalError::CircularIntegration)
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
            CfgValueKind::AnalogFileOpen { .. }
            | CfgValueKind::AnalogTask(_)
            | CfgValueKind::AnalogCounter { .. } => {
                return Err(CfgEvalError::AnalogEffectInNumericalEvaluation(id));
            }
            CfgValueKind::DdtDerivative {
                operator,
                primal,
                input_derivative,
            } => {
                self.read(primal)?;
                let mut inputs = self.read_lanes(input_derivative)?;
                match self.ddt_weight(operator) {
                    Some(scale) => inputs.into_iter().map(|input| input.mul(scale)).collect(),
                    None => {
                        inputs.fill(S::from_f64(0.0));
                        inputs
                    }
                }
            }
            CfgValueKind::IntegralDerivative {
                operator,
                primal,
                input_derivative,
                ic_derivative,
                wrap,
            } => {
                self.read(primal)?;
                let weights = self
                    .inputs
                    .integral_derivatives
                    .get(&operator)
                    .copied()
                    .unwrap_or([self.inputs.idt_scale, S::from_f64(0.0), S::from_f64(0.0)]);
                let input = self.read_lanes(input_derivative)?;
                let ic = self.read_lanes(ic_derivative)?;
                let modulus = if let Some((modulus, offset, derivative)) = wrap {
                    self.read(modulus)?;
                    self.read(offset)?;
                    self.read_lanes(derivative)?
                } else {
                    vec![S::from_f64(0.0); width]
                };
                (0..width)
                    .map(|lane| {
                        input[lane]
                            .mul(weights[0])
                            .add(ic[lane].mul(weights[1]))
                            .add(modulus[lane].mul(weights[2]))
                    })
                    .collect()
            }
            CfgValueKind::LaneSplat(constant) => vec![S::from_f64(constant); width],
            CfgValueKind::LaneWiden { input } => {
                let source = self.read_lanes(input)?;
                let from = self.function.lanes_of(input).unwrap_or(&[]).to_vec();
                self.function
                    .lanes_of(id)
                    .unwrap_or(&[])
                    .iter()
                    .map(|lane| match from.iter().position(|held| held == lane) {
                        Some(position) => source[position],
                        None => S::from_f64(0.0),
                    })
                    .collect()
            }
            CfgValueKind::LaneBinary { op, left, right } => {
                let left = self.read_lanes(left)?;
                let right = self.read_lanes(right)?;
                left.into_iter()
                    .zip(right)
                    .map(|(left, right)| apply_binary(op, left, right))
                    .collect()
            }
            CfgValueKind::LaneSumProductsDiv { terms, divisor } => {
                let terms = terms
                    .into_iter()
                    .map(|(input, scalar)| Ok((self.read_lanes(input)?, self.read(scalar)?)))
                    .collect::<Result<Vec<_>, CfgEvalError>>()?;
                let divisor = self.read(divisor)?;
                (0..width)
                    .map(|lane| {
                        let terms = terms
                            .iter()
                            .map(|(input, scalar)| [input[lane], *scalar])
                            .collect::<Vec<_>>();
                        S::sum_products_div(&terms, divisor)
                    })
                    .collect()
            }
            CfgValueKind::LaneScalar { op, input, scalar } => {
                let input = self.read_lanes(input)?;
                let scalar = self.read(scalar)?;
                input
                    .into_iter()
                    .map(|lane| apply_binary(op, lane, scalar))
                    .collect()
            }
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => {
                let selected = if self.read(condition)?.real() != 0.0 {
                    then_value
                } else {
                    else_value
                };
                self.read_lanes(selected)?
            }
            // The CFG interpreter is a static/DC oracle: a transport delay whose
            // input is not moving reproduces it exactly, so its packed Jacobian
            // action is the input's own. The delay's own derivative multiplies
            // `dx/dt`, which is zero at equilibrium — it is read, because the
            // graph defines it, and contributes nothing.
            //
            // Every derivative operand is packed here and scalar in
            // [`Self::compute`]: which one a node carries follows from its own
            // value type.
            CfgValueKind::AbsDelayDerivative {
                input,
                input_derivative,
                delay,
                delay_derivative,
                max_delay,
                order,
                ..
            } => {
                self.read(input)?;
                self.read(delay)?;
                self.read_lanes(delay_derivative)?;
                if let Some(max_delay) = max_delay {
                    self.read(max_delay)?;
                }
                let mut result = self.read_lanes(input_derivative)?;
                if order == 2 {
                    result.fill(S::from_f64(0.0));
                }
                result
            }
            // A settled transition has unity gain.
            CfgValueKind::TransitionDerivative {
                input,
                timing,
                input_derivative,
                ..
            } => {
                self.transition_input(input, timing)?;
                self.read_lanes(input_derivative)?
            }
            // A rate limiter that has nothing to limit is the identity, so its
            // direct coefficient is one and the rate derivatives multiply a
            // clamp that is not active.
            CfgValueKind::SlewDerivative {
                input,
                input_derivative,
                max_rise,
                max_rise_derivative,
                max_fall,
                max_fall_derivative,
                ..
            } => {
                self.read(input)?;
                self.read(max_rise)?;
                self.read_lanes(max_rise_derivative)?;
                self.read(max_fall)?;
                self.read_lanes(max_fall_derivative)?;
                self.read_lanes(input_derivative)?
            }
            // A linear filter's equilibrium value is its zero-frequency gain
            // times its input, so its Jacobian action is that gain times the
            // input's — the one dynamic operator whose local coefficient is not
            // one at equilibrium, and the reason the oracles can tell a filter
            // apart from a passthrough at all.
            CfgValueKind::LaplaceDerivative {
                input_derivative,
                transfer,
                ..
            } => {
                let gain = S::from_f64(laplace_dc_gain(id, &transfer)?);
                self.read_lanes(input_derivative)?
                    .into_iter()
                    .map(|lane| lane.mul(gain))
                    .collect()
            }
            // The sampled filter's gain is H(1) rather than H(0), and it is
            // computed from operands rather than from constants; otherwise the
            // rule is the Laplace one.
            CfgValueKind::ZiDerivative {
                input_derivative,
                numerator,
                denominator,
                period,
                transition,
                first_transition,
                ..
            } => {
                let gain = self.zi_dc_gain(id, &numerator, &denominator)?;
                self.read(period)?;
                self.read(transition)?;
                self.read(first_transition)?;
                self.read_lanes(input_derivative)?
                    .into_iter()
                    .map(|lane| lane.mul(gain))
                    .collect()
            }
            // A merge that no predecessor supplied is a bug in the graph, not a
            // derivative of zero.
            _ => return Err(CfgEvalError::UndefinedValue(id)),
        })
    }

    fn compute(&mut self, id: ValueId) -> Result<S, CfgEvalError> {
        let kind = self.function.value(id).kind.clone();
        if self.filters.is_some()
            && let Some((operator, operands)) = filter_operands(&kind)
        {
            let operands = operands
                .into_iter()
                .map(|operand| self.read(operand).map(S::real))
                .collect::<Result<Vec<_>, _>>()?;
            let read = self.filters.as_mut().expect("a reader was just found");
            return read(operator, &operands)
                .map(S::from_f64)
                .map_err(CfgEvalError::Filter);
        }
        Ok(match kind {
            CfgValueKind::AnalogFileOpen { .. }
            | CfgValueKind::AnalogTask(_)
            | CfgValueKind::AnalogCounter { .. } => {
                return Err(CfgEvalError::AnalogEffectInNumericalEvaluation(id));
            }
            CfgValueKind::RealConstant(value) => S::from_f64(value),
            CfgValueKind::BooleanConstant(value) => S::from_f64(f64::from(u8::from(value))),
            // A parameter that no predecessor supplied a value for is a bug in
            // the graph, not a default of zero.
            CfgValueKind::BlockParameter => return Err(CfgEvalError::UndefinedValue(id)),
            CfgValueKind::Parameter(parameter) => {
                *self.inputs.parameters.get(usize::from(parameter)).ok_or(
                    CfgEvalError::MissingInput("parameter", usize::from(parameter)),
                )?
            }
            CfgValueKind::ParameterGiven(parameter) => {
                let given = self
                    .inputs
                    .parameter_given
                    .get(usize::from(parameter))
                    .copied()
                    .unwrap_or(false);
                S::from_f64(f64::from(u8::from(given)))
            }
            CfgValueKind::PortConnected(port) => {
                let connected = self
                    .inputs
                    .port_connected
                    .get(port as usize)
                    .copied()
                    .unwrap_or(false);
                S::from_f64(f64::from(u8::from(connected)))
            }
            CfgValueKind::EventState(slot) | CfgValueKind::EvaluationInput(slot) => *self
                .inputs
                .event_state
                .get(slot as usize)
                .ok_or(CfgEvalError::MissingInput("event state", slot as usize))?,
            CfgValueKind::EvaluationInputIndexed { base, len, index } => {
                let slot = crate::array_index::checked_array_slot(
                    self.read(index)?.real(),
                    base as usize,
                    len as usize,
                    0,
                )
                .map_err(|error| CfgEvalError::ArrayIndex(format!("{error:?}")))?;
                *self
                    .inputs
                    .event_state
                    .get(slot)
                    .ok_or(CfgEvalError::MissingInput("event state", slot))?
            }
            CfgValueKind::Temperature => self.inputs.temperature,
            CfgValueKind::ThermalVoltage => self.inputs.thermal_voltage,
            CfgValueKind::ThermalVoltagePerKelvin => self.inputs.thermal_voltage_per_kelvin,
            CfgValueKind::Multiplicity => self.inputs.multiplicity,
            CfgValueKind::Time => self.inputs.time,
            CfgValueKind::AnalogTasksEnabled | CfgValueKind::AnalogTaskGuard(_) => {
                return Err(CfgEvalError::AnalogEffectInNumericalEvaluation(id));
            }
            CfgValueKind::Analysis(name) => {
                S::from_f64(f64::from(u8::from(self.inputs.analyses.contains(&name))))
            }
            CfgValueKind::SimParamValue(parameter) => S::from_f64(
                self.inputs
                    .simparams
                    .get_parameter(parameter)
                    .ok_or(CfgEvalError::SimulationParameter(parameter))?,
            ),
            CfgValueKind::SimParamPresent(parameter) => S::from_f64(f64::from(
                self.inputs.simparams.get_parameter(parameter).is_some(),
            )),
            CfgValueKind::NodePotential(node) => *self
                .inputs
                .node_potentials
                .get(usize::from(node))
                .ok_or(CfgEvalError::MissingInput("node", usize::from(node)))?,
            CfgValueKind::BranchFlow(branch) => *self
                .inputs
                .branch_flows
                .get(usize::from(branch))
                .ok_or(CfgEvalError::MissingInput("branch", usize::from(branch)))?,
            CfgValueKind::BranchUnknownFlow(unknown) => *self
                .inputs
                .branch_unknown_flows
                .get(usize::from(unknown))
                .ok_or(CfgEvalError::MissingInput(
                    "branch unknown",
                    usize::from(unknown),
                ))?,
            // Frozen contribution currents are storage an executable plan
            // keeps and this interpreter does not: it evaluates one body to a
            // number and has no per-contribution slots to read. The lowering
            // that produces them is the executable one, which never routes
            // here, so this is a missing input rather than a case to answer —
            // and answering it with the contribution's own expression would
            // undo exactly the freezing the kind exists to state.
            CfgValueKind::ContributedCurrent { through, .. } => {
                return Err(CfgEvalError::MissingInput(
                    "contributed current",
                    usize::from(through),
                ));
            }
            // Noise primitives have no large-signal value. Their unit
            // derivative is materialized only by the AD pass.
            CfgValueKind::NoiseProcess(_) => S::from_f64(0.0),
            // Static evaluation: the operator's own value is supplied, and the
            // input is still evaluated because it may have side conditions the
            // path depends on.
            CfgValueKind::Ddt { input, .. } => {
                self.read(input)?;
                self.inputs.ddt
            }
            CfgValueKind::DdtDerivative {
                operator,
                primal,
                input_derivative,
            } => {
                self.read(primal)?;
                let input = self.read(input_derivative)?;
                match self.ddt_weight(operator) {
                    Some(scale) => input.mul(scale),
                    None => S::from_f64(0.0),
                }
            }
            // Same static treatment: the running total is supplied, and both
            // operands are still evaluated because either may carry a side
            // condition the path depends on.
            CfgValueKind::Idt { input, ic, .. } => {
                self.read(input)?;
                self.read(ic)?;
                self.inputs.idt
            }
            CfgValueKind::IdtScale => self.inputs.idt_scale,
            CfgValueKind::PeriodicSiteOutput {
                site,
                input,
                fallback,
            } => {
                let input = self.read(input)?;
                let fallback = self.read(fallback)?;
                let output = self
                    .periodic_outputs
                    .get(site as usize)
                    .copied()
                    .flatten()
                    .unwrap_or(fallback);
                rspice_veriloga_runtime::checked_derivative_value(input.real(), output.real())
                    .map_err(|reason| CfgEvalError::InvalidDerivative { reason })?;
                output
            }
            // These are real coefficients introduced only after differentiation;
            // the operating point is held fixed during frequency evaluation.
            CfgValueKind::IdtModInitial {
                input,
                ic,
                modulus,
                offset,
            } => S::from_f64(
                rspice_veriloga_runtime::evaluate_generated_idtmod_initial(
                    self.read(input)?.real(),
                    self.read(ic)?.real(),
                    self.read(modulus)?.real(),
                    self.read(offset)?.real(),
                )
                .map_err(CfgEvalError::CircularIntegration)?,
            ),
            CfgValueKind::IdtModBranchDerivative {
                primal,
                ic,
                modulus,
                offset,
                integral_derivative,
                modulus_derivative,
            } => S::from_f64(
                rspice_veriloga_runtime::evaluate_generated_idtmod_branch_derivative(
                    self.read(primal)?.real(),
                    self.read(ic)?.real(),
                    self.read(modulus)?.real(),
                    self.read(offset)?.real(),
                    self.read(integral_derivative)?.real(),
                    self.read(modulus_derivative)?.real(),
                )
                .map_err(CfgEvalError::CircularIntegration)?,
            ),
            CfgValueKind::IntegralDerivative {
                operator,
                primal,
                input_derivative,
                ic_derivative,
                wrap,
            } => {
                self.read(primal)?;
                let weights = self
                    .inputs
                    .integral_derivatives
                    .get(&operator)
                    .copied()
                    .unwrap_or([self.inputs.idt_scale, S::from_f64(0.0), S::from_f64(0.0)]);
                let mut value = self
                    .read(input_derivative)?
                    .mul(weights[0])
                    .add(self.read(ic_derivative)?.mul(weights[1]));
                if let Some((modulus, offset, derivative)) = wrap {
                    self.read(modulus)?;
                    self.read(offset)?;
                    value = value.add(self.read(derivative)?.mul(weights[2]));
                }
                value
            }
            // The wrapped integral takes the same static treatment as `idt`:
            // the running total is supplied, and every operand is still
            // evaluated because any of them may carry a side condition. The
            // fold is not applied to the supplied total — the interpreter owns
            // no history to fold, and inventing a branch here would make the
            // reference disagree with itself between two evaluations at the
            // same bias.
            CfgValueKind::IdtMod {
                input,
                ic,
                modulus,
                offset,
                ..
            } => {
                self.read(input)?;
                self.read(ic)?;
                self.read(modulus)?;
                self.read(offset)?;
                self.inputs.idt
            }
            // At equilibrium a transport delay is an exact passthrough: a
            // signal that is not moving is its own history, and that is what
            // makes the difference oracles' `d/dv` come out as the input's own.
            CfgValueKind::AbsDelay {
                input,
                delay,
                max_delay,
                ..
            } => {
                let value = self.read(input)?;
                self.read(delay)?;
                if let Some(max_delay) = max_delay {
                    self.read(max_delay)?;
                }
                value
            }
            CfgValueKind::AbsDelayDerivative {
                input,
                input_derivative,
                delay,
                delay_derivative,
                max_delay,
                order,
                ..
            } => {
                self.read(input)?;
                self.read(delay)?;
                self.read(delay_derivative)?;
                if let Some(max_delay) = max_delay {
                    self.read(max_delay)?;
                }
                let result = self.read(input_derivative)?;
                if order == 2 { S::from_f64(0.0) } else { result }
            }
            // A settled transition has unity gain.
            CfgValueKind::Transition { input, timing, .. } => {
                self.transition_input(input, timing)?
            }
            CfgValueKind::TransitionDerivative {
                input,
                timing,
                input_derivative,
                ..
            } => {
                self.transition_input(input, timing)?;
                self.read(input_derivative)?
            }
            // Nothing to rate-limit in steady state, so the limiter is the
            // identity and its exact local coefficient is one.
            CfgValueKind::Slew {
                input,
                max_rise,
                max_fall,
                ..
            } => {
                let value = self.read(input)?;
                self.read(max_rise)?;
                if let Some(max_fall) = max_fall {
                    self.read(max_fall)?;
                }
                value
            }
            CfgValueKind::SlewDerivative {
                input,
                input_derivative,
                max_rise,
                max_rise_derivative,
                max_fall,
                max_fall_derivative,
                ..
            } => {
                self.read(input)?;
                self.read(max_rise)?;
                self.read(max_rise_derivative)?;
                self.read(max_fall)?;
                self.read(max_fall_derivative)?;
                self.read(input_derivative)?
            }
            // A linear filter at equilibrium passes its input through its
            // zero-frequency gain. The interpreter is a static oracle, so this
            // is the whole of what a filter means to it: the accepted history a
            // transient response is built from does not exist here.
            CfgValueKind::Laplace {
                input, transfer, ..
            } => {
                let gain = S::from_f64(laplace_dc_gain(id, &transfer)?);
                self.read(input)?.mul(gain)
            }
            CfgValueKind::LaplaceDerivative {
                input_derivative,
                transfer,
                ..
            } => {
                let gain = S::from_f64(laplace_dc_gain(id, &transfer)?);
                self.read(input_derivative)?.mul(gain)
            }
            // The sampled counterpart, whose gain is H(1) and whose
            // coefficients are operands rather than constants. The timing
            // operands are read because the graph defines them and they play no
            // part in an equilibrium value.
            CfgValueKind::Zi {
                input,
                numerator,
                denominator,
                period,
                transition,
                first_transition,
                ..
            } => {
                let gain = self.zi_dc_gain(id, &numerator, &denominator)?;
                self.read(period)?;
                self.read(transition)?;
                self.read(first_transition)?;
                self.read(input)?.mul(gain)
            }
            CfgValueKind::ZiDerivative {
                input_derivative,
                numerator,
                denominator,
                period,
                transition,
                first_transition,
                ..
            } => {
                let gain = self.zi_dc_gain(id, &numerator, &denominator)?;
                self.read(period)?;
                self.read(transition)?;
                self.read(first_transition)?;
                self.read(input_derivative)?.mul(gain)
            }
            // A time, not a level, so the supplied-site default is the LRM's
            // "no crossing yet" answer rather than the zero the event levels
            // take.
            CfgValueKind::LastCrossing {
                operator,
                input,
                direction,
            } => {
                self.read(input)?;
                self.read(direction)?;
                self.inputs
                    .event_controls
                    .get(&operator)
                    .copied()
                    .unwrap_or_else(|| S::from_f64(-1.0))
            }
            CfgValueKind::Cross {
                operator,
                input,
                direction,
                time_tol,
                expr_tol,
                enable,
            } => {
                self.read(input)?;
                self.read(direction)?;
                self.read(time_tol)?;
                self.read(expr_tol)?;
                self.read(enable)?;
                self.inputs
                    .event_controls
                    .get(&operator)
                    .copied()
                    .unwrap_or_else(|| S::from_f64(0.0))
            }
            CfgValueKind::Above {
                operator,
                input,
                time_tol,
                expr_tol,
                enable,
            } => {
                self.read(input)?;
                self.read(time_tol)?;
                self.read(expr_tol)?;
                self.read(enable)?;
                self.inputs
                    .event_controls
                    .get(&operator)
                    .copied()
                    .unwrap_or_else(|| S::from_f64(0.0))
            }
            CfgValueKind::Timer {
                operator,
                start,
                period,
                time_tol,
                enable,
            } => {
                self.read(start)?;
                self.read(period)?;
                self.read(time_tol)?;
                self.read(enable)?;
                self.inputs
                    .event_controls
                    .get(&operator)
                    .copied()
                    .unwrap_or_else(|| S::from_f64(0.0))
            }
            CfgValueKind::Staged { slot } => *self
                .inputs
                .staged
                .get(slot as usize)
                .ok_or(CfgEvalError::MissingInput("staged value", slot as usize))?,
            // Only the generated device's outputs read one, from the stamp it
            // follows; nothing hands this interpreter a stamp.
            CfgValueKind::Outer(index) => {
                return Err(CfgEvalError::MissingInput("outer value", index as usize));
            }
            // The proposed value, not the limiter body — this interpreter is the
            // limiting-disabled semantics, which is what the generated device
            // does when `ctx.limiting_enabled()` is false.
            //
            // It is not a simplification for the reference's convenience. A
            // limited evaluation is a function of the bias *and* the previous
            // iterate, so differentiating one differentiates the limiter, and
            // both oracles built on this interpreter exist to check the model's
            // Jacobian. Running the body here would make them measure `dL/dv`
            // and disagree with the `dL/dv := 1` convention the stamp uses —
            // which is the same reason the Phase 0 golden oracle requires
            // limiting off. Limiting is damping applied to a step; the equations
            // are what this evaluates.
            //
            // The limiter body is still lowered, still differentiated, and still
            // emitted: what it produces is the correction lane, and that is
            // checked where it is applied rather than here.
            CfgValueKind::Limit { proposed, .. } | CfgValueKind::LimitPrevious { proposed, .. } => {
                self.read(proposed)?
            }
            // Reading a lane the derivative pass has not created. A `ddx` that
            // survives to evaluation is an un-differentiated function, and the
            // honest answer is that its Jacobian entry does not exist yet.
            CfgValueKind::Ddx { value, .. } => {
                self.read(value)?;
                return Err(CfgEvalError::UndifferentiatedDdx(id));
            }
            CfgValueKind::Unary { op, input } => {
                let input = self.read(input)?;
                apply_unary(op, input)
            }
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => {
                let selected = if self.read(condition)?.real() != 0.0 {
                    then_value
                } else {
                    else_value
                };
                self.read(selected)?
            }
            CfgValueKind::SumProductsDiv { terms, divisor } => {
                let terms = terms
                    .into_iter()
                    .map(|(a, b)| Ok([self.read(a)?, self.read(b)?]))
                    .collect::<Result<Vec<_>, CfgEvalError>>()?;
                S::sum_products_div(&terms, self.read(divisor)?)
            }
            CfgValueKind::Binary { op, left, right } => {
                let left = self.read(left)?;
                let right = self.read(right)?;
                if op == CfgBinaryOp::CheckedValue {
                    rspice_veriloga_runtime::checked_derivative_value(left.real(), right.real())
                        .map_err(|reason| CfgEvalError::InvalidDerivative { reason })?;
                }
                if op == CfgBinaryOp::DiscreteValue {
                    rspice_veriloga_runtime::checked_discrete_value(left.real(), right.real())
                        .map_err(|reason| CfgEvalError::InvalidDiscreteValue { reason })?;
                }
                apply_binary(op, left, right)
            }
            // Evaluated on the real part alone, which is what makes it the same
            // function for every scalar this interpreter is instantiated with.
            // A dual or complex-step operand carries an infinitesimal that this
            // operator discards, and discarding it is the answer: the result is
            // piecewise constant, so its derivative is zero, which is exactly
            // what the rule pass produces for it.
            CfgValueKind::ArrayIndex { input, lower, len } => {
                let raw = self.read(input)?.real();
                let offset = crate::array_index::checked_array_slot(raw, 0, len as usize, lower)
                    .map_err(|error| CfgEvalError::ArrayIndex(format!("{error:?}")))?;
                S::from_f64(offset as f64)
            }
            CfgValueKind::IntegerArithmetic { op, left, right } => {
                let result = crate::integer_runtime::integer_arithmetic(
                    op,
                    self.read(left)?.real(),
                    self.read(right)?.real(),
                )
                .map_err(integer_operand_error)?;
                S::from_f64(result)
            }
            CfgValueKind::IntegerBitwise { op, left, right } => {
                let left = self.read(left)?.real();
                let right = self.read(right)?.real();
                let result = crate::integer_runtime::integer_binary(
                    integer_bitwise_operation(op),
                    left,
                    right,
                )
                .map_err(integer_operand_error)?;
                S::from_f64(result)
            }
            CfgValueKind::IntegerBitwiseNot { input } => {
                let input = self.read(input)?.real();
                let value = crate::integer_runtime::real_to_integer(input)
                    .map_err(integer_operand_error)?;
                S::from_f64(f64::from(!value))
            }
            CfgValueKind::LaneExtract { input, lane } => {
                let position = self
                    .function
                    .lane_position(input, lane)
                    .ok_or(CfgEvalError::UndefinedValue(id))?;
                self.read_lanes(input)?[position]
            }
            // Packed kinds go through `compute_lanes`; reaching here means a
            // value's type disagrees with its kind.
            CfgValueKind::LaneSplat(_)
            | CfgValueKind::LaneWiden { .. }
            | CfgValueKind::LaneBinary { .. }
            | CfgValueKind::LaneScalar { .. }
            | CfgValueKind::LaneSumProductsDiv { .. } => {
                return Err(CfgEvalError::UndefinedValue(id));
            }

            // Discrete-domain kinds. `CfgScalar` is a real-arithmetic trait —
            // it has `exp`, `ln`, and a chain rule — and there is no honest
            // mapping from a four-state value onto it. Refusing by name is the
            // whole point: an `x` silently becoming `0.0` here would be a
            // wrong waveform rather than an error.
            CfgValueKind::FourStateConstant(_)
            | CfgValueKind::IntegerConstant(_)
            | CfgValueKind::DigitalArrayOffset { .. }
            | CfgValueKind::DigitalArrayRead { .. }
            | CfgValueKind::DigitalArrayBlockingWrite { .. }
            | CfgValueKind::DigitalPackedBlockingWrite { .. }
            | CfgValueKind::DigitalPackedNonblockingWrite { .. }
            | CfgValueKind::DigitalArrayNonblockingWrite { .. }
            | CfgValueKind::DigitalSignalRead { .. }
            | CfgValueKind::DigitalRealSignalRead { .. }
            | CfgValueKind::DigitalTime { .. }
            | CfgValueKind::DigitalDriverQuery { .. }
            | CfgValueKind::DigitalResolverDriverCount
            | CfgValueKind::DigitalResolverDriver { .. }
            | CfgValueKind::DigitalDelayTicks { .. }
            | CfgValueKind::DigitalRepeatCount { .. }
            | CfgValueKind::DigitalAnalogPotential { .. }
            | CfgValueKind::DigitalAnalogFlow { .. }
            | CfgValueKind::DigitalAnalogVariable { .. }
            | CfgValueKind::DigitalRealNegate { .. }
            | CfgValueKind::DigitalRealArithmetic { .. }
            | CfgValueKind::DigitalRealCompare { .. }
            | CfgValueKind::DigitalExpression { .. }
            | CfgValueKind::DigitalRealSelect { .. }
            | CfgValueKind::DigitalRealToBits { .. }
            | CfgValueKind::DigitalBitsToReal { .. }
            | CfgValueKind::DigitalIntegerToReal { .. }
            | CfgValueKind::DigitalRealToInteger { .. }
            | CfgValueKind::DigitalBitwise { .. }
            | CfgValueKind::DigitalBitwiseNot { .. }
            | CfgValueKind::DigitalToTwoState { .. }
            | CfgValueKind::DigitalLogical { .. }
            | CfgValueKind::DigitalLogicalNot { .. }
            | CfgValueKind::DigitalEquality { .. }
            | CfgValueKind::DigitalCaseMatch { .. }
            | CfgValueKind::DigitalRelational { .. }
            | CfgValueKind::DigitalArithmetic { .. }
            | CfgValueKind::DigitalPower { .. }
            | CfgValueKind::DigitalShift { .. }
            | CfgValueKind::DigitalPartSelect { .. }
            | CfgValueKind::DigitalBitSelect { .. }
            | CfgValueKind::DigitalIndexedPartSelect { .. }
            | CfgValueKind::DigitalPackedUpdate { .. }
            | CfgValueKind::DigitalConcat { .. }
            | CfgValueKind::DigitalSelect { .. }
            | CfgValueKind::DigitalBlockingWrite { .. }
            | CfgValueKind::DigitalNonblockingWrite { .. }
            | CfgValueKind::DigitalDriverWrite { .. }
            | CfgValueKind::DigitalSystemTask { .. }
            | CfgValueKind::DigitalSystemFunction { .. }
            | CfgValueKind::DigitalCallOutput { .. }
            | CfgValueKind::DigitalPure { .. }
            | CfgValueKind::DigitalCall { .. }
            | CfgValueKind::DigitalRoutineOutput { .. }
            | CfgValueKind::DigitalRoutineCompleted
            | CfgValueKind::DigitalUnwinding { .. }
            | CfgValueKind::DigitalOverride { .. }
            | CfgValueKind::FrameSlotRead { .. }
            | CfgValueKind::FrameSlotWrite { .. } => {
                return Err(CfgEvalError::DigitalConstructInAnalogEvaluation {
                    what: "a four-state or integer value",
                });
            }
        })
    }
}

/// What an edge carries into a block parameter.
enum Carried<S> {
    Scalar(S),
    Lanes(Vec<S>),
}

fn integer_bitwise_operation(
    op: super::cfg::CfgIntegerBitwiseOp,
) -> crate::integer_runtime::IntegerBinaryOperation {
    use super::cfg::CfgIntegerBitwiseOp;
    use crate::integer_runtime::IntegerBinaryOperation;
    match op {
        CfgIntegerBitwiseOp::And => IntegerBinaryOperation::BitAnd,
        CfgIntegerBitwiseOp::Or => IntegerBinaryOperation::BitOr,
        CfgIntegerBitwiseOp::Xor => IntegerBinaryOperation::BitXor,
        CfgIntegerBitwiseOp::Shl => IntegerBinaryOperation::Shl,
        CfgIntegerBitwiseOp::Shr => IntegerBinaryOperation::Shr,
    }
}

fn integer_operand_error(error: crate::integer_runtime::IntegerRuntimeError) -> CfgEvalError {
    use crate::integer_runtime::IntegerRuntimeError;
    CfgEvalError::IntegerOperand {
        reason: match error {
            IntegerRuntimeError::NonFiniteOperand { .. } => "not finite",
            IntegerRuntimeError::OperandOutOfRange { .. } => {
                "outside the signed 32-bit integer range"
            }
            IntegerRuntimeError::DivisionByZero => "integer division by zero",
            IntegerRuntimeError::ModulusByZero => "integer modulus by zero",
            IntegerRuntimeError::ZeroToNegativePower { .. } => {
                "zero raised to a negative integer exponent"
            }
        },
    }
}

pub(super) fn apply_unary<S: CfgScalar>(op: CfgUnaryOp, input: S) -> S {
    match op {
        CfgUnaryOp::FreezeDerivative => S::from_f64(input.real()),
        CfgUnaryOp::Neg => input.neg(),
        CfgUnaryOp::Not => S::from_f64(f64::from(u8::from(input.real() == 0.0))),
        CfgUnaryOp::Exp => input.exp(),
        CfgUnaryOp::LimExp => input.limexp(),
        CfgUnaryOp::LimitedExp => input.limited_exp(),
        CfgUnaryOp::LimitedExpDerivative => input.limited_exp_derivative(),
        CfgUnaryOp::Ln => input.ln(),
        CfgUnaryOp::Log10 => input.log10(),
        CfgUnaryOp::Sqrt => input.sqrt(),
        CfgUnaryOp::Abs => input.abs(),
        CfgUnaryOp::Sin => input.sin(),
        CfgUnaryOp::Cos => input.cos(),
        CfgUnaryOp::Tan => input.tan(),
        CfgUnaryOp::Sinh => input.sinh(),
        CfgUnaryOp::Cosh => input.cosh(),
        CfgUnaryOp::Tanh => input.tanh(),
        CfgUnaryOp::Asin => input.asin(),
        CfgUnaryOp::Acos => input.acos(),
        CfgUnaryOp::Atan => input.atan(),
        CfgUnaryOp::Asinh => input.asinh(),
        CfgUnaryOp::Acosh => input.acosh(),
        CfgUnaryOp::Atanh => input.atanh(),
        CfgUnaryOp::ExpM1 => input.exp_m1(),
        CfgUnaryOp::Ln1p => input.ln_1p(),
        CfgUnaryOp::Floor => input.floor(),
        CfgUnaryOp::Ceil => input.ceil(),
    }
}

/// `H(0)` of a continuous filter, from the constants it carries.
///
/// The pole-zero form goes through the same checked root expansion the runtime
/// realization is built from, so the interpreter cannot read the flattened
/// real/imaginary storage as independent roots where the runtime reads
/// conjugate pairs.
fn laplace_dc_gain(id: ValueId, transfer: &CfgLaplaceTransfer) -> Result<f64, CfgEvalError> {
    let gain = match transfer {
        CfgLaplaceTransfer::ZeroPole { zeros, poles } => {
            crate::laplace::checked_laplace_pole_zero_dc_gain(1.0, zeros, poles)
                .map_err(|_| CfgEvalError::SingularFilterGain(id))?
        }
        // Ascending in `s`, so the constant terms are the leading elements and
        // H(0) is their ratio.
        CfgLaplaceTransfer::Coefficients {
            numerator,
            denominator,
        } => {
            let numerator = numerator.first().copied().unwrap_or(0.0);
            let denominator = denominator.first().copied().unwrap_or(0.0);
            if denominator == 0.0 {
                return Err(CfgEvalError::SingularFilterGain(id));
            }
            numerator / denominator
        }
    };
    if gain.is_finite() {
        Ok(gain)
    } else {
        Err(CfgEvalError::SingularFilterGain(id))
    }
}

pub(super) fn apply_binary<S: CfgScalar>(op: CfgBinaryOp, left: S, right: S) -> S {
    let predicate = |holds: bool| S::from_f64(f64::from(u8::from(holds)));
    match op {
        CfgBinaryOp::CheckedValue | CfgBinaryOp::DiscreteValue => right,
        CfgBinaryOp::Add => left.add(right),
        CfgBinaryOp::Sub => left.sub(right),
        CfgBinaryOp::Mul => left.mul(right),
        CfgBinaryOp::Div => left.div(right),
        CfgBinaryOp::Mod => left.rem(right),
        CfgBinaryOp::ExpTail => {
            if left.real() < -709.0 {
                left.add(S::from_f64(709.)).exp()
            } else {
                right
            }
        }
        CfgBinaryOp::RemainderQuotient => S::from_f64(
            rspice_veriloga_runtime::arithmetic::remainder_quotient(left.real(), right.real()),
        ),
        CfgBinaryOp::Pow => left.powf(right),
        CfgBinaryOp::Hypot => left.hypot(right),
        CfgBinaryOp::Atan2 => left.atan2(right),
        // Selecting rather than computing keeps the derivative on the operand
        // that actually won, which is what a hand-written `fmin` does too.
        CfgBinaryOp::Min => {
            if left.real() == right.real() {
                left.extremum_tie(right)
            } else if !left.real().is_nan() && (left.real() < right.real() || right.real().is_nan())
            {
                left
            } else {
                right
            }
        }
        CfgBinaryOp::Max => {
            if left.real() == right.real() {
                left.extremum_tie(right)
            } else if !left.real().is_nan() && (left.real() > right.real() || right.real().is_nan())
            {
                left
            } else {
                right
            }
        }
        CfgBinaryOp::Eq => predicate(left.real() == right.real()),
        CfgBinaryOp::Ne => predicate(left.real() != right.real()),
        CfgBinaryOp::Lt => predicate(left.real() < right.real()),
        CfgBinaryOp::Le => predicate(left.real() <= right.real()),
        CfgBinaryOp::Gt => predicate(left.real() > right.real()),
        CfgBinaryOp::Ge => predicate(left.real() >= right.real()),
        CfgBinaryOp::And => predicate(left.real() != 0.0 && right.real() != 0.0),
        CfgBinaryOp::Or => predicate(left.real() != 0.0 || right.real() != 0.0),
    }
}
