//! Stack-based bytecode VM for expression evaluation
//!
//! Fast execution of compiled expressions without parsing overhead.

use super::ast::{Expr, LookupTable};
use super::kernel::ExprKernelRef;
use crate::Value;
use crate::config::ExpressionDialect;
use rspice_veriloga_runtime::spice_expr::{
    self, DEFAULT_RANDOM_SEED, LogarithmDomain, SeededRandom, SpiceOp, SpiceWaveform,
    binary_rounding_bound, limit_rounding_bound, lookup_table_interpolate_with_derivative,
    sdt_rounding_bound, spice_exp_parameters, spice_waveform_parameters, unary_rounding_bound,
};
use std::collections::HashMap;
use std::sync::Arc;

/// Bytecode instruction
#[derive(Debug, Clone)]
pub enum Instruction {
    /// Push constant onto stack
    PushConst(Value),
    /// Push time variable
    PushTime,
    /// Duplicate the current top value without reevaluating its expression.
    Dup,
    /// Push frequency variable
    PushFreq,
    /// Push circuit temperature (degrees Celsius)
    PushTemperature,
    /// Push kT/q at the active circuit temperature.
    PushThermalVoltage,
    /// Push the active nonlinear minimum conductance.
    PushGmin,
    /// Load node voltage by index
    LoadVoltage(usize),
    /// Load branch current by index
    LoadCurrent(usize),

    // Binary ops (pop 2, push 1)
    Add,
    Sub,
    Mul,
    Div,
    Pow,
    FunctionPow,

    // Comparison (pop 2, push 1)
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,

    // Logical (pop 2, push 1)
    And,
    Or,

    // Unary ops (pop 1, push 1)
    Neg,
    Not,

    // Built-in functions
    Abs,
    Sqrt,
    Exp,
    Log,
    Ln,
    Log10,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2, // atan2(y, x)
    Sinh,
    Cosh,
    Tanh,
    Asinh,
    Acosh,
    Atanh,
    Trunc,
    Floor,
    Ceil,
    Round,
    Sqr,

    // Multi-arg functions
    Min(usize),
    Max(usize),
    Pwr,
    Pwrs,
    Limit(usize),
    Sign,
    HspiceSign,
    Uramp,
    Stp,
    Ustep,
    U2,
    Eq0,
    Ne0,
    Gt0,
    Lt0,
    Ge0,
    Le0,
    Table(usize),
    Pwl(usize),
    LookupTable(usize),
    Mod,
    SpicePulse(usize),
    SpiceSin(usize),
    SpiceExp(usize),
    SpiceSffm(usize),
    /// Rollback-safe trapezoidal time integral for one expression occurrence.
    Sdt(usize),
    /// The value under the top wrapped into `[0, m)` by the modulus `m` atop
    /// it; see [`wrap`].
    Wrap,
    /// `rand`, `random` or `white` of the argument count's operands.
    SeededRandom(super::Function, usize),

    /// Conditional: if cond != 0, keep second, else keep third
    IfElse,
}

/// `value` in `[0, modulus)`, or `value` itself where `modulus` is not
/// positive. A NaN stays one.
#[doc(hidden)]
pub fn wrap(value: Value, modulus: Value) -> Value {
    if modulus > 0.0 {
        let phase = value.rem_euclid(modulus);
        // A value just below zero rounds up to the modulus itself.
        if phase >= modulus { 0.0 } else { phase }
    } else {
        value
    }
}

/// An integral of a program that is a phase: it counts in whole turns of
/// `modulus`, which [`Vm::set_moduli`] evaluates.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct PhaseIntegral {
    /// Its place among the program's integrals.
    pub integral: usize,
    /// The value the phase starts at, which the integral leaves out.
    pub initial: Expr,
    pub modulus: Expr,
}

/// Compiled bytecode program
#[derive(Debug, Clone, Default)]
pub struct CompiledExpr {
    /// Bytecode instructions
    pub instructions: Vec<Instruction>,
    /// Node name to index mapping
    pub node_map: HashMap<String, usize>,
    /// Branch name to index mapping
    pub branch_map: HashMap<String, usize>,
    /// Lookup tables resolved and precomputed during circuit build.
    pub lookup_tables: Vec<LookupTable>,
    /// Number of independently stateful SDT occurrences in this program,
    /// the integral of an `idtmod` among them.
    pub sdt_count: usize,
    /// Which of them are phases.
    pub phases: Vec<PhaseIntegral>,
    /// The constants `smallsig()` compiled to.
    pub small_signal_constants: Vec<usize>,
    /// The tree this program was compiled from, when its owner shares it
    /// (see [`super::compile_shared`]): what a compiled kernel is lowered
    /// from, and how the derivative evaluator recognizes the program's own
    /// root.
    source: Option<Arc<Expr>>,
    /// The compiled form the evaluators run instead of the bytecode, once
    /// the circuit builder installs one.
    kernel: Option<ExprKernelRef>,
}

impl CompiledExpr {
    /// Create empty program
    pub fn new() -> Self {
        Self::default()
    }

    /// From here on `smallsig()` reads 1: the program runs in a small-signal
    /// analysis (AC, noise, S-parameter, stability, pole-zero, distortion or
    /// AC sensitivity), operating point included. Transfer-function and DC
    /// sensitivity analyses keep it at 0.
    #[doc(hidden)]
    pub fn enter_small_signal_analysis(&mut self) {
        for &index in &self.small_signal_constants {
            self.instructions[index] = Instruction::PushConst(1.0);
        }
    }

    /// The tree this program was compiled from, if its owner shared it.
    #[doc(hidden)]
    pub fn source(&self) -> Option<&Arc<Expr>> {
        self.source.as_ref()
    }

    pub(crate) fn set_source(&mut self, source: Arc<Expr>) {
        self.source = Some(source);
    }

    /// Whether `expr` is this program's own source tree, the very
    /// allocation rather than an equal copy.
    #[inline]
    pub(crate) fn is_source(&self, expr: &Expr) -> bool {
        self.source
            .as_deref()
            .is_some_and(|source| std::ptr::eq(source, expr))
    }

    /// The installed kernel, if any.
    #[inline]
    #[doc(hidden)]
    pub fn kernel(&self) -> Option<&ExprKernelRef> {
        self.kernel.as_ref()
    }

    /// Run `kernel` in place of this program's bytecode from now on.
    #[doc(hidden)]
    pub fn install_kernel(&mut self, kernel: ExprKernelRef) {
        self.kernel = Some(kernel);
    }

    /// What `smallsig()` reads in this program.
    #[doc(hidden)]
    pub fn small_signal_value(&self) -> Value {
        match self
            .small_signal_constants
            .first()
            .map(|&index| &self.instructions[index])
        {
            Some(Instruction::PushConst(value)) => *value,
            _ => 0.0,
        }
    }

    /// Get or assign a node index
    pub(crate) fn get_or_create_node(&mut self, name: &str) -> usize {
        if let Some(&idx) = self.node_map.get(name) {
            idx
        } else {
            let idx = self.node_map.len();
            self.node_map.insert(name.to_string(), idx);
            idx
        }
    }

    /// Get or assign a branch index
    pub(crate) fn get_or_create_branch(&mut self, name: &str) -> usize {
        if let Some(&idx) = self.branch_map.get(name) {
            idx
        } else {
            let idx = self.branch_map.len();
            self.branch_map.insert(name.to_string(), idx);
            idx
        }
    }

    /// Store a precomputed lookup table and return its bytecode index.
    pub(crate) fn add_lookup_table(&mut self, table: LookupTable) -> usize {
        let idx = self.lookup_tables.len();
        self.lookup_tables.push(table);
        idx
    }

    /// Assign the next independent SDT state slot.
    pub(crate) fn add_sdt(&mut self) -> usize {
        let index = self.sdt_count;
        self.sdt_count += 1;
        index
    }
}

/// Execution context for VM
pub struct Context<'a> {
    /// Node voltages (indexed by node_map)
    pub voltages: &'a [Value],
    /// Branch currents (indexed by branch_map)
    pub currents: &'a [Value],
    /// Current simulation time
    pub time: Value,
    /// Current frequency (for AC)
    pub frequency: Value,
    /// Circuit temperature in degrees Celsius (`temper`)
    pub temperature: Value,
    /// Active minimum conductance.
    pub gmin: Value,
    /// Dialect-specific expression-function semantics.
    pub expression_dialect: ExpressionDialect,
    /// Whether a logarithm outside its domain is guarded or left to IEEE.
    ///
    /// Crate-visible rather than public: the choice belongs to the evaluator
    /// that owns the expression — a circuit equation or a one-shot parameter —
    /// and not to anything outside this crate, which has no way to know which
    /// it is holding.
    pub(crate) logarithm_domain: LogarithmDomain,
}

