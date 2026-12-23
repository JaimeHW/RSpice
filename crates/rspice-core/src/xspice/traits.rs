//! XSPICE Code Model Traits
//!
//! Defines the core interfaces for XSPICE code models.
//! All built-in and external code models implement these traits.

use crate::{Complex64, Value};
use std::fmt;

//=============================================================================
// Error Types
//=============================================================================

/// Result type for code model operations
pub type CmResult<T> = Result<T, CmError>;

/// Error type for code model operations
#[derive(Debug, Clone)]
pub enum CmError {
    /// Invalid parameter value
    InvalidParameter { name: String, message: String },
    /// A finite numeric value violates a hard parameter bound. Evaluation,
    /// arithmetic, type and shape failures must use their other error variants.
    ParameterDomain { name: String, message: String },
    /// Port type mismatch
    PortTypeMismatch {
        port: String,
        expected: PortType,
        actual: PortType,
    },
    /// Port count mismatch
    PortCountMismatch { expected: usize, actual: usize },
    /// Missing required parameter
    MissingParameter(String),
    /// Invalid port connection
    InvalidPortConnection(String),
    /// Model evaluation error
    EvaluationError(String),
    /// Convergence failure in model
    ConvergenceFailure(String),
    /// Internal model error
    Internal(String),
}

impl fmt::Display for CmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CmError::InvalidParameter { name, message }
            | CmError::ParameterDomain { name, message } => {
                write!(f, "Invalid parameter '{}': {}", name, message)
            }
            CmError::PortTypeMismatch {
                port,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "Port '{}' type mismatch: expected {:?}, got {:?}",
                    port, expected, actual
                )
            }
            CmError::PortCountMismatch { expected, actual } => {
                write!(
                    f,
                    "Port count mismatch: expected {}, got {}",
                    expected, actual
                )
            }
            CmError::MissingParameter(name) => {
                write!(f, "Missing required parameter: {}", name)
            }
            CmError::InvalidPortConnection(msg) => {
                write!(f, "Invalid port connection: {}", msg)
            }
            CmError::EvaluationError(msg) => {
                write!(f, "Model evaluation error: {}", msg)
            }
            CmError::ConvergenceFailure(msg) => {
                write!(f, "Convergence failure: {}", msg)
            }
            CmError::Internal(msg) => {
                write!(f, "Internal error: {}", msg)
            }
        }
    }
}

impl std::error::Error for CmError {}

//=============================================================================
// Port Types
//=============================================================================

/// Port connection type for XSPICE code models
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum PortType {
    /// Single-ended analog voltage (v)
    Voltage,
    /// Differential analog voltage pair (vd)
    DifferentialVoltage,
    /// Single-ended analog conductance terminal (g)
    Conductance,
    /// Differential analog conductance terminal pair (gd)
    DifferentialConductance,
    /// Single-ended hybrid/resistance terminal (h): current input, voltage output
    Hybrid,
    /// Differential hybrid/resistance terminal pair (hd)
    DifferentialHybrid,
    /// Single-ended analog current (i)
    Current,
    /// Differential analog current pair (id)
    DifferentialCurrent,
    /// Voltage source name for current sensing (vnam)
    VoltageName,
    /// Digital signal (d) - 12-state logic
    Digital,
    /// Real-valued event-driven signal (real)
    Real,
    /// Integer event-driven signal (int)
    Integer,
    /// User-defined node type
    UserDefined,
}

impl PortType {
    /// Check if this port type is analog (continuous-time)
    pub fn is_analog(&self) -> bool {
        matches!(
            self,
            PortType::Voltage
                | PortType::DifferentialVoltage
                | PortType::Conductance
                | PortType::DifferentialConductance
                | PortType::Hybrid
                | PortType::DifferentialHybrid
                | PortType::Current
                | PortType::DifferentialCurrent
        )
    }

    /// Check if this port type is event-driven
    pub fn is_event_driven(&self) -> bool {
        matches!(self, PortType::Digital | PortType::Real | PortType::Integer)
    }
}

/// Port direction
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum PortDirection {
    /// Input port (read-only)
    In,
    /// Output port (write-only)
    Out,
    /// Bidirectional port
    InOut,
}

/// How a bus's words read as numbers. A converter knows its word is a
/// binary code, straight or two's complement; most declarers do not say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WordCoding {
    /// The declarer does not say.
    #[default]
    Unstated,
    /// An unsigned binary number.
    Unsigned,
    /// A signed number in two's complement.
    TwosComplement,
}

impl WordCoding {
    /// Whether the declarer said nothing.
    pub fn is_unstated(&self) -> bool {
        *self == Self::Unstated
    }
}

/// How a code model's digital vector port reads as one word: the bus a run
/// declares over its bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigitalWord {
    /// The word's name after the instance's, as in `A1.D`.
    pub label: String,
    /// Whether element 0 is the most significant bit.
    pub msb_first: bool,
    /// How the word reads as a number, where the model knows.
    pub coding: WordCoding,
}

/// Port specification for a code model
#[derive(Debug, Clone)]
pub struct PortSpec {
    /// Port name
    pub name: String,
    /// Port direction
    pub direction: PortDirection,
    /// Default port type (used if not explicitly specified)
    pub default_type: PortType,
    /// Allowed port types
    pub allowed_types: Vec<PortType>,
    /// Whether this is a vector port (multiple connections)
    pub is_vector: bool,
    /// Null connection allowed (port can be unconnected)
    pub null_allowed: bool,
    /// Minimum vector connection length, when this is a vector port
    pub vector_min_len: Option<usize>,
    /// Maximum vector connection length, when this is a vector port
    pub vector_max_len: Option<usize>,
    /// Description for documentation
    pub description: String,
}

