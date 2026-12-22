//! Failures raised while executing or constructing a model.
//!
//! Covers both bytecode execution faults and the construction-time failures
//! that must not fall back — a requested native compilation that could not be
//! satisfied surfaces here rather than quietly running the interpreter.

/// VM execution errors.
#[derive(Debug, Clone, PartialEq)]
pub enum VmError {
    StackUnderflow(&'static str),
    InvalidInstruction(&'static str),
    /// Native JIT compilation failed while native execution was required.
    NativeJit(String),
    /// The caller cancelled device construction or a wait for shared native code.
    CompilationCancelled,
    /// The run's abort hook answered while an analog loop was running: the
    /// run was stopped or its time limit expired inside one evaluation.
    Aborted,
    /// Browser secondary-WASM compilation or dispatch failed while WASM JIT
    /// execution was required.
    WasmJit(String),
    /// Invalid model or instance parameter value.
    ParameterValue(String),
    /// Structurally invalid or corrupted compiled-model artifact.
    InvalidModel(String),
    /// A model expression produced NaN or infinity at a solver boundary.
    ///
    /// This is a property of the *point* the solver handed the device, not of
    /// the model: `ln(V(p,n)+0.1)` is finite at every accepted operating point
    /// of a well-posed deck and undefined at an overshooting Newton iterate.
    /// A consumer may therefore reject the iterate and retry from a smaller
    /// step or a stepped source. Every refusal that would fail identically at
    /// every other iterate belongs in [`VmError::InvalidRuntimeOperation`].
    InvalidNumericResult(String),
    /// A runtime refusal that shares the shape of an invalid numeric result
    /// but does not depend on the values of this iterate.
    ///
    /// A compiled layout the runtime will not execute, or an index that is
    /// finite and still outside the representable range, fails the same way at
    /// every point. Retrying such a refusal spends the whole convergence
    /// ladder to report the message it already had.
    InvalidRuntimeOperation(String),
    /// Invalid simulator-to-device runtime configuration.
    InvalidRuntimeConfiguration(String),
    /// An analog system task could not be staged or delivered.
    AnalogTask(String),
    /// Runtime array index outside the declared bounds
    IndexOutOfBounds {
        index: i64,
        lower: i64,
        upper: i64,
    },
    /// A small-signal descriptor met an analog operator that has no finite
    /// rational realization at this point. The payload names the operator
    /// and, for conditional support, the reason local linearization failed.
    NonRationalOperator(&'static str),
    /// Two evaluations of one small-signal descriptor coefficient disagreed,
    /// or the linearization is not affine in `s`, so the module has no single
    /// `G + sC` realization at this operating point.
    InconsistentDescriptor(String),
    /// A noise analysis of a module whose backend could not compile part of
    /// its noise measurement. The analysis refuses rather than answer without
    /// that module's noise; every other analysis of the module runs.
    NoiseNotCompiled {
        module: String,
        /// The analog operators with state the noise sources read, when it is
        /// their power, exponent or table that could not be compiled.
        operators: Vec<String>,
    },
}

impl VmError {
    /// Build the refusal a producer has already classified.
    ///
    /// The value is known where the failure is raised and nowhere above it, so
    /// every runtime that can reach a given refusal asks the same producer —
    /// `IntegerRuntimeError::is_non_finite_operand`,
    /// `ZiFilterError::is_iterate_dependent`,
    /// `LaplaceError::is_iterate_dependent` — rather than deciding for itself.
    /// That is what keeps the interpreter, the native backend and the
    /// generated Rust answering the same question the same way.
    pub(crate) fn classified(iterate_dependent: bool, message: String) -> Self {
        if iterate_dependent {
            Self::InvalidNumericResult(message)
        } else {
            Self::InvalidRuntimeOperation(message)
        }
    }

    /// What an integer operation that has no result says on every route.
    pub(crate) fn integer_operation(error: crate::integer_runtime::IntegerRuntimeError) -> Self {
        Self::classified(
            error.is_non_finite_operand(),
            format!("Verilog-AMS integer operation failed: {error}"),
        )
    }
}

impl std::fmt::Display for VmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VmError::StackUnderflow(msg) => write!(f, "Stack underflow: {}", msg),
            VmError::InvalidInstruction(msg) => write!(f, "Invalid instruction: {}", msg),
            VmError::NativeJit(msg) => write!(f, "native JIT error: {}", msg),
            VmError::CompilationCancelled => f.write_str("model compilation cancelled"),
            VmError::Aborted => f.write_str("analog loop stopped: the run was aborted"),
            VmError::WasmJit(msg) => write!(f, "browser WASM JIT error: {msg}"),
            VmError::ParameterValue(msg) => write!(f, "parameter value error: {msg}"),
            VmError::InvalidModel(msg) => write!(f, "invalid compiled model: {msg}"),
            VmError::InvalidNumericResult(msg) => write!(f, "invalid numeric result: {msg}"),
            VmError::InvalidRuntimeOperation(msg) => {
                write!(f, "invalid runtime operation: {msg}")
            }
            VmError::InvalidRuntimeConfiguration(msg) => {
                write!(f, "invalid runtime configuration: {msg}")
            }
            VmError::AnalogTask(msg) => write!(f, "analog system-task error: {msg}"),
            VmError::IndexOutOfBounds {
                index,
                lower,
                upper,
            } => write!(
                f,
                "Array index {} outside declared bounds [{}:{}]",
                index, lower, upper
            ),
            VmError::NonRationalOperator(name) => write!(
                f,
                "analog operator {name} has no finite rational small-signal realization"
            ),
            VmError::InconsistentDescriptor(msg) => {
                write!(f, "inconsistent small-signal descriptor: {msg}")
            }
            VmError::NoiseNotCompiled { module, operators } => {
                write!(
                    f,
                    "Noise analysis cannot use module '{module}': RSpice could not compile its \
                     noise sources"
                )?;
                for (position, operator) in operators.iter().enumerate() {
                    let joint = match position {
                        0 => ", which read",
                        last if last + 1 == operators.len() => " and",
                        _ => ",",
                    };
                    write!(f, "{joint} `{operator}`")?;
                }
                f.write_str(".")
            }
        }
    }
}

impl std::error::Error for VmError {}