impl<'a> Context<'a> {
    /// Create a new context for DC analysis
    pub fn dc(voltages: &'a [Value], currents: &'a [Value]) -> Self {
        Self {
            voltages,
            currents,
            time: 0.0,
            frequency: 0.0,
            temperature: crate::constants::kelvin_to_celsius(crate::constants::TEMP_REFERENCE),
            gmin: crate::constants::GMIN,
            expression_dialect: ExpressionDialect::Ngspice,
            logarithm_domain: LogarithmDomain::Guarded,
        }
    }

    /// Create a new context for transient analysis
    #[inline]
    pub fn transient(voltages: &'a [Value], currents: &'a [Value], time: Value) -> Self {
        Self {
            voltages,
            currents,
            time,
            frequency: 0.0,
            temperature: crate::constants::kelvin_to_celsius(crate::constants::TEMP_REFERENCE),
            gmin: crate::constants::GMIN,
            expression_dialect: ExpressionDialect::Ngspice,
            logarithm_domain: LogarithmDomain::Guarded,
        }
    }

    /// Set the circuit temperature (degrees Celsius) for `temper`.
    #[inline]
    pub fn with_temperature(mut self, temperature: Value) -> Self {
        self.temperature = temperature;
        self
    }

    /// Set the active analysis frequency in hertz.
    #[doc(hidden)]
    #[inline]
    pub fn with_frequency(mut self, frequency: Value) -> Self {
        self.frequency = frequency;
        self
    }

    /// Set the active nonlinear minimum conductance.
    #[inline]
    pub fn with_gmin(mut self, gmin: Value) -> Self {
        self.gmin = gmin;
        self
    }

    /// Set dialect-specific expression-function semantics.
    #[inline]
    pub fn with_expression_dialect(mut self, dialect: ExpressionDialect) -> Self {
        self.expression_dialect = dialect;
        self
    }

    /// Evaluate this expression as a circuit equation rather than as a
    /// one-shot parameter: a logarithm of a negative argument is NaN, which
    /// the consumer rejects, instead of a fabricated value on the clamp.
    #[doc(hidden)]
    #[inline]
    pub fn with_ieee_logarithm(mut self) -> Self {
        self.logarithm_domain = LogarithmDomain::Ieee;
        self
    }

    /// How a logarithm outside its domain is evaluated in this context.
    #[doc(hidden)]
    #[inline]
    pub fn logarithm_domain(&self) -> LogarithmDomain {
        self.logarithm_domain
    }

    /// This context at another time, everything else unchanged, for sampling
    /// one expression across an interval. The logarithm domain travels with
    /// it, so a caller outside this crate never has to name it.
    #[doc(hidden)]
    pub fn at_time(&self, time: Value) -> Self {
        Self { time, ..*self }
    }
}

/// Bytecode virtual machine
#[derive(Debug)]
pub struct Vm {
    stack: Vec<Value>,
    sdt_states: Vec<SdtState>,
}

/// Written out so that `clone_from` reuses both buffers: a behavioral source's
/// rollback image refreshes its VM every attempted transient step. Both bodies
/// destructure, so a new field cannot be left out of either.
impl Clone for Vm {
    fn clone(&self) -> Self {
        let Self { stack, sdt_states } = self;
        Self {
            stack: stack.clone(),
            sdt_states: sdt_states.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self { stack, sdt_states } = source;
        self.stack.clone_from(stack);
        self.sdt_states.clone_from(sdt_states);
    }
}

/// One `sdt` occurrence's accepted history and its trial update.
#[derive(Debug, Clone, Copy, Default)]
#[doc(hidden)]
pub struct SdtState {
    pub accepted_time: Value,
    pub accepted_input: Value,
    pub accepted_integral: Value,
    pub trial_input: Value,
    pub trial_integral: Value,
    /// The turn an `idtmod` integral counts in: every accepted integral is
    /// kept in `[0, modulus)`, however long the run. Zero for an integral
    /// that is not wrapped.
    pub modulus: Value,
    /// The whole turns taken out of the accepted integral so far.
    pub turns: i64,
}

impl SdtState {
    /// Make the trial the accepted state at `time`.
    fn accept(&mut self, time: Value) {
        if self.modulus > 0.0 {
            let phase = wrap(self.trial_integral, self.modulus);
            // The difference is a whole number of turns to a rounding.
            self.turns += ((self.trial_integral - phase) / self.modulus).round() as i64;
            self.trial_integral = phase;
        }
        self.accepted_time = time;
        self.accepted_input = self.trial_input;
        self.accepted_integral = self.trial_integral;
    }
}

/// Only accepted history survives a restart; trial frames are reconstructed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[doc(hidden)]
pub struct AcceptedSdtState {
    pub time: Value,
    pub input: Value,
    pub integral: Value,
    /// The whole turns taken out of `integral`; see [`SdtState::turns`].
    pub turns: i64,
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    #[doc(hidden)]
    pub fn accepted_integrals(&self, count: usize) -> impl Iterator<Item = Value> + '_ {
        (0..count).map(|index| {
            self.sdt_states
                .get(index)
                .map_or(0.0, |state| state.accepted_integral)
        })
    }