impl PortSpec {
    /// Create a simple input port
    pub fn input(name: impl Into<String>, port_type: PortType) -> Self {
        Self {
            name: name.into(),
            direction: PortDirection::In,
            default_type: port_type,
            allowed_types: vec![port_type],
            is_vector: false,
            null_allowed: false,
            vector_min_len: None,
            vector_max_len: None,
            description: String::new(),
        }
    }

    /// Create a simple output port
    pub fn output(name: impl Into<String>, port_type: PortType) -> Self {
        Self {
            name: name.into(),
            direction: PortDirection::Out,
            default_type: port_type,
            allowed_types: vec![port_type],
            is_vector: false,
            null_allowed: false,
            vector_min_len: None,
            vector_max_len: None,
            description: String::new(),
        }
    }

    /// Create a vector input port
    pub fn vector_input(name: impl Into<String>, port_type: PortType) -> Self {
        Self {
            name: name.into(),
            direction: PortDirection::In,
            default_type: port_type,
            allowed_types: vec![port_type],
            is_vector: true,
            null_allowed: false,
            vector_min_len: None,
            vector_max_len: None,
            description: String::new(),
        }
    }

    /// Create a vector output port  
    pub fn vector_output(name: impl Into<String>, port_type: PortType) -> Self {
        Self {
            name: name.into(),
            direction: PortDirection::Out,
            default_type: port_type,
            allowed_types: vec![port_type],
            is_vector: true,
            null_allowed: false,
            vector_min_len: None,
            vector_max_len: None,
            description: String::new(),
        }
    }

    /// Mark port as allowing null connections
    pub fn nullable(mut self) -> Self {
        self.null_allowed = true;
        self
    }

    /// Add description
    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into();
        self
    }

    /// Require at least this many elements when the port is connected as a vector
    pub fn with_vector_min_len(mut self, min_len: usize) -> Self {
        self.vector_min_len = Some(min_len);
        self
    }

    /// Require at most this many elements when the port is connected as a vector
    pub fn with_vector_max_len(mut self, max_len: usize) -> Self {
        self.vector_max_len = Some(max_len);
        self
    }

    /// Require a bounded vector length range when the port is connected as a vector
    pub fn with_vector_len_range(mut self, min_len: usize, max_len: usize) -> Self {
        self.vector_min_len = Some(min_len);
        self.vector_max_len = Some(max_len);
        self
    }
}

//=============================================================================
// Parameter Types
//=============================================================================

/// Parameter value type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParamType {
    /// Real number (f64)
    Real,
    /// Integer
    Integer,
    /// Boolean
    Boolean,
    /// Complex number
    Complex,
    /// String (path, identifier, etc.)
    String,
    /// Vector of strings
    StringVector,
    /// Vector of real numbers
    RealVector,
    /// Vector of integers
    IntegerVector,
    /// Vector of complex numbers
    ComplexVector,
}

/// Parameter specification for a code model
#[derive(Debug, Clone)]
pub struct ParamSpec {
    /// Parameter name
    pub name: String,
    /// Parameter type
    pub param_type: ParamType,
    /// Default value (as f64 for numeric, stored differently for strings)
    pub default: Value,
    /// Default string value for string-typed parameters
    pub string_default: Option<String>,
    /// Default complex value for complex-typed parameters
    pub complex_default: Option<Complex64>,
    /// Default string-vector value for string-vector parameters
    pub string_vector_default: Option<Vec<String>>,
    /// Default complex-vector value for complex-vector parameters
    pub complex_vector_default: Option<Vec<Complex64>>,
    /// Default real-vector value for vector-typed parameters
    pub real_vector_default: Option<Vec<Value>>,
    /// Default integer-vector value for vector-typed parameters
    pub integer_vector_default: Option<Vec<i64>>,
    /// Minimum value (for numeric types)
    pub min: Option<Value>,
    /// Maximum value (for numeric types)
    pub max: Option<Value>,
    /// Whether values below `min` are accepted for model-level clamping.
    pub min_is_soft: bool,
    /// Whether values above `max` are accepted for model-level clamping.
    pub max_is_soft: bool,
    /// Minimum vector length (for vector types)
    pub vector_min_len: Option<usize>,
    /// Maximum vector length (for vector types)
    pub vector_max_len: Option<usize>,
    /// Whether this parameter is required
    pub required: bool,
    /// Description for documentation
    pub description: String,
}

impl ParamSpec {
    /// Create a real parameter with default
    pub fn real(name: impl Into<String>, default: Value) -> Self {
        Self {
            name: name.into(),
            param_type: ParamType::Real,
            default,
            string_default: None,
            complex_default: None,
            string_vector_default: None,
            complex_vector_default: None,
            real_vector_default: None,
            integer_vector_default: None,
            min: None,
            max: None,
            min_is_soft: false,
            max_is_soft: false,
            vector_min_len: None,
            vector_max_len: None,
            required: false,
            description: String::new(),
        }
    }

