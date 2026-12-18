//! Stack-based bytecode VM for expression evaluation
//!
//! Fast execution of compiled expressions without parsing overhead.

use super::ast::{Expr, LookupTable};
use super::kernel::ExprKernelRef;
use crate::Value;
use crate::config::ExpressionDialect;
use rspice_veriloga_runtime::spice_expr::{
    self, DEFAULT_RANDOM_SEED, LogarithmDomain, SeededRandom, SpiceWaveform,
    lookup_table_interpolate_with_derivative, spice_exp_parameters, spice_waveform_parameters,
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
    /// `rand`, `random` or `white` of the argument count's operands.
    SeededRandom(super::Function, usize),

    /// Conditional: if cond != 0, keep second, else keep third
    IfElse,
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
    /// Number of independently stateful SDT occurrences in this program.
    pub sdt_count: usize,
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
    pub fn with_temperature(mut self, temperature: Value) -> Self {
        self.temperature = temperature;
        self
    }

    /// Set the active analysis frequency in hertz.
    #[doc(hidden)]
    pub fn with_frequency(mut self, frequency: Value) -> Self {
        self.frequency = frequency;
        self
    }

    /// Set the active nonlinear minimum conductance.
    pub fn with_gmin(mut self, gmin: Value) -> Self {
        self.gmin = gmin;
        self
    }

    /// Set dialect-specific expression-function semantics.
    pub fn with_expression_dialect(mut self, dialect: ExpressionDialect) -> Self {
        self.expression_dialect = dialect;
        self
    }

    /// Evaluate this expression as a circuit equation rather than as a
    /// one-shot parameter: a logarithm of a negative argument is NaN, which
    /// the consumer rejects, instead of a fabricated value on the clamp.
    #[doc(hidden)]
    pub fn with_ieee_logarithm(mut self) -> Self {
        self.logarithm_domain = LogarithmDomain::Ieee;
        self
    }

    /// How a logarithm outside its domain is evaluated in this context.
    #[doc(hidden)]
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
}

/// Only accepted history survives a restart; trial frames are reconstructed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[doc(hidden)]
pub struct AcceptedSdtState {
    pub time: Value,
    pub input: Value,
    pub integral: Value,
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
                    })
            })
            .collect()
    }

    #[doc(hidden)]
    pub fn restore_sdt_history(&mut self, history: &[AcceptedSdtState]) {
        self.stack.clear();
        self.sdt_states = history
            .iter()
            .map(|state| SdtState {
                accepted_time: state.time,
                accepted_input: state.input,
                accepted_integral: state.integral,
                trial_input: state.input,
                trial_integral: state.integral,
            })
            .collect();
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
            state.accepted_time = time;
            state.accepted_input = state.trial_input;
            state.accepted_integral = state.trial_integral;
        }
    }

    /// Execute a compiled expression
    #[inline]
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
        self.interpret(program, ctx)
    }

    /// Run `program`'s bytecode.
    fn interpret(&mut self, program: &CompiledExpr, ctx: &Context) -> Value {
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