    /// Each accepted integral with a phase's whole turns put back.
    #[doc(hidden)]
    pub fn accepted_unwrapped_integrals(&self, count: usize) -> impl Iterator<Item = Value> + '_ {
        (0..count).map(|index| {
            self.sdt_states.get(index).map_or(0.0, |state| {
                if state.turns == 0 {
                    state.accepted_integral
                } else {
                    (state.turns as Value).mul_add(state.modulus, state.accepted_integral)
                }
            })
        })
    }

    #[doc(hidden)]
    pub fn accepted_sdt_history(&self, count: usize) -> Vec<AcceptedSdtState> {
        (0..count)
            .map(|index| {
                self.sdt_states
                    .get(index)
                    .map_or_else(AcceptedSdtState::default, |state| AcceptedSdtState {
                        time: state.accepted_time,
                        input: state.accepted_input,
                        integral: state.accepted_integral,
                        turns: state.turns,
                    })
            })
            .collect()
    }

    #[doc(hidden)]
    pub fn restore_sdt_history(&mut self, history: &[AcceptedSdtState]) {
        self.stack.clear();
        self.sdt_states = history
            .iter()
            .enumerate()
            .map(|(index, state)| SdtState {
                accepted_time: state.time,
                accepted_input: state.input,
                accepted_integral: state.integral,
                trial_input: state.input,
                trial_integral: state.integral,
                modulus: self.modulus(index),
                turns: state.turns,
            })
            .collect();
    }

    /// The modulus of integral `index`, zero where it has none. Only a
    /// positive one wraps.
    #[doc(hidden)]
    pub fn modulus(&self, index: usize) -> Value {
        self.sdt_states
            .get(index)
            .map_or(0.0, |state| state.modulus)
    }

    /// Give each `idtmod` integral of `program` its modulus at `ctx`. The
    /// parser admits only one that nothing within a run moves, so the
    /// program's owner calls this once it knows the temperature.
    #[doc(hidden)]
    pub fn set_moduli(&mut self, program: &CompiledExpr, ctx: &Context) {
        if program.phases.is_empty() {
            return;
        }
        if self.sdt_states.len() < program.sdt_count {
            self.sdt_states
                .resize(program.sdt_count, SdtState::default());
        }
        for phase in &program.phases {
            self.sdt_states[phase.integral].modulus =
                super::constant_value(&phase.modulus, ctx).unwrap_or(Value::NAN);
        }
    }

    /// Create a new VM with preallocated stack
    pub fn new() -> Self {
        Self {
            stack: Vec::with_capacity(32),
            sdt_states: Vec::new(),
        }
    }

    /// Commit every SDT occurrence after a successful transient timestep.
    pub fn accept_transient_step(&mut self, time: Value) {
        for state in &mut self.sdt_states {
            state.accept(time);
        }
    }

    /// Execute a compiled expression
    #[inline]
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub fn execute(&mut self, program: &CompiledExpr, ctx: &Context) -> Value {
        let value = self.execute_raw(program, ctx);
        super::normalize_expression_boundary(value, ctx.expression_dialect)
    }

    /// [`Self::execute`] and, from the program's installed kernel, its
    /// partial against each input in the same call; see
    /// [`ExpressionKernel::linearize`](super::ExpressionKernel::linearize).
    /// `None`, having evaluated nothing, when no kernel is installed or the
    /// kernel declines; the caller then evaluates as it would without one.
    /// The value comes back past the boundary rule, as from
    /// [`Self::execute`]; the partials do not.
    #[inline]
    #[doc(hidden)]
    pub fn execute_linearized(
        &mut self,
        program: &CompiledExpr,
        ctx: &Context,
        node_partials: &mut [Value],
        branch_partials: &mut [Value],
    ) -> Option<super::Linearized> {
        let kernel = program.kernel.as_ref()?;
        if self.sdt_states.len() < program.sdt_count {
            self.sdt_states
                .resize(program.sdt_count, SdtState::default());
        }
        let mut linearized = kernel.linearize(
            program,
            ctx,
            &mut self.sdt_states,
            node_partials,
            branch_partials,
        )?;
        linearized.value =
            super::normalize_expression_boundary(linearized.value, ctx.expression_dialect);
        Some(linearized)
    }

    /// Evaluate bytecode inside an expression, retaining the raw result until
    /// its actual public boundary. Constant folding must not apply Xyce's
    /// nonfinite replacement to individual operators.
    #[inline]
    #[doc(hidden)]
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub fn execute_raw(&mut self, program: &CompiledExpr, ctx: &Context) -> Value {
        if let Some(kernel) = &program.kernel {
            if self.sdt_states.len() < program.sdt_count {
                self.sdt_states
                    .resize(program.sdt_count, SdtState::default());
            }
            if let Some(value) = kernel.execute_raw(program, ctx, &mut self.sdt_states) {
                return value;
            }
        }
        let value = self.interpret::<false>(program, ctx);
        if value.is_nan() && ctx.expression_dialect == ExpressionDialect::Xyce {
            return self.signed_nan(program, ctx);
        }
        value
    }

    /// The NaN `program` comes to at `ctx`, its sign the one a kernel gives.
    /// Running the bytecode again changes no more than running it once: each
    /// `sdt` writes its trial from the accepted history.
    #[cold]
    #[cfg_attr(feature = "vm-census", track_caller)]
    fn signed_nan(&mut self, program: &CompiledExpr, ctx: &Context) -> Value {
        self.interpret::<true>(program, ctx)
    }

    /// The running rounding-error bound of `program`'s raw value at `ctx`:
    /// `mu` such that the value [`Self::execute_raw`] returns differs from the
    /// exact value of the same program on the same inputs by at most
    /// `u * mu` to first order, `u` being the unit roundoff. Every input is
    /// exact; each instruction applies the rule of
    /// [`spice_expr::unary_rounding_bound`] and its kind, as the program's
    /// installed kernel does when it has the compiled companion.
    ///
    /// `None` when there is no finite bound: an instruction without a rule
    /// (a table, a source waveform or seeded noise) on the path to the value,
    /// an infinite slope, or a non-finite value. With a kernel installed the
    /// answer is the kernel's alone, and `None` from a kernel without the
    /// companion; the bytecode runs only where it is the evaluator. Changes
    /// no state.
    #[doc(hidden)]
    #[cfg_attr(feature = "vm-census", track_caller)]
    pub fn rounding_bound(&self, program: &CompiledExpr, ctx: &Context) -> Option<Value> {
        if let Some(kernel) = &program.kernel {
            return kernel
                .rounding_bound(program, ctx, &self.sdt_states)
                .filter(|mu| mu.is_finite());
        }
        let (value, mu) = self.bounded_value(program, ctx)?;
        (value.is_finite() && mu.is_finite()).then_some(mu)
    }

    /// The bytecode's value at `ctx` and its running rounding bound, the two
    /// carried together instruction by instruction; `None` where the
    /// bytecode is malformed.
    #[cfg_attr(feature = "vm-census", track_caller)]
    fn bounded_value(&self, program: &CompiledExpr, ctx: &Context) -> Option<(Value, Value)> {
        rspice_veriloga_runtime::vm_census!("expr rounding bound: bytecode, no kernel");
        let mut stack: Vec<(Value, Value)> = Vec::with_capacity(16);
        let dialect = ctx.expression_dialect;
        let domain = ctx.logarithm_domain;
        let unary = |stack: &mut Vec<(Value, Value)>, op: SpiceOp| -> Option<()> {
            let (a, mu_a) = stack.pop()?;
            let r = op.eval(&[a]);
            stack.push((r, unary_rounding_bound(op, a, r, mu_a)));
            Some(())
        };
        let binary = |stack: &mut Vec<(Value, Value)>, op: SpiceOp| -> Option<()> {
            let (b, mu_b) = stack.pop()?;
            let (a, mu_a) = stack.pop()?;
            let r = op.eval(&[a, b]);
            stack.push((r, binary_rounding_bound(op, a, b, r, mu_a, mu_b)));
            Some(())
        };
        // An instruction without a rule: its value as the bytecode gives it,
        // and no bound.
        let unbounded =
            |stack: &mut Vec<(Value, Value)>, count: usize, value: Value| -> Option<()> {
                let start = stack.len().checked_sub(count)?;
                stack.truncate(start);
                stack.push((value, Value::INFINITY));
                Some(())
            };
        for instruction in &program.instructions {
            let exact = |value: Value| (value, 0.0);
            if let Some(op) = table_op(instruction, dialect, domain) {
                if op.arity() == 1 {
                    unary(&mut stack, op)?;
                } else {
                    binary(&mut stack, op)?;
                }
                continue;
            }
            match instruction {
                Instruction::PushConst(value) => stack.push(exact(*value)),
                Instruction::PushTime => stack.push(exact(ctx.time)),
                Instruction::Dup => stack.push(stack.last().copied().unwrap_or((0.0, 0.0))),
                Instruction::PushFreq => stack.push(exact(ctx.frequency)),
                Instruction::PushTemperature => stack.push(exact(ctx.temperature)),
                Instruction::PushThermalVoltage => {
                    stack.push(exact(crate::constants::thermal_voltage(
                        crate::constants::celsius_to_kelvin(ctx.temperature),
                    )))
                }
                Instruction::PushGmin => stack.push(exact(ctx.gmin)),
                Instruction::LoadVoltage(index) => {
                    stack.push(exact(ctx.voltages.get(*index).copied().unwrap_or(0.0)))
                }
                Instruction::LoadCurrent(index) => {
                    stack.push(exact(ctx.currents.get(*index).copied().unwrap_or(0.0)))
                }
                Instruction::Min(count) | Instruction::Max(count) => {
                    let op = if matches!(instruction, Instruction::Min(_)) {
                        SpiceOp::Min
                    } else {
                        SpiceOp::Max
                    };
                    let start = stack.len().checked_sub(*count)?;
                    let mut operands = stack.drain(start..);
                    let first = operands.next()?;
                    let folded = operands.fold(first, |(a, mu_a), (b, mu_b)| {
                        let r = op.eval(&[a, b]);
                        (r, binary_rounding_bound(op, a, b, r, mu_a, mu_b))
                    });
                    stack.push(folded);
                }
                Instruction::Table(count) | Instruction::Pwl(count) => {
                    if *count < 3 {
                        return None;
                    }
                    let start = stack.len().checked_sub(*count)?;
                    let args: Vec<Value> = stack[start..].iter().map(|&(value, _)| value).collect();
                    let value = if matches!(instruction, Instruction::Table(_)) {
                        spice_expr::table_interpolate_from_args(args[0], &args[1..])
                    } else {
                        spice_expr::pwl_interpolate_from_args(args[0], &args[1..])
                    };
                    unbounded(&mut stack, *count, value)?;
                }
                Instruction::LookupTable(index) => {
                    let (x, _) = *stack.last()?;
                    let value = program
                        .lookup_tables
                        .get(*index)
                        .map(|table| lookup_table_interpolate_with_derivative(x, table, dialect).0)
                        .unwrap_or(0.0);
                    unbounded(&mut stack, 1, value)?;
                }
                Instruction::SpicePulse(count)
                | Instruction::SpiceSin(count)
                | Instruction::SpiceExp(count)
                | Instruction::SpiceSffm(count) => {
                    let waveform = match instruction {
                        Instruction::SpicePulse(_) => SpiceWaveform::Pulse,
                        Instruction::SpiceSin(_) => SpiceWaveform::Sin,
                        Instruction::SpiceExp(_) => SpiceWaveform::Exp,
                        _ => SpiceWaveform::Sffm,
                    };
                    let start = stack.len().checked_sub(*count)?;
                    let args: Vec<Value> = stack[start..].iter().map(|&(value, _)| value).collect();
                    unbounded(&mut stack, *count, waveform.value(ctx.time, &args))?;
                }
                Instruction::SeededRandom(function, count) => {
                    let seed = if *count == 2 {
                        stack.last()?.0
                    } else {
                        DEFAULT_RANDOM_SEED
                    };
                    let x = stack.get(stack.len().checked_sub(*count)?)?.0;
                    unbounded(&mut stack, *count, seeded_random(*function, seed, x).0)?;
                }
                Instruction::Sdt(index) => {
                    let (input, mu_input) = stack.pop()?;
                    let state = self.sdt_states.get(*index).copied().unwrap_or_default();
                    let dt = if ctx.time == 0.0 {
                        0.0
                    } else {
                        (ctx.time - state.accepted_time).max(0.0)
                    };
                    let r = state.accepted_integral + 0.5 * (state.accepted_input + input) * dt;
                    let mu = sdt_rounding_bound(state.accepted_input, input, dt, r, mu_input);
                    stack.push((r, mu));
                }
                Instruction::Wrap => {
                    let (modulus, mu_modulus) = stack.pop()?;
                    let (value, mu) = stack.pop()?;
                    let r = wrap(value, modulus);
                    // The remainder's rule, and the turn added to a negative
                    // one, which rounds.
                    let mu = if modulus > 0.0 {
                        let remainder = spice_expr::modulo(value, modulus);
                        let bound = binary_rounding_bound(
                            SpiceOp::Modulo,
                            value,
                            modulus,
                            remainder,
                            mu,
                            mu_modulus,
                        );
                        if remainder < 0.0 {
                            binary_rounding_bound(
                                SpiceOp::Add,
                                remainder,
                                modulus,
                                r,
                                bound,
                                mu_modulus,
                            )
                        } else {
                            bound
                        }
                    } else {
                        mu
                    };
                    stack.push((r, mu));
                }
                Instruction::Limit(count) => match count {
                    2 => {
                        let nominal = stack.get(stack.len().checked_sub(2)?).copied()?;
                        stack.truncate(stack.len() - 2);
                        stack.push(nominal);
                    }
                    3 => {
                        let (upper, mu_upper) = stack.pop()?;
                        let (lower, mu_lower) = stack.pop()?;
                        let (value, mu_value) = stack.pop()?;
                        let r = spice_expr::limit(dialect, value, lower, upper);
                        let mu = limit_rounding_bound(
                            dialect, value, lower, upper, mu_value, mu_lower, mu_upper,
                        );
                        stack.push((r, mu));
                    }
                    _ => return None,
                },
                Instruction::IfElse => {
                    let otherwise = stack.pop()?;
                    let then = stack.pop()?;
                    let (condition, _) = stack.pop()?;
                    stack.push(if condition != 0.0 { then } else { otherwise });
                }
                _ => return None,
            }
        }
        stack.pop()
    }

    /// Run `program`'s bytecode. With `FIRST_NAN`, for a value known to come
    /// to a NaN, a sum or product of two gives the first; see
    /// [`spice_expr::first_nan`].
    #[cfg_attr(feature = "vm-census", track_caller)]
    fn interpret<const FIRST_NAN: bool>(&mut self, program: &CompiledExpr, ctx: &Context) -> Value {
        rspice_veriloga_runtime::vm_census!(if program.kernel.is_some() {
            "expr bytecode: kernel declined"
        } else {
            "expr bytecode: no kernel"
        });
        self.stack.clear();

        for instr in &program.instructions {
            match instr {
                Instruction::PushConst(v) => self.stack.push(*v),
                Instruction::PushTime => self.stack.push(ctx.time),
                Instruction::Dup => self.stack.push(self.stack.last().copied().unwrap_or(0.0)),
                Instruction::PushFreq => self.stack.push(ctx.frequency),
                Instruction::PushTemperature => self.stack.push(ctx.temperature),
                Instruction::PushThermalVoltage => {
                    self.stack.push(crate::constants::thermal_voltage(
                        crate::constants::celsius_to_kelvin(ctx.temperature),
                    ))
                }
                Instruction::PushGmin => self.stack.push(ctx.gmin),

                Instruction::LoadVoltage(idx) => {
                    let v = ctx.voltages.get(*idx).copied().unwrap_or(0.0);
                    self.stack.push(v);
                }
                Instruction::LoadCurrent(idx) => {
                    let i = ctx.currents.get(*idx).copied().unwrap_or(0.0);
                    self.stack.push(i);
                }

                // Binary operations
                Instruction::Add if FIRST_NAN => {
                    self.binary_op(|a, b| spice_expr::first_nan(a + b, a));
                }
                Instruction::Mul if FIRST_NAN => {
                    self.binary_op(|a, b| spice_expr::first_nan(a * b, a));
                }
                Instruction::Add => self.binary_op(spice_expr::add),
                Instruction::Sub => self.binary_op(spice_expr::subtract),
                Instruction::Mul => self.binary_op(spice_expr::multiply),
                Instruction::Div => self.binary_op(spice_expr::divide),
                Instruction::Pow | Instruction::FunctionPow => self.binary_op(spice_expr::real_pow),

                // Comparisons
                Instruction::Lt => self.binary_op(spice_expr::less),
                Instruction::Le => self.binary_op(spice_expr::less_equal),
                Instruction::Gt => self.binary_op(spice_expr::greater),
                Instruction::Ge => self.binary_op(spice_expr::greater_equal),
                Instruction::Eq => self.binary_op(spice_expr::equal),
                Instruction::Ne => self.binary_op(spice_expr::not_equal),

                // Logical
                Instruction::And => self.binary_op(spice_expr::and),
                Instruction::Or => self.binary_op(spice_expr::or),

                // Unary operations
                Instruction::Neg => self.unary_op(spice_expr::negate),
                Instruction::Not => self.unary_op(spice_expr::not),

                // Math functions
                Instruction::Abs => self.unary_op(spice_expr::abs),
                Instruction::Sqrt => self.unary_op(spice_expr::sqrt),
                Instruction::Exp => self.unary_op(spice_expr::exp),
                Instruction::Log => {
                    let dialect = ctx.expression_dialect;
                    let domain = ctx.logarithm_domain;
                    self.unary_op(|a| spice_expr::log(dialect, domain, a));
                }
                Instruction::Ln => {
                    let domain = ctx.logarithm_domain;
                    self.unary_op(move |a| spice_expr::ln(domain, a));
                }
                Instruction::Log10 => {
                    let domain = ctx.logarithm_domain;
                    self.unary_op(move |a| spice_expr::log10(domain, a));
                }
                Instruction::Sin => self.unary_op(spice_expr::sin),
                Instruction::Cos => self.unary_op(spice_expr::cos),
                Instruction::Tan => self.unary_op(spice_expr::tan),
                Instruction::Asin => self.unary_op(spice_expr::asin),
                Instruction::Acos => self.unary_op(spice_expr::acos),
                Instruction::Atan => self.unary_op(spice_expr::atan),
                Instruction::Atan2 => self.binary_op(spice_expr::atan2),
                Instruction::Sinh => self.unary_op(spice_expr::sinh),
                Instruction::Cosh => self.unary_op(spice_expr::cosh),
                Instruction::Tanh => {
                    let dialect = ctx.expression_dialect;
                    self.unary_op(|a| spice_expr::tanh(dialect, a));
                }
                Instruction::Asinh => self.unary_op(spice_expr::asinh),
                Instruction::Acosh => self.unary_op(spice_expr::acosh),
                Instruction::Atanh => {
                    let dialect = ctx.expression_dialect;
                    self.unary_op(|a| spice_expr::atanh(dialect, a));
                }
                Instruction::Trunc => self.unary_op(spice_expr::trunc),
                Instruction::Floor => self.unary_op(spice_expr::floor),
                Instruction::Ceil => self.unary_op(spice_expr::ceil),
                Instruction::Round => self.unary_op(spice_expr::round),
                Instruction::Sqr => self.unary_op(spice_expr::sqr),
                Instruction::Sign => self.unary_op(spice_expr::ordered_sign),
                Instruction::HspiceSign => self.binary_op(spice_expr::hspice_sign),
                Instruction::Uramp => self.unary_op(spice_expr::uramp),
                Instruction::Stp => self.unary_op(spice_expr::stp),
                Instruction::Ustep => self.unary_op(spice_expr::ustep),
                Instruction::U2 => self.unary_op(spice_expr::u2),
                Instruction::Eq0 => self.unary_op(spice_expr::eq0),
                Instruction::Ne0 => self.unary_op(spice_expr::ne0),
                Instruction::Gt0 => self.unary_op(spice_expr::gt0),
                Instruction::Lt0 => self.unary_op(spice_expr::lt0),
                Instruction::Ge0 => self.unary_op(spice_expr::ge0),
                Instruction::Le0 => self.unary_op(spice_expr::le0),

                // Multi-arg functions
                Instruction::Min(arg_count) => {
                    self.reduce_args(*arg_count, spice_expr::min);
                }
                Instruction::Max(arg_count) => {
                    self.reduce_args(*arg_count, spice_expr::max);
                }
                Instruction::Pwr => {
                    let dialect = ctx.expression_dialect;
                    self.binary_op(|a, b| spice_expr::real_function_pwr(a, b, dialect));
                }
                Instruction::Pwrs => {
                    self.binary_op(spice_expr::real_function_pwrs);
                }
                Instruction::Mod => self.binary_op(spice_expr::modulo),
                Instruction::Table(arg_count) => {
                    if *arg_count >= 3 && self.stack.len() >= *arg_count {
                        let start = self.stack.len() - *arg_count;
                        let args = &self.stack[start..];
                        let x = args[0];
                        let result = spice_expr::table_interpolate_from_args(x, &args[1..]);
                        self.stack.truncate(start);
                        self.stack.push(result);
                    }
                }
                Instruction::Pwl(arg_count) => {
                    if *arg_count >= 3 && self.stack.len() >= *arg_count {
                        let start = self.stack.len() - *arg_count;
                        let args = &self.stack[start..];
                        let x = args[0];
                        let result = spice_expr::pwl_interpolate_from_args(x, &args[1..]);
                        self.stack.truncate(start);
                        self.stack.push(result);
                    }
                }
                Instruction::LookupTable(index) => {
                    if let Some(x) = self.stack.pop() {
                        let result = program
                            .lookup_tables
                            .get(*index)
                            .map(|table| {
                                lookup_table_interpolate_with_derivative(
                                    x,
                                    table,
                                    ctx.expression_dialect,
                                )
                                .0
                            })
                            .unwrap_or(0.0);
                        self.stack.push(result);
                    }
                }
                Instruction::SpicePulse(arg_count) => {
                    if self.stack.len() >= *arg_count {
                        let start = self.stack.len() - *arg_count;
                        let args = &self.stack[start..];
                        let result = SpiceWaveform::Pulse.value(ctx.time, args);
                        self.stack.truncate(start);
                        self.stack.push(result);
                    }
                }
                Instruction::SpiceSin(arg_count) => {
                    if self.stack.len() >= *arg_count {
                        let start = self.stack.len() - *arg_count;
                        let args = &self.stack[start..];
                        let result = SpiceWaveform::Sin.value(ctx.time, args);
                        self.stack.truncate(start);
                        self.stack.push(result);
                    }
                }
                Instruction::SpiceExp(arg_count) => {
                    if self.stack.len() >= *arg_count {
                        let start = self.stack.len() - *arg_count;
                        let args = &self.stack[start..];
                        let result = SpiceWaveform::Exp.value(ctx.time, args);
                        self.stack.truncate(start);
                        self.stack.push(result);
                    }
                }
                Instruction::SpiceSffm(arg_count) => {
                    if self.stack.len() >= *arg_count {
                        let start = self.stack.len() - *arg_count;
                        let args = &self.stack[start..];
                        let result = SpiceWaveform::Sffm.value(ctx.time, args);
                        self.stack.truncate(start);
                        self.stack.push(result);
                    }
                }
                Instruction::SeededRandom(function, arg_count) => {
                    let seed = if *arg_count == 2 {
                        self.stack.pop().unwrap_or(DEFAULT_RANDOM_SEED)
                    } else {
                        DEFAULT_RANDOM_SEED
                    };
                    let x = self.stack.pop().unwrap_or(0.0);
                    self.stack.push(seeded_random(*function, seed, x).0);
                }
                Instruction::Sdt(index) => {
                    let input = self.stack.pop().unwrap_or(0.0);
                    if self.sdt_states.len() <= *index {
                        self.sdt_states.resize(*index + 1, SdtState::default());
                    }
                    let state = &mut self.sdt_states[*index];
                    let dt = if ctx.time == 0.0 {
                        0.0
                    } else {
                        (ctx.time - state.accepted_time).max(0.0)
                    };
                    state.trial_input = input;
                    state.trial_integral =
                        state.accepted_integral + 0.5 * (state.accepted_input + input) * dt;
                    self.stack.push(state.trial_integral);
                }
                Instruction::Wrap => self.binary_op(wrap),

                Instruction::Limit(arg_count) => match arg_count {
                    2 if self.stack.len() >= 2 => {
                        // The behavioral VM has no statistical sampling mode.
                        // Xyce's two-argument HSPICE LIMIT therefore evaluates
                        // to its nominal first argument without consuming the
                        // variation operand.
                        let start = self.stack.len() - 2;
                        let nominal = self.stack[start];
                        self.stack.truncate(start);
                        self.stack.push(nominal);
                    }
                    3 if self.stack.len() >= 3 => {
                        let hi = self.stack.pop().unwrap();
                        let lo = self.stack.pop().unwrap();
                        let x = self.stack.pop().unwrap();
                        self.stack
                            .push(spice_expr::limit(ctx.expression_dialect, x, lo, hi));
                    }
                    _ => {}
                },

                Instruction::IfElse => {
                    // if(cond, then, else) - pop 3, push 1
                    if self.stack.len() >= 3 {
                        let else_val = self.stack.pop().unwrap();
                        let then_val = self.stack.pop().unwrap();
                        let cond = self.stack.pop().unwrap();
                        self.stack
                            .push(if cond != 0.0 { then_val } else { else_val });
                    }
                }
            }
        }

        self.stack.pop().unwrap_or(0.0)
    }

    #[inline]
    fn binary_op(&mut self, f: impl Fn(Value, Value) -> Value) {
        if self.stack.len() >= 2 {
            let b = self.stack.pop().unwrap();
            let a = self.stack.pop().unwrap();
            self.stack.push(f(a, b));
        }
    }

    #[inline]
    fn reduce_args(&mut self, count: usize, f: impl Fn(Value, Value) -> Value) {
        if count == 0 || self.stack.len() < count {
            return;
        }
        let start = self.stack.len() - count;
        let mut values = self.stack.drain(start..);
        let Some(first) = values.next() else {
            return;
        };
        let result = values.fold(first, f);
        self.stack.push(result);
    }

    #[inline]
    fn unary_op(&mut self, f: impl Fn(Value) -> Value) {
        if let Some(a) = self.stack.pop() {
            self.stack.push(f(a));
        }
    }
}