    /// Create an integer parameter with default
    pub fn integer(name: impl Into<String>, default: i64) -> Self {
        Self {
            name: name.into(),
            param_type: ParamType::Integer,
            default: default as f64,
            string_default: None,
            complex_default: None,
            string_vector_default: None,
            complex_vector_default: None,
            real_vector_default: None,
            integer_vector_default: None,
            min: None,
            max: None,
            min_is_soft: false,
            max_is_soft: false,
            vector_min_len: None,
            vector_max_len: None,
            required: false,
            description: String::new(),
        }
    }

    /// Create a boolean parameter with default
    pub fn boolean(name: impl Into<String>, default: bool) -> Self {
        Self {
            name: name.into(),
            param_type: ParamType::Boolean,
            default: if default { 1.0 } else { 0.0 },
            string_default: None,
            complex_default: None,
            string_vector_default: None,
            complex_vector_default: None,
            real_vector_default: None,
            integer_vector_default: None,
            min: None,
            max: None,
            min_is_soft: false,
            max_is_soft: false,
            vector_min_len: None,
            vector_max_len: None,
            required: false,
            description: String::new(),
        }
    }

    /// Create a string parameter with default
    pub fn string(name: impl Into<String>, default: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            param_type: ParamType::String,
            default: 0.0,
            string_default: Some(default.into()),
            complex_default: None,
            string_vector_default: None,
            complex_vector_default: None,
            real_vector_default: None,
            integer_vector_default: None,
            min: None,
            max: None,
            min_is_soft: false,
            max_is_soft: false,
            vector_min_len: None,
            vector_max_len: None,
            required: false,
            description: String::new(),
        }
    }

    /// Create a complex parameter with default
    pub fn complex(name: impl Into<String>, default: Complex64) -> Self {
        Self {
            name: name.into(),
            param_type: ParamType::Complex,
            default: 0.0,
            string_default: None,
            complex_default: Some(default),
            string_vector_default: None,
            complex_vector_default: None,
            real_vector_default: None,
            integer_vector_default: None,
            min: None,
            max: None,
            min_is_soft: false,
            max_is_soft: false,
            vector_min_len: None,
            vector_max_len: None,
            required: false,
            description: String::new(),
        }
    }

    /// Create a real-vector parameter with default
    pub fn real_vector(name: impl Into<String>, default: Vec<Value>) -> Self {
        Self {
            name: name.into(),
            param_type: ParamType::RealVector,
            default: 0.0,
            string_default: None,
            complex_default: None,
            string_vector_default: None,
            complex_vector_default: None,
            real_vector_default: Some(default),
            integer_vector_default: None,
            min: None,
            max: None,
            min_is_soft: false,
            max_is_soft: false,
            vector_min_len: None,
            vector_max_len: None,
            required: false,
            description: String::new(),
        }
    }

    /// Create an integer-vector parameter with default
    pub fn integer_vector(name: impl Into<String>, default: Vec<i64>) -> Self {
        Self {
            name: name.into(),
            param_type: ParamType::IntegerVector,
            default: 0.0,
            string_default: None,
            complex_default: None,
            string_vector_default: None,
            complex_vector_default: None,
            real_vector_default: None,
            integer_vector_default: Some(default),
            min: None,
            max: None,
            min_is_soft: false,
            max_is_soft: false,
            vector_min_len: None,
            vector_max_len: None,
            required: false,
            description: String::new(),
        }
    }

    /// Create a string-vector parameter with default
    pub fn string_vector(name: impl Into<String>, default: Vec<String>) -> Self {
        Self {
            name: name.into(),
            param_type: ParamType::StringVector,
            default: 0.0,
            string_default: None,
            complex_default: None,
            string_vector_default: Some(default),
            complex_vector_default: None,
            real_vector_default: None,
            integer_vector_default: None,
            min: None,
            max: None,
            min_is_soft: false,
            max_is_soft: false,
            vector_min_len: None,
            vector_max_len: None,
            required: false,
            description: String::new(),
        }
    }

    /// Create a complex-vector parameter with default
    pub fn complex_vector(name: impl Into<String>, default: Vec<Complex64>) -> Self {
        Self {
            name: name.into(),
            param_type: ParamType::ComplexVector,
            default: 0.0,
            string_default: None,
            complex_default: None,
            string_vector_default: None,
            complex_vector_default: Some(default),
            real_vector_default: None,
            integer_vector_default: None,
            min: None,
            max: None,
            min_is_soft: false,
            max_is_soft: false,
            vector_min_len: None,
            vector_max_len: None,
            required: false,
            description: String::new(),
        }
    }

    /// Set minimum value
    pub fn with_min(mut self, min: Value) -> Self {
        self.min = Some(min);
        self.min_is_soft = false;
        self
    }

    /// Set value range
    pub fn with_range(mut self, min: Value, max: Value) -> Self {
        self.min = Some(min);
        self.max = Some(max);
        self.min_is_soft = false;
        self.max_is_soft = false;
        self
    }

    /// Set minimum vector length
    pub fn with_vector_min_len(mut self, min_len: usize) -> Self {
        self.vector_min_len = Some(min_len);
        self
    }

    /// Set maximum vector length
    pub fn with_vector_max_len(mut self, max_len: usize) -> Self {
        self.vector_max_len = Some(max_len);
        self
    }

    /// Set vector length range
    pub fn with_vector_len_range(mut self, min_len: usize, max_len: usize) -> Self {
        self.vector_min_len = Some(min_len);
        self.vector_max_len = Some(max_len);
        self
    }

    /// Mark as required
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    /// Add description
    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into();
        self
    }
}

//=============================================================================
// Code Model Trait
//=============================================================================