/// The table operation `instruction` applies to its operands in `dialect`
/// and `domain`, when it is one: the operation the bytecode, a compiled
/// kernel and a constant fold all evaluate it by.
fn table_op(
    instruction: &Instruction,
    dialect: ExpressionDialect,
    domain: LogarithmDomain,
) -> Option<SpiceOp> {
    Some(match instruction {
        Instruction::Add => SpiceOp::Add,
        Instruction::Sub => SpiceOp::Subtract,
        Instruction::Mul => SpiceOp::Multiply,
        Instruction::Div => SpiceOp::Divide,
        Instruction::Pow | Instruction::FunctionPow => SpiceOp::Pow,
        Instruction::Lt => SpiceOp::Less,
        Instruction::Le => SpiceOp::LessEqual,
        Instruction::Gt => SpiceOp::Greater,
        Instruction::Ge => SpiceOp::GreaterEqual,
        Instruction::Eq => SpiceOp::Equal,
        Instruction::Ne => SpiceOp::NotEqual,
        Instruction::And => SpiceOp::And,
        Instruction::Or => SpiceOp::Or,
        Instruction::Neg => SpiceOp::Negate,
        Instruction::Not => SpiceOp::Not,
        Instruction::Abs => SpiceOp::Abs,
        Instruction::Sqrt => SpiceOp::Sqrt,
        Instruction::Exp => SpiceOp::Exp,
        Instruction::Log => SpiceOp::log(dialect, domain),
        Instruction::Ln => SpiceOp::ln(domain),
        Instruction::Log10 => SpiceOp::log10(domain),
        Instruction::Sin => SpiceOp::Sin,
        Instruction::Cos => SpiceOp::Cos,
        Instruction::Tan => SpiceOp::Tan,
        Instruction::Asin => SpiceOp::Asin,
        Instruction::Acos => SpiceOp::Acos,
        Instruction::Atan => SpiceOp::Atan,
        Instruction::Atan2 => SpiceOp::Atan2,
        Instruction::Sinh => SpiceOp::Sinh,
        Instruction::Cosh => SpiceOp::Cosh,
        Instruction::Tanh => SpiceOp::tanh(dialect),
        Instruction::Asinh => SpiceOp::Asinh,
        Instruction::Acosh => SpiceOp::Acosh,
        Instruction::Atanh => SpiceOp::atanh(dialect),
        Instruction::Trunc => SpiceOp::Trunc,
        Instruction::Floor => SpiceOp::Floor,
        Instruction::Ceil => SpiceOp::Ceil,
        Instruction::Round => SpiceOp::Round,
        Instruction::Sqr => SpiceOp::Sqr,
        Instruction::Sign => SpiceOp::Sign,
        Instruction::HspiceSign => SpiceOp::HspiceSign,
        Instruction::Uramp => SpiceOp::Uramp,
        Instruction::Stp => SpiceOp::Stp,
        Instruction::Ustep => SpiceOp::Ustep,
        Instruction::U2 => SpiceOp::U2,
        Instruction::Eq0 => SpiceOp::Eq0,
        Instruction::Ne0 => SpiceOp::Ne0,
        Instruction::Gt0 => SpiceOp::Gt0,
        Instruction::Lt0 => SpiceOp::Lt0,
        Instruction::Ge0 => SpiceOp::Ge0,
        Instruction::Le0 => SpiceOp::Le0,
        Instruction::Pwr => SpiceOp::pwr(dialect),
        Instruction::Pwrs => SpiceOp::Pwrs,
        Instruction::Mod => SpiceOp::Modulo,
        _ => return None,
    })
}

/// The raw value of `program` at `ctx`, folded once while compiling: each
/// instruction applies the operation the bytecode applies, to the same
/// bits, and nothing runs the bytecode interpreter. For a program whose
/// inputs are all fixed, such as a constant subexpression. `None` for an
/// `sdt` integral, whose state a fold has none of, and for a malformed
/// program.
#[doc(hidden)]
#[cfg_attr(feature = "vm-census", track_caller)]
pub fn fold_program(program: &CompiledExpr, ctx: &Context) -> Option<Value> {
    let value = fold::<false>(program, ctx)?;
    if value.is_nan() && ctx.expression_dialect == ExpressionDialect::Xyce {
        return fold::<true>(program, ctx);
    }
    Some(value)
}

/// [`fold_program`], with `FIRST_NAN` as [`Vm::interpret`] has it.
#[cfg_attr(feature = "vm-census", track_caller)]
fn fold<const FIRST_NAN: bool>(program: &CompiledExpr, ctx: &Context) -> Option<Value> {
    rspice_veriloga_runtime::vm_census!("compile: constant fold");
    let dialect = ctx.expression_dialect;
    let domain = ctx.logarithm_domain;
    let mut stack: Vec<Value> = Vec::with_capacity(16);
    for instruction in &program.instructions {
        if let Some(op) = table_op(instruction, dialect, domain) {
            let start = stack.len().checked_sub(op.arity())?;
            let value = op.eval(&stack[start..]);
            let value = if FIRST_NAN && matches!(op, SpiceOp::Add | SpiceOp::Multiply) {
                spice_expr::first_nan(value, stack[start])
            } else {
                value
            };
            stack.truncate(start);
            stack.push(value);
            continue;
        }
        let operands = |stack: &mut Vec<Value>, count: usize| {
            let start = stack.len().checked_sub(count)?;
            Some(stack.split_off(start))
        };
        let value = match instruction {
            Instruction::PushConst(value) => *value,
            Instruction::PushTime => ctx.time,
            Instruction::Dup => stack.last().copied().unwrap_or(0.0),
            Instruction::PushFreq => ctx.frequency,
            Instruction::PushTemperature => ctx.temperature,
            Instruction::PushThermalVoltage => crate::constants::thermal_voltage(
                crate::constants::celsius_to_kelvin(ctx.temperature),
            ),
            Instruction::PushGmin => ctx.gmin,
            Instruction::LoadVoltage(index) => ctx.voltages.get(*index).copied().unwrap_or(0.0),
            Instruction::LoadCurrent(index) => ctx.currents.get(*index).copied().unwrap_or(0.0),
            Instruction::Wrap => {
                let operands = operands(&mut stack, 2)?;
                wrap(operands[0], operands[1])
            }
            Instruction::Min(count) | Instruction::Max(count) => {
                let step = if matches!(instruction, Instruction::Min(_)) {
                    spice_expr::min
                } else {
                    spice_expr::max
                };
                let values = operands(&mut stack, *count)?;
                let (&first, rest) = values.split_first()?;
                rest.iter().fold(first, |a, &b| step(a, b))
            }
            Instruction::Table(count) | Instruction::Pwl(count) if *count >= 3 => {
                let values = operands(&mut stack, *count)?;
                if matches!(instruction, Instruction::Table(_)) {
                    spice_expr::table_interpolate_from_args(values[0], &values[1..])
                } else {
                    spice_expr::pwl_interpolate_from_args(values[0], &values[1..])
                }
            }
            Instruction::LookupTable(index) => {
                let x = stack.pop()?;
                program
                    .lookup_tables
                    .get(*index)
                    .map(|table| lookup_table_interpolate_with_derivative(x, table, dialect).0)
                    .unwrap_or(0.0)
            }
            Instruction::SpicePulse(count)
            | Instruction::SpiceSin(count)
            | Instruction::SpiceExp(count)
            | Instruction::SpiceSffm(count) => {
                let waveform = match instruction {
                    Instruction::SpicePulse(_) => SpiceWaveform::Pulse,
                    Instruction::SpiceSin(_) => SpiceWaveform::Sin,
                    Instruction::SpiceExp(_) => SpiceWaveform::Exp,
                    _ => SpiceWaveform::Sffm,
                };
                waveform.value(ctx.time, &operands(&mut stack, *count)?)
            }
            Instruction::SeededRandom(function, count) => {
                let seed = if *count == 2 {
                    stack.pop()?
                } else {
                    DEFAULT_RANDOM_SEED
                };
                seeded_random(*function, seed, stack.pop()?).0
            }
            Instruction::Limit(2) => {
                let values = operands(&mut stack, 2)?;
                values[0]
            }
            Instruction::Limit(3) => {
                let values = operands(&mut stack, 3)?;
                spice_expr::limit(dialect, values[0], values[1], values[2])
            }
            Instruction::IfElse => {
                let values = operands(&mut stack, 3)?;
                if values[0] != 0.0 {
                    values[1]
                } else {
                    values[2]
                }
            }
            _ => return None,
        };
        stack.push(value);
    }
    Some(stack.pop().unwrap_or(0.0))
}