/// Real rational transfer coefficients in ascending powers of `s` (rad/s).
/// The transfer is `gain * numerator(s) / denominator(s)`. The realization
/// retains every denominator state, including modes canceled by the numerator.
#[derive(Debug, Clone)]
pub struct XspiceRationalTransfer {
    pub numerator: Vec<Value>,
    pub denominator: Vec<Value>,
    pub gain: Value,
}

/// A model's complete small-signal descriptor contract at the accepted bias.
#[derive(Debug, Clone)]
pub enum XspiceSmallSignalDescriptor {
    /// The ordinary AC stamp is exactly `G + j*omega*C` at every frequency,
    /// including zero, and contains every model state as an existing MNA row.
    AffineAc,
    /// One scalar transfer, with no additional contributions or private modes.
    /// Its input and output may each be a voltage or current port.
    Rational {
        input_port: &'static str,
        output_port: &'static str,
        coefficients: std::sync::Arc<XspiceRationalTransfer>,
    },
    /// A complete finite-state descriptor is not available for this model.
    Unsupported(&'static str),
}

/// Whether a code-model instance can be safely resumed from a transient
/// checkpoint without serializing additional model-owned state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XspiceCheckpointSupport {
    /// The model has no hidden mutable state beyond parameters and the
    /// accepted MNA solution, so rebuilding and re-evaluating it is sufficient.
    Stateless,
    /// The model's hidden mutable state is confined to `CmContext`. The
    /// instance and selected checkpoint format must also support every context
    /// field in use; this declaration alone does not enable circuit resume.
    Serializable,
    /// The model owns state that is not yet represented in checkpoint files.
    Unsupported { reason: String },
}

impl XspiceCheckpointSupport {
    /// Build an unsupported checkpoint capability with a clear reason.
    pub fn unsupported(reason: impl Into<String>) -> Self {
        Self::Unsupported {
            reason: reason.into(),
        }
    }

    /// Whether checkpoint resume can proceed for this capability.
    pub fn is_supported(&self) -> bool {
        matches!(self, Self::Stateless | Self::Serializable)
    }
}

/// The accepted state of a code model that event shooting carries from one
/// period to the next, read at an accepted point.
///
/// The words are the model's discrete state: levels, counts and flags, held
/// fixed by the shooting's inner iteration and compared at the period's end.
/// The reals are the accepted-state slots the period map carries as
/// coordinates. Every other slot is either rewritten from the solution at the
/// period's start ([`CodeModel::restart_event_inputs`]) or unread until an
/// event rewrites it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct XspiceEventState {
    /// Each discrete word, named, and its value.
    pub words: Vec<(&'static str, u64)>,
    /// Each real coordinate, named, its accepted-state slot, and the
    /// modulus of an angle the model keeps within one turn (`None` for any
    /// other real). The period map reads an angle's end in the chart of its
    /// start, so a turn the model wraps away is no jump in the map.
    pub reals: Vec<(&'static str, usize, Option<Value>)>,
    /// Whether an output change is pending or an output ramp is in flight
    /// here, so no period boundary may lie here.
    pub busy: bool,
}

/// A source a code model event shooting carries drives an output from, and
/// how it moved over one accepted step, as the period map's recurrence reads
/// it: `source_end` as a function of `source_start`, the step's two ends, the
/// instant its output's edge was dated from, and its inputs at the step's two
/// ends.
#[derive(Debug, Clone, PartialEq)]
pub struct XspiceEventSource {
    /// Each output port whose current the source sets, and how that current
    /// moves with the source at the step's end; zero where the current reads
    /// it through an input's partial instead.
    pub drives: Vec<(&'static str, Value)>,
    /// The accepted-state slot that holds the source.
    pub slot: usize,
    /// `∂source_end/∂source_start`.
    pub carried: Value,
    /// `∂source_end/∂` the length of each interval the source moved over in
    /// the step: from its start or the output's edge to the edge or its end.
    /// A rate may be infinite where the source jumps at an interval's end;
    /// an interval whose length cannot move reads none of it.
    pub intervals: Vec<(XspiceEventTime, XspiceEventTime, Value)>,
    /// The instant the output's edge in the step was dated from; the edge
    /// lies the output's delay after it.
    pub dated: Option<Value>,
    /// Each input port, and `∂source_end/∂` its value at the step's start
    /// and at its end.
    pub inputs: Vec<(&'static str, Value, Value)>,
}

/// A time an [`XspiceEventSource`] moves with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XspiceEventTime {
    /// The step's start.
    Start,
    /// The output's edge inside the step.
    Edge,
    /// The step's end.
    End,
}

/// An input level whose crossing changes what a code model decides from its
/// accepted state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct XspiceInputThreshold {
    /// The input port.
    pub port: &'static str,
    /// The level the input crosses.
    pub level: Value,
    /// Whether the input changes the model rising through the level, falling
    /// through it, or either way (`None`).
    pub rising: Option<bool>,
}

/// Whether a code model can take part in the periodic steady-state analyses:
/// shooting, harmonic balance and the small-signal and noise analyses on
/// their orbits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XspicePeriodicSupport {
    /// Every analog output and its partials are a function of the model's
    /// present analog inputs alone. No state, integer state, event,
    /// breakpoint, time, timestep or analysis type enters them, and an
    /// evaluation queues no explicit matrix stamp. Harmonic balance samples
    /// such a model at its collocation points, and shooting carries it across
    /// a period with nothing to capture.
    Memoryless,
    /// The model keeps state a period map does not carry; the text says what.
    Unsupported(&'static str),
}

/// A string parameter that names an input read by the XSPICE data-file loader.
/// Defaults come from the model's [`ParamSpec`], after instance overrides.
#[derive(Debug, Clone, Copy)]
pub struct InputDataFileParameter {
    /// Parameter name, matched without regard to ASCII case.
    pub name: &'static str,
    /// Whether the reader trims surrounding whitespace from the filename.
    pub trim: bool,
    /// Whether an empty or whitespace-only override selects the schema default.
    pub empty_uses_default: bool,
}

/// A device-noise current a code model drives between the terminals of one
/// of its ports, white with a flicker corner: `white · (1 + corner / f)`.
/// With a `spectrum` the density is `white · s(f)² · (1 + corner / f)`, `s`
/// that expression of the frequency and the operating-point node voltages.
#[derive(Debug, Clone)]
pub struct PortNoiseCurrent {
    /// The mechanism's name in noise contributions.
    pub mechanism: &'static str,
    pub port: &'static str,
    /// White current density (A²/Hz), or the scale of `spectrum`.
    pub white: Value,
    /// Flicker corner (Hz).
    pub corner: Value,
    #[doc(hidden)]
    pub spectrum: Option<crate::expr::CompiledExpr>,
}

/// One element of a converter's output that drives its level for x.
#[derive(Debug, Clone, Copy, PartialEq)]
#[doc(hidden)]
pub struct UnknownOutput {
    pub element: usize,
    /// The level it drives (V).
    pub level: Value,
    /// Whether the digital input has been x since time zero.
    pub from_start: bool,
}

/// The main trait for XSPICE code models
///
/// All code models (built-in and external) implement this trait.
/// The trait provides introspection for ports and parameters,
/// and the `evaluate` method is called during simulation.
pub trait CodeModel: Send + Sync {
    /// Get the model name (e.g., "d_source", "gain")
    fn name(&self) -> &str;

    /// Get the model description
    fn description(&self) -> &str {
        ""
    }

    /// Get port specifications
    fn ports(&self) -> &[PortSpec];

    /// Get parameter specifications
    fn parameters(&self) -> &[ParamSpec];

    /// Data-file inputs owned by this model, excluding output files and external
    /// process/library parameters. Hosts use these declarations to reserve input
    /// paths before publishing results, without initializing or running a model.
    fn input_data_file_parameters(&self) -> &[InputDataFileParameter] {
        &[]
    }

    /// Whether transient evaluation may be skipped when event-driven inputs
    /// have the same accepted event/value signature as the previous call.
    ///
    /// Pure combinational event models can opt in. Stateful devices, sources,
    /// oscillators, memories, and analog/hybrid models should keep the default.
    fn can_skip_unchanged_event_inputs(&self) -> bool {
        false
    }

    /// Whether a [`super::EvaluationPhase::RollbackableProbe`] evaluation of
    /// this model writes nothing but its analog output values and partials
    /// and its deferred matrix stamps, which every evaluation starts empty and
    /// the circuit drains into its matrix as soon as the evaluation returns.
    ///
    /// Such a probe changes no state, integer state, event, breakpoint,
    /// history, transition or resource, and reads no output value the model
    /// wrote earlier. Nothing it leaves behind outlives the next evaluation,
    /// which overwrites every output the probe set, so the engine may run the
    /// probe on the live instance instead of on a copy it then discards.
    ///
    /// The default is false. A model whose probe does anything else -- an
    /// event it schedules, a state it advances, a previous output it reads --
    /// must keep it.
    fn probe_writes_only_outputs(&self) -> bool {
        false
    }

    /// Whether this model limits how fast an analog output may change: within
    /// a step the output reaches at most `rate * step` from its accepted
    /// value, and beyond that it is held and does not depend on its input. The
    /// same holds at a range the model sets for that output, since an output
    /// resting there has a window with the range on one side and its rate on
    /// the other.
    ///
    /// A smaller step narrows the window in which such an output has a slope,
    /// so a solve that steps over the window cannot be helped by cutting the
    /// step. A model that declares this passes each limited output through
    /// [`CmContext::rate_limited_tangent`], and the engine keeps for it what
    /// that rule needs to know of the previous Newton iterate.
    fn limits_output_rate(&self) -> bool {
        false
    }

    /// The instant strictly inside the step from the last accepted point to
    /// the candidate this model was last probed at where its next accepted
    /// evaluation would first act, when that lies far enough before the
    /// candidate for the model to care: the stepper rejects the candidate and
    /// lands there. Only a model whose probe writes only its outputs
    /// ([`Self::probe_writes_only_outputs`]) is asked, because only its probe
    /// leaves the candidate's inputs in the context.
    ///
    /// The default is none.
    fn candidate_event_time(&self, _ctx: &super::CmContext) -> Option<Value> {
        None
    }

    /// Whether this code model needs global conservative Newton damping.
    ///
    /// Most XSPICE models are behavioral sources with explicit operating-point
    /// linearization. Treating them like compact semiconductor devices can
    /// prevent ideal source branch equations from taking their exact Newton
    /// step. Models that implement stiff physical device equations can opt in.
    fn requires_conservative_newton_damping(&self) -> bool {
        false
    }

    /// Whether this model's transient MNA contribution is affine in the
    /// current solution and has no hidden time-step state.
    ///
    /// Circuits containing only these XSPICE models and otherwise-linear
    /// devices can use the direct transient linear solve path. Models with
    /// breakpoints, memory, dynamic transfer functions, or operating-point
    /// regions that can switch during a Newton step must keep the default.
    fn has_memoryless_linear_transient_stamp(&self) -> bool {
        false
    }

    /// Complete continuous-time small-signal equations for natural-pole studies.
    /// Frequency samples cannot establish the number of private dynamic states.
    /// Models must explicitly declare their descriptor; the default only admits
    /// models that already guarantee a memoryless linear stamp, and models
    /// with no port that can drive an analog node. Small-signal analyses hold
    /// the event state, so such a model stamps nothing analog at all.
    fn small_signal_descriptor(
        &self,
        _ctx: &super::CmContext,
    ) -> CmResult<XspiceSmallSignalDescriptor> {
        // A conductance or hybrid terminal answers its input with a current
        // or a voltage, so it drives the node whatever its declared direction.
        let drives = |direction: PortDirection, port_type: &PortType| {
            matches!(
                port_type,
                PortType::Conductance
                    | PortType::DifferentialConductance
                    | PortType::Hybrid
                    | PortType::DifferentialHybrid
            ) || (direction != PortDirection::In && port_type.is_analog())
        };
        let drives_analog = self.ports().iter().any(|port| {
            std::iter::once(&port.default_type)
                .chain(&port.allowed_types)
                .any(|port_type| drives(port.direction, port_type))
        });
        let affine = self.has_memoryless_linear_transient_stamp() || !drives_analog;
        Ok(if affine {
            XspiceSmallSignalDescriptor::AffineAc
        } else {
            XspiceSmallSignalDescriptor::Unsupported(
                "model has not declared complete dynamic-state descriptor equations",
            )
        })
    }

    /// Whether this model can participate in transient checkpoint resume.
    ///
    /// Stateful models, event-driven models, file/table models, and external
    /// runtime models must stay unsupported until their owned state is added to
    /// the checkpoint format. Models that already declare a memoryless linear
    /// transient stamp are safe by construction once the instance-level guards
    /// have ruled out event nodes and runtime context state.
    fn checkpoint_support(&self, _ctx: &super::CmContext) -> XspiceCheckpointSupport {
        if self.has_memoryless_linear_transient_stamp() {
            return XspiceCheckpointSupport::Stateless;
        }
        XspiceCheckpointSupport::unsupported(
            "model has not declared checkpoint-safe stateless behavior",
        )
    }

    /// Whether this model can take part in the periodic steady-state
    /// analyses. A model declares [`XspicePeriodicSupport::Memoryless`] only
    /// when its evaluation is the pure function of its analog inputs that
    /// variant describes; the default is a model whose accepted-step or event
    /// state no period map carries.
    fn periodic_support(&self, _ctx: &super::CmContext) -> XspicePeriodicSupport {
        XspicePeriodicSupport::Unsupported(
            "the code model keeps accepted-step or event state no period map carries",
        )
    }

    /// Whether the partials this model gives ([`Self::output_input_partials`]
    /// and the current outputs' self-conductances) are the exact derivatives
    /// of the outputs [`Self::evaluate`] gives at the same inputs, rather than
    /// a linearization that only steers Newton. Event shooting differentiates
    /// its period map through them (its variational recurrence) for a
    /// memoryless model that answers yes, and by finite differences of whole
    /// periods for any other.
    fn partials_are_exact(&self) -> bool {
        false
    }

    /// The state event shooting carries for a model whose
    /// [`Self::periodic_support`] is unsupported, read from the accepted state
    /// in `ctx`; `None` where event shooting carries none of it, and the model
    /// is refused there as everywhere else.
    fn event_state(&self, _ctx: &super::CmContext) -> Option<XspiceEventState> {
        None
    }

    /// Bring the accepted state's record of the inputs into line with the
    /// inputs `ctx` now holds, which are the node voltages of a period's
    /// starting solution: a model that compares each input with its value at
    /// the last accepted point compares it with the solution the period
    /// starts from.
    fn restart_event_inputs(&self, _ctx: &mut super::CmContext) {}

    /// The input levels whose crossing would change what a model
    /// [`Self::event_state`] carries decides from the accepted state in
    /// `ctx`. An event-shooting traversal cuts its step where an input
    /// crosses one, as it does where an ideal switch's control crosses its
    /// threshold, so the change is dated where it happens and the period map
    /// moves it with the state.
    fn event_thresholds(&self, _ctx: &super::CmContext) -> Vec<XspiceInputThreshold> {
        Vec::new()
    }

    /// The sources a model [`Self::event_state`] carries drives its outputs
    /// from, over the accepted step from `start` to `end`, each the accepted
    /// state at one of the step's ends, `times` apart.
    fn event_sources(
        &self,
        _start: &[Value],
        _end: &[Value],
        _times: (Value, Value),
    ) -> Vec<XspiceEventSource> {
        Vec::new()
    }

    /// Where the accepted point at `time`, with accepted state `state`, is a
    /// breakpoint a model [`Self::event_state`] carries asked for a fixed
    /// interval after the instant it dated its latest change from, that
    /// instant: the point moves with it.
    fn event_moves(&self, _state: &[Value], _time: Value) -> Option<Value> {
        None
    }

    /// Whether [`Self::event_sources`] and [`Self::event_moves`] state every
    /// way the outputs of a model [`Self::event_state`] carries move with the
    /// period map's coordinates and with the instants its inputs cross at,
    /// so that the period map's recurrence can carry it.
    fn event_sources_are_complete(&self) -> bool {
        false
    }

    /// The thermal-noise conductances of a converter's finite-resistance
    /// outputs at its present state, as `(output element, conductance)`.
    ///
    /// A converter that drives its output through a physical resistance is a
    /// physical driver, and that resistance is noisy at the circuit
    /// temperature like any other: noise analyses add `4kT·G` across each
    /// listed element. An element in high impedance drives nothing and is not
    /// listed. The default is a model with no such output.
    fn converter_noise_conductances(&self, _ctx: &super::CmContext) -> Vec<(usize, Value)> {
        Vec::new()
    }

    /// The elements of a digital-to-analog converter's output that drive the
    /// level for x at its present state. An element in high impedance is
    /// released, not unknown, and is not listed. The default is a model with
    /// no such output.
    #[doc(hidden)]
    fn unknown_outputs(&self, _ctx: &super::CmContext) -> Vec<UnknownOutput> {
        Vec::new()
    }

    /// How the digital vector port `port` reads as one word, or `None` for a
    /// port that is not one. The default reads every such port as a word
    /// named for the port, its element 0 the least significant bit, with no
    /// stated coding.
    fn digital_word(&self, _ctx: &super::CmContext, port: &str) -> Option<DigitalWord> {
        Some(DigitalWord {
            label: port.to_owned(),
            msb_first: false,
            coding: WordCoding::Unstated,
        })
    }

    /// The model's operating-point entry: its family and the quantities a
    /// bias shows, in display order. `current_output` says whether an output
    /// port is connected as a current. The default is a model with none.
    fn op_report(
        &self,
        _ctx: &super::CmContext,
        _current_output: &dyn Fn(&str) -> bool,
    ) -> Option<(
        crate::op_label::OpLabel,
        Vec<(crate::op_label::OpLabel, Value)>,
    )> {
        None
    }

    /// The model's device noise at its present state: currents between the
    /// terminals of its ports. The default is a model without device noise.
    fn port_noise_currents(&self, _ctx: &super::CmContext) -> Vec<PortNoiseCurrent> {
        Vec::new()
    }

    /// The expressions the model evaluates against node voltages by name,
    /// such as a noise density written as one. A node one of them reads is
    /// read as a voltage, so it is an analog node whatever else connects it.
    /// The default is a model without such expressions.
    #[doc(hidden)]
    fn expressions(&self) -> Vec<&crate::expr::CompiledExpr> {
        Vec::new()
    }

    /// Whether the real output `port` is a receiving converter's sample of
    /// its node, which drives the HDL net it meets only while none of the
    /// net's own drivers has produced a value. The circuit tells the model
    /// which holds through [`super::CmContext::other_digital_drivers`] on
    /// `port`: high impedance while the net's drivers have not driven, and a
    /// strong one once they have. The default is an ordinary driver.
    fn receives_real_output(&self, _port: &str) -> bool {
        false
    }

    /// Effective static input thresholds after instance parameter resolution.
    /// A mixed circuit uses these observations to localize analog crossings
    /// before publishing this model's event outputs. An empty list declares
    /// no static threshold surfaces; it does not infer them from model names.
    fn analog_input_thresholds(
        &self,
        _ctx: &super::CmContext,
    ) -> CmResult<Vec<super::AnalogInputThreshold>> {
        Ok(Vec::new())
    }

    /// The quantity a declared input threshold compares, from the input's
    /// connected value `input`.
    ///
    /// The default is the input itself. A converter whose threshold follows a
    /// supply net instead declares a threshold of zero on the crossing
    /// function `input − ratio·V(supply)`, so that a crossing the supply's
    /// movement causes is localized exactly as an input's own is.
    fn analog_threshold_input(
        &self,
        _ctx: &super::CmContext,
        _port: &str,
        _element: usize,
        input: Value,
    ) -> Value {
        input
    }

    /// The quantity the `threshold`-th declared input threshold on
    /// `port[element]` compares, counting that element's declarations from
    /// zero in the order [`Self::analog_input_thresholds`] lists them.
    ///
    /// One crossing function per element cannot carry a band whose two edges
    /// both follow a supply net: `input − low·V(supply)` and
    /// `input − high·V(supply)` cross zero at different instants. Such a
    /// converter declares each edge as its own zero threshold on the same
    /// element and returns that edge's crossing function here. The default is
    /// [`Self::analog_threshold_input`] for every declaration.
    fn analog_threshold_input_at(
        &self,
        ctx: &super::CmContext,
        port: &str,
        element: usize,
        _threshold: usize,
        input: Value,
    ) -> Value {
        self.analog_threshold_input(ctx, port, element, input)
    }

    /// Whether this model decides its declared thresholds by a crossing the
    /// coupled run's root located on them, where one is handed to it
    /// (`CmContext::located_crossing`), which dates the event it causes at
    /// the crossing rather than at the landing. A model that does not is
    /// decided by its sample alone.
    fn decides_by_located_crossing(&self) -> bool {
        false
    }

    /// Initialize instance state
    ///
    /// Called once when the instance is created.
    /// Can be used to allocate internal state, validate parameters, etc.
    fn init(&self, ctx: &mut super::CmContext) -> CmResult<()>;

    /// Whether the converged operating-point state is also this model's
    /// initial transient history. Other models keep the history set by init.
    fn starts_from_operating_point(&self) -> bool {
        false
    }

    /// Evaluate the model
    ///
    /// Called during simulation to compute outputs from inputs.
    /// May also modify internal state for stateful models.
    fn evaluate(&self, ctx: &mut super::CmContext) -> CmResult<()>;

    /// Get AC gain (for small-signal analysis)
    ///
    /// Returns the linearized transfer function for each output.
    /// Default implementation returns unity gain.
    fn ac_gain(&self, _ctx: &super::CmContext) -> Vec<Value> {
        vec![
            1.0;
            self.ports()
                .iter()
                .filter(|p| p.direction == PortDirection::Out)
                .count()
        ]
    }

    /// Whether a voltage output should be excluded from generic node-voltage
    /// LTE control during transient analysis.
    ///
    /// Explicit step-history code models can intentionally return accepted
    /// sample values rather than continuous-time state. Their output branch
    /// equation is still enforced by Newton residual stamping, but generic
    /// voltage extrapolation treats the sample history as physical curvature
    /// and can drive timesteps to zero.
    fn excludes_output_from_transient_voltage_lte(&self, _output_port: &str) -> bool {
        false
    }

    /// An open ideal voltage output keeps its branch unknown, but its
    /// equation fixes the current to zero and leaves the node unconstrained.
    fn voltage_output_released(&self, _ctx: &super::CmContext, _output_port: &str) -> bool {
        false
    }

    /// Linearized control partials for a voltage output branch equation.
    ///
    /// Each tuple is `(input_port_name, d(output)/d(input_port))`. The circuit
    /// stamper uses these to form `v(out) - f(inputs) = 0` instead of treating
    /// controlled voltage outputs as iteration-only independent sources.
    fn output_input_partials(
        &self,
        _ctx: &super::CmContext,
        _output_port: &str,
    ) -> Vec<(String, Value)> {
        Vec::new()
    }

    /// Linearized control partials for analog vector input ports.
    ///
    /// Each tuple is `(input_port_name, element_index, d(output)/d(input[element_index]))`.
    /// This is required for official vector-input code models such as
    /// `multi_input_pwl`, where only one vector element may be the controlling
    /// input for the current operating point.
    fn output_input_vector_partials(
        &self,
        _ctx: &super::CmContext,
        _output_port: &str,
    ) -> Vec<(String, usize, Value)> {
        Vec::new()
    }

    /// Linearized scalar-input control partials for one element of an analog
    /// vector output port.
    ///
    /// Existing scalar-output models remain compatible through the default
    /// delegation. Vector-output models that need different Jacobian rows per
    /// output element should override this method.
    fn output_vector_input_partials(
        &self,
        ctx: &super::CmContext,
        output_port: &str,
        _output_index: usize,
    ) -> Vec<(String, Value)> {
        self.output_input_partials(ctx, output_port)
    }

    /// Linearized vector-input control partials for one element of an analog
    /// vector output port.
    fn output_vector_input_vector_partials(
        &self,
        ctx: &super::CmContext,
        output_port: &str,
        _output_index: usize,
    ) -> Vec<(String, usize, Value)> {
        self.output_input_vector_partials(ctx, output_port)
    }

    /// Complex small-signal control partials for a scalar analog output.
    ///
    /// Most code models are real-valued in AC and use the default adapter from
    /// the DC/Newton partials. Frequency-domain models such as `xfer` and
    /// `s_xfer` override this to stamp phase-bearing transfer functions.
    fn output_input_ac_partials(
        &self,
        ctx: &super::CmContext,
        output_port: &str,
        _frequency: Value,
    ) -> Vec<(String, Complex64)> {
        self.output_input_partials(ctx, output_port)
            .into_iter()
            .map(|(port, partial)| (port, Complex64::new(partial, 0.0)))
            .collect()
    }

    /// Complex small-signal vector-input partials for a scalar analog output.
    fn output_input_vector_ac_partials(
        &self,
        ctx: &super::CmContext,
        output_port: &str,
        _frequency: Value,
    ) -> Vec<(String, usize, Complex64)> {
        self.output_input_vector_partials(ctx, output_port)
            .into_iter()
            .map(|(port, index, partial)| (port, index, Complex64::new(partial, 0.0)))
            .collect()
    }

    /// Complex small-signal scalar-input partials for a vector output element.
    fn output_vector_input_ac_partials(
        &self,
        ctx: &super::CmContext,
        output_port: &str,
        output_index: usize,
        _frequency: Value,
    ) -> Vec<(String, Complex64)> {
        self.output_vector_input_partials(ctx, output_port, output_index)
            .into_iter()
            .map(|(port, partial)| (port, Complex64::new(partial, 0.0)))
            .collect()
    }

    /// Complex small-signal vector-input partials for a vector output element.
    fn output_vector_input_vector_ac_partials(
        &self,
        ctx: &super::CmContext,
        output_port: &str,
        output_index: usize,
        _frequency: Value,
    ) -> Vec<(String, usize, Complex64)> {
        self.output_vector_input_vector_partials(ctx, output_port, output_index)
            .into_iter()
            .map(|(port, index, partial)| (port, index, Complex64::new(partial, 0.0)))
            .collect()
    }

    /// Absolute transient breakpoint times owned by this code model instance.
    fn transient_breakpoints(&self, _ctx: &super::CmContext) -> CmResult<Vec<Value>> {
        Ok(Vec::new())
    }
}

//=============================================================================
// Tests
//=============================================================================