/// [`fold_program`]'s value past the expression boundary, as
/// [`Vm::execute`] gives one; NaN where the fold has none.
#[doc(hidden)]
#[cfg_attr(feature = "vm-census", track_caller)]
pub fn fold_value(program: &CompiledExpr, ctx: &Context) -> Value {
    super::normalize_expression_boundary(
        fold_program(program, ctx).unwrap_or(Value::NAN),
        ctx.expression_dialect,
    )
}

/// `rand(x)`, `random(x)` or `white(x)` under `seed`, with its slope in `x`;
/// see [`spice_expr::seeded_random`].
#[doc(hidden)]
pub fn seeded_random(function: super::Function, seed: Value, x: Value) -> (Value, Value) {
    let kind = match function {
        super::Function::Rand => SeededRandom::Rand,
        super::Function::Random => SeededRandom::Random,
        _ => SeededRandom::White,
    };
    spice_expr::seeded_random(kind, seed, x)
}

/// The source waveform an implicit-time function evaluates, if it is one.
pub(crate) fn spice_waveform(function: super::Function) -> Option<SpiceWaveform> {
    match function {
        super::Function::SpicePulse => Some(SpiceWaveform::Pulse),
        super::Function::SpiceSin => Some(SpiceWaveform::Sin),
        super::Function::SpiceExp => Some(SpiceWaveform::Exp),
        super::Function::SpiceSffm => Some(SpiceWaveform::Sffm),
        _ => None,
    }
}

/// Outgoing derivatives of implicit-time waveforms with fixed parameters;
/// see [`spice_expr::spice_waveform_value_and_time_derivative`].
pub(crate) fn spice_waveform_value_and_time_derivative(
    function: super::Function,
    args: &[Value],
    time: Value,
) -> Option<(Value, Value)> {
    spice_expr::spice_waveform_value_and_time_derivative(spice_waveform(function)?, args, time)
}

/// Authored sinusoidal clocks of implicit-time functions, using their actual
/// evaluator defaults. This does not bound all modulation sidebands.
#[doc(hidden)]
pub fn spice_waveform_max_tone_cycles(
    function: super::Function,
    args: &[Value],
    period: Value,
) -> Value {
    match function {
        super::Function::SpiceSin => {
            let [_, amplitude, frequency, _, _, _] = spice_waveform_parameters(args);
            if amplitude == 0.0 {
                0.0
            } else {
                frequency.abs() * period
            }
        }
        super::Function::SpiceSffm => {
            let [_, amplitude, carrier, modulation, signal] = spice_waveform_parameters(args);
            if amplitude == 0.0 {
                0.0
            } else {
                carrier
                    .abs()
                    .max(if modulation == 0.0 { 0.0 } else { signal.abs() })
                    * period
            }
        }
        _ => 0.0,
    }
}

/// Resolve implicit PULSE feature widths with the evaluator's own defaults.
#[doc(hidden)]
pub fn spice_waveform_minimum_interval(function: super::Function, args: &[Value]) -> Option<Value> {
    if function != super::Function::SpicePulse {
        return None;
    }
    let [v1, v2, _, rise, fall, width, period] = spice_waveform_parameters(args);
    if v1 == v2 || (rise <= 0.0 && fall <= 0.0 && width <= 0.0) {
        return None;
    }
    [rise, fall, width, period - rise - width - fall]
        .into_iter()
        .filter(|value| *value > 0.0 && value.is_finite())
        .reduce(Value::min)
}

/// Certify implicit-time functions using the same resolved parameters as
/// their evaluator. Their defaults differ from independent source cards.
#[doc(hidden)]
pub fn spice_waveform_is_periodic(
    function: super::Function,
    args: &[Value],
    period: Value,
    autonomous: bool,
) -> bool {
    use super::Function;
    use crate::numerics::is_integral_cycle_count;
    if args.iter().any(|value| !value.is_finite()) {
        return false;
    }
    let frequency_repeats = |frequency: Value| {
        frequency == 0.0 || (!autonomous && is_integral_cycle_count((frequency * period).abs()))
    };
    match function {
        Function::SpiceSin => {
            let [_, amplitude, frequency, delay, damping, _] = spice_waveform_parameters(args);
            amplitude == 0.0
                || (autonomous && delay > period)
                || (damping == 0.0
                    && (delay <= 0.0 || frequency == 0.0)
                    && frequency_repeats(frequency))
        }
        Function::SpicePulse => {
            let [v1, v2, delay, rise, fall, width, source_period] = spice_waveform_parameters(args);
            v1 == v2
                || (autonomous && delay > period)
                || (!autonomous
                    && rise >= 0.0
                    && fall >= 0.0
                    && width >= 0.0
                    && (delay <= 0.0 || delay <= source_period - (rise + width + fall))
                    && is_integral_cycle_count(period / source_period))
        }
        Function::SpiceExp => {
            let [v1, v2, td1, _, td2, _] = spice_exp_parameters(args);
            v1 == v2 || (autonomous && td1 > period && td2 > period)
        }
        Function::SpiceSffm => {
            let [_, amplitude, carrier, modulation, signal] = spice_waveform_parameters(args);
            amplitude == 0.0
                || (frequency_repeats(carrier) && (modulation == 0.0 || frequency_repeats(signal)))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::{LOGARITHM_MIN_ARGUMENT, compile, parse_expression_strict};

    /// An accepted phase is kept within one turn and its turns are counted
    /// once, however often a step is tried; what it reads does not change.
    #[test]
    fn a_phase_counts_each_accepted_turn_once() {
        let program = compile(&parse_expression_strict("idtmod(v(a), 0.25, 2)").unwrap());
        let mut vm = Vm::new();
        vm.set_moduli(&program, &Context::transient(&[], &[], 0.0));
        let at = |vm: &mut Vm, rate: Value, time: Value| {
            vm.execute(&program, &Context::transient(&[rate], &[], time))
        };
        assert_eq!(at(&mut vm, 1.0, 0.0), 0.25);
        vm.accept_transient_step(0.0);
        // A trial that is thrown away turns many times and leaves nothing.
        assert_eq!(at(&mut vm, 1.0, 100.0), 0.25);
        assert_eq!(at(&mut vm, 1.0, 5.0), 1.25);
        assert_eq!(at(&mut vm, 1.0, 5.0), 1.25);
        vm.accept_transient_step(5.0);
        let history = vm.accepted_sdt_history(1);
        assert_eq!((history[0].integral, history[0].turns), (1.0, 2));
        assert_eq!(at(&mut vm, 1.0, 5.0), 1.25);
        let mut restored = Vm::new();
        restored.set_moduli(&program, &Context::transient(&[], &[], 0.0));
        restored.restore_sdt_history(&history);
        for vm in [&mut vm, &mut restored] {
            assert_eq!(at(vm, -7.0, 7.0), 1.25 - 6.0 + 6.0);
            vm.accept_transient_step(7.0);
            let state = vm.accepted_sdt_history(1)[0];
            assert_eq!((state.integral, state.turns), (1.0, -1));
        }
    }

    /// A constant folded while compiling has the bytecode's bits, in every
    /// dialect and logarithm domain, at every kind of instruction a constant
    /// can hold.
    #[test]
    fn a_constant_fold_gives_the_bytecode_bits() {
        let sources = [
            "1+2*3-4/7",
            "2**0.5",
            "(-8)**(1/3)",
            "pow(-8, 2)",
            "pwr(-8, 1/3)",
            "pwrs(-2, 3)",
            "ln(0)",
            "log(-1)",
            "log10(1e-300*1e-300)",
            "sqrt(-1)",
            "atanh(1)",
            "atanh(0.9999999999999)",
            "tanh(25)",
            "acosh(0.5)",
            "asin(2)+acos(-2)",
            "atan2(-0, -1)",
            "min(3, -0, 0, 2)",
            "max(-0, 0)",
            "limit(5, 1, 3)",
            "limit(5, 1)",
            "table(0.5, 0, 1, 1, 3)",
            "pwl(2, 0, 1, 1, 3)",
            "rand(3)",
            "random(2, 7)",
            "white(1.5)",
            "uramp(-1)+stp(0)+ustep(1)+u2(0.5)+sign(-0)",
            "floor(-2.5)+ceil(2.5)+round(2.5)+trunc(-2.5)",
            "5 % 3 + (2 < 3) + (2 >= 3) + (1 == 1) + (1 != 1) + (1 && 0) + (0 || 1)",
            "!(0.0)",
            "-(0.0)",
            "temper*vt+freq+gmin",
            "1/0",
            "0/0",
            "exp(800)",
            "1 ? 2 : 3",
        ];
        let mut checked = 0;
        for source in sources {
            let Ok(tree) = parse_expression_strict(source) else {
                continue;
            };
            let program = compile(&tree);
            for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
                for ieee in [false, true] {
                    let mut context = Context::dc(&[], &[])
                        .with_expression_dialect(dialect)
                        .with_temperature(31.0)
                        .with_frequency(1.0e3)
                        .with_gmin(1.0e-12);
                    if ieee {
                        context = context.with_ieee_logarithm();
                    }
                    let folded = fold_program(&program, &context);
                    let interpreted = Vm::new().execute_raw(&program, &context);
                    assert_eq!(
                        folded.map(f64::to_bits),
                        Some(interpreted.to_bits()),
                        "{source} in {dialect:?}, IEEE {ieee}"
                    );
                    assert_eq!(
                        fold_value(&program, &context).to_bits(),
                        Vm::new().execute(&program, &context).to_bits(),
                        "{source} past the boundary in {dialect:?}, IEEE {ieee}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked >= 4 * 30, "{checked} folds checked");
    }

    fn program(expression: &str) -> CompiledExpr {
        compile(
            &parse_expression_strict(expression)
                .unwrap_or_else(|error| panic!("parse `{expression}` failed: {error}")),
        )
    }

    /// The bound's walk computes the very value the bytecode does, bit for
    /// bit, in every instruction family it has a rule for and the ones it
    /// has none for.
    #[test]
    fn the_rounding_bound_walks_the_bytecode_value() {
        let expressions = [
            "5e7*v(a)-2.5e7*(abs(v(a)+1.6)-abs(v(a)-1.6))",
            "v(a)/v(b) + v(a)%v(b) - v(a)**v(b) + pow(v(a), 3) + pwr(v(a), 0.5) + pwrs(v(a), 1.5)",
            "sqrt(v(a)) + exp(v(b)) + ln(v(a)) + log(v(a)) + log10(v(b)) + sin(v(a))*cos(v(b))",
            "tan(v(a)) + asin(v(b)/4) + acos(v(b)/4) + atan(v(a)) + atan2(v(a), v(b))",
            "sinh(v(a)) + cosh(v(b)) + tanh(v(a)) + asinh(v(b)) + acosh(v(a)+2) + atanh(v(b)/4)",
            "floor(v(a)) + ceil(v(b)) + round(v(a)) + int(v(b)) + sqr(v(a)) + sgn(v(b)) + sign(v(a), v(b))",
            "uramp(v(a)) + stp(v(b)) + u(v(a)) + u2(v(b)) + min(v(a), v(b), 0.3) + max(v(a), v(b))",
            "limit(v(a), -0.5, 0.5) + (v(a) > v(b) ? v(a)*2 : v(b)/3) + (v(a) <= 1 && v(b) != 0)",
            "table(v(a), -1, 0, 0, 1, 2, 3) + pwl(v(b), 0, 0, 1, 2) + sdt(v(a))",
            "rand(v(a)) + time + temper",
        ];
        for expression in expressions {
            let program = program(expression);
            for &(a, b) in &[(0.124, -1.7), (1.25, 0.5), (-0.75, 2.5), (0.0, 3.0)] {
                for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
                    let voltages = [a, b];
                    let ctx =
                        Context::transient(&voltages, &[], 1.0e-6).with_expression_dialect(dialect);
                    let raw = Vm::new().execute_raw(&program, &ctx);
                    let (walked, _) = Vm::new()
                        .bounded_value(&program, &ctx)
                        .unwrap_or_else(|| panic!("`{expression}` has no walk"));
                    assert!(
                        walked.to_bits() == raw.to_bits() || (walked.is_nan() && raw.is_nan()),
                        "`{expression}` at ({a}, {b}) in {dialect:?}: walk {walked:e}, bytecode {raw:e}"
                    );
                }
            }
        }
    }

    /// The memristor rate cancels to rounding noise below its threshold:
    /// the bound covers the noise and is the size of the cancelled terms;
    /// a table on the path leaves no bound.
    #[test]
    fn the_rounding_bound_covers_a_cancelling_rate() {
        let rate = program("5e7*v(a)-2.5e7*(abs(v(a)+1.6)-abs(v(a)-1.6))");
        let unit_roundoff = Value::EPSILON / 2.0;
        for &a in &[0.124, 0.5, -1.2, 1.599_999] {
            let voltages = [a];
            let ctx = Context::dc(&voltages, &[]);
            let value = Vm::new().execute_raw(&rate, &ctx);
            let mu = Vm::new().rounding_bound(&rate, &ctx).expect("bounded");
            assert!(
                value.abs() <= unit_roundoff * mu,
                "{value:e} at {a} beyond u*mu {mu:e}"
            );
            assert!(mu > 4.0e7 && mu < 4.0e8, "mu {mu:e} at {a}");
        }
        let tabled = program("table(v(a), 0, 0, 1, 1) + v(a)");
        assert_eq!(
            Vm::new().rounding_bound(&tabled, &Context::dc(&[0.5], &[])),
            None
        );
        let exact = program("v(a)");
        assert_eq!(
            Vm::new().rounding_bound(&exact, &Context::dc(&[0.5], &[])),
            Some(0.0)
        );
    }

    fn eval(expression: &str, voltage: Value, dialect: ExpressionDialect) -> Value {
        let program = compile(
            &parse_expression_strict(expression)
                .unwrap_or_else(|error| panic!("parse `{expression}` failed: {error}")),
        );
        Vm::new().execute(
            &program,
            &Context::dc(&[voltage], &[]).with_expression_dialect(dialect),
        )
    }

    /// The power operator and `pow()` follow QSPICE in every dialect: the
    /// signed power at an integer exponent, the real odd root at the
    /// reciprocal of an odd integer, and zero at any other fractional one.
    #[test]
    fn negative_base_power_follows_qspice_in_every_dialect() {
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for (expression, base, expected) in [
                ("-v(n)**2", -2.5, -6.25),
                ("v(n)**-2", -2.5, 0.16),
                ("v(n)**-3", -2.5, -0.064),
                ("pow(v(n),3)", -2.0, -8.0),
                ("v(n)^(1/3)", -8.0, -2.0),
                ("pow(v(n),1/3)", -8.0, -2.0),
                ("v(n)**(2/3)", -8.0, 0.0),
                ("v(n)**2.1", -2.5, 0.0),
                ("pow(-v(n),3.1)", 2.5, 0.0),
            ] {
                assert_eq!(
                    eval(expression, base, dialect),
                    expected,
                    "{expression} at v(n) = {base} ({dialect:?})"
                );
            }
        }
    }

    #[test]
    fn ngspice_min_max_accept_one_or_many_arguments() {
        assert_eq!(eval("max(4)", 0.0, ExpressionDialect::Ngspice), 4.0);
        assert_eq!(
            eval("max(-3, 8, 2, 7)", 0.0, ExpressionDialect::Ngspice),
            8.0
        );
        assert_eq!(
            eval("min(-3, 8, 2, 7)", 0.0, ExpressionDialect::Ngspice),
            -3.0
        );
    }

    #[test]
    fn xyce_normalizes_only_the_completed_expression_boundary() {
        assert_eq!(eval("exp(1000)", 0.0, ExpressionDialect::Xyce), 1.0e50);
        assert_eq!(eval("-exp(1000)", 0.0, ExpressionDialect::Xyce), -1.0e50);
        let nan_boundary = eval("0*exp(1000)", 0.0, ExpressionDialect::Xyce);
        assert_eq!(
            nan_boundary.abs(),
            1.0e50,
            "clamping exp(1000) before multiplication would incorrectly produce zero"
        );
        assert_eq!(
            eval("-(0*exp(1000))", 0.0, ExpressionDialect::Xyce),
            -nan_boundary
        );

        assert!(eval("exp(1000)", 0.0, ExpressionDialect::Ngspice).is_infinite());
        assert!(eval("0*exp(1000)", 0.0, ExpressionDialect::Ngspice).is_nan());
    }

    #[test]
    fn sdt_uses_committed_trapezoidal_history_without_trial_accumulation() {
        let program = compile(&parse_expression_strict("sdt(v(in))").expect("SDT parses"));
        assert_eq!(program.sdt_count, 1);
        let mut vm = Vm::new();

        assert_eq!(
            vm.execute(&program, &Context::transient(&[2.0], &[], 0.0)),
            0.0
        );
        vm.accept_transient_step(0.0);

        assert_eq!(
            vm.execute(&program, &Context::transient(&[4.0], &[], 1.0)),
            3.0
        );
        assert_eq!(
            vm.execute(&program, &Context::transient(&[6.0], &[], 1.0)),
            4.0,
            "a repeated Newton trial must replace, not accumulate, candidate state"
        );
        assert_eq!(
            vm.execute(&program, &Context::transient(&[4.0], &[], 0.5)),
            1.5,
            "a rejected larger trial must not alter committed history"
        );
    }

    /// Which evaluator gets SPICE's guarded logarithm and which gets IEEE.
    ///
    /// The guard exists for `ln(0)`: the boundary of the domain, approached
    /// from inside it, where a large finite stand-in costs nothing and a `-inf`
    /// would poison everything downstream. Applying the same clamp to a
    /// strictly negative argument is a different thing entirely — the function
    /// is not defined there at all — and an evaluator that does it hands back
    /// a fabricated value and, worse, a `1/1e-38` slope.
    ///
    /// So the policy is per-evaluator, and the default stays guarded: a
    /// `.param`, a `.measure` or an output expression is evaluated once,
    /// outside any Newton loop, and has no iterate to reject. Only a circuit
    /// equation — a `B` source's own expression — asks for IEEE, because that
    /// is the one an overshooting iterate can carry outside the domain and the
    /// one a rejection can fix.
    #[test]
    fn a_logarithm_is_guarded_by_default_and_ieee_for_a_circuit_equation() {
        let guarded_natural = LOGARITHM_MIN_ARGUMENT.ln();
        let guarded_base10 = LOGARITHM_MIN_ARGUMENT.log10();
        let outside = [-4.9];
        let boundary = [0.0];
        for (expression, expected) in [
            ("ln(V(a))", guarded_natural),
            // ngspice's `log` is the natural logarithm.
            ("log(V(a))", guarded_natural),
            ("log10(V(a))", guarded_base10),
        ] {
            let program =
                compile(&parse_expression_strict(expression).expect("logarithm expression parses"));

            let guarded = Vm::new().execute(&program, &Context::dc(&outside, &[]));
            assert!(
                (guarded - expected).abs() < 1.0e-12,
                "{expression}: the default evaluator keeps SPICE's guarded logarithm, \
                 got {guarded} instead of {expected}"
            );

            let ieee =
                Vm::new().execute(&program, &Context::dc(&outside, &[]).with_ieee_logarithm());
            assert!(
                ieee.is_nan(),
                "{expression}: a circuit equation outside the domain must be NaN, got {ieee}"
            );

            // Zero itself keeps the guard on both policies: it is the
            // removable boundary, not a point outside the domain.
            for context in [
                Context::dc(&boundary, &[]),
                Context::dc(&boundary, &[]).with_ieee_logarithm(),
            ] {
                let value = Vm::new().execute(&program, &context);
                assert!(
                    (value - expected).abs() < 1.0e-12,
                    "{expression}: the guard at zero moved: {value}"
                );
            }
        }
    }

    #[test]
    fn distinct_sdt_occurrences_have_independent_state_slots() {
        let program = compile(&parse_expression_strict("sdt(1)+sdt(2)").expect("SDTs parse"));
        assert_eq!(program.sdt_count, 2);
        let mut vm = Vm::new();

        assert_eq!(
            vm.execute(&program, &Context::transient(&[], &[], 0.0)),
            0.0
        );
        vm.accept_transient_step(0.0);
        assert_eq!(
            vm.execute(&program, &Context::transient(&[], &[], 1.0)),
            3.0
        );
    }
}
