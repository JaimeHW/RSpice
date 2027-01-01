//! Abstract Syntax Tree for netlist representation
//!
//! Provides a complete representation of SPICE netlist elements including:
//! - All standard circuit components (R, L, C, sources)
//! - Semiconductor devices (diodes, BJTs, MOSFETs)
//! - Controlled sources (VCVS, VCCS, CCVS, CCCS)
//! - Advanced components (switches, transmission lines, coupled inductors)
//! - Analysis commands (DC, AC, transient, parametric, noise)
use crate::config::{DampingStrategy, NonlinearContinuationMode};
use crate::numerics::integration::{TransientErrorControl, TransientLteReference};
use crate::solver::RealSolverBackend;

use crate::Value;
use crate::abort_signal::{AbortSignal, NoAbort};

use super::NetlistSourceLocation;

/// Internal instance marker for Xyce resistor lines whose value field is
/// omitted. Xyce parses those as zero and then applies a 1000 ohm default
/// during resistor setup; explicit zero-ohm resistors must not use this path.
/// Sentinel value a Xyce-dialect resistor carries when its value is omitted.
///
/// Xyce accepts `R1 a b` with no value; the parser records this marker so a
/// later stage can apply the dialect default instead of guessing whether the
/// field was absent or genuinely zero.
pub const XYCE_DEFAULT_RESISTOR_VALUE_MARKER: &str = "__RSPICE_XYCE_DEFAULT_RESISTOR_VALUE";

//======================================================================// Parametric Values
//======================================================================
/// A value that can be either resolved or a parameter expression.
///
/// Used for subcircuit instance parameters where the value may reference
/// parameters from the instance or parent scope.
///
/// # Examples
/// ```ignore
/// // Resolved numeric value
/// ParametricValue::Resolved(1000.0) // 1k ohms
///
/// // Expression to be evaluated later
/// ParametricValue::Expression("2*W".to_string()) // 2 * W parameter
/// ```
#[derive(Debug, Clone, PartialEq)]
pub enum ParametricValue {
    /// A resolved numeric value  
    Resolved(Value),
    /// An expression string to be evaluated with a parameter context
    Expression(String),
    /// A resolved string value.
    String(String),
    /// A string parameter reference to be evaluated with a parameter context.
    StringExpression(String),
    /// The elements of an array value, `[4 5 6]` or `'{4,5,6}'`, which only a
    /// Verilog-A parameter array can take.
    Array(Vec<ParametricValue>),
}

impl ParametricValue {
    /// Create from a resolved value
    pub fn from_value(v: Value) -> Self {
        ParametricValue::Resolved(v)
    }

    /// Check if this is a resolved value
    pub fn is_resolved(&self) -> bool {
        matches!(self, ParametricValue::Resolved(_))
    }

    /// Resolve this value using a parameter lookup function.
    /// Returns the resolved value or an error message.
    pub fn resolve<F>(&self, lookup: F) -> Result<Value, String>
    where
        F: Fn(&str) -> Option<Value>,
    {
        match self {
            ParametricValue::Resolved(v) => Ok(*v),
            ParametricValue::Expression(expr) => {
                // Simple parameter lookup (single identifier)
                if let Some(v) = lookup(expr) {
                    return Ok(v);
                }
                // Try parsing as a number
                if let Ok(v) = expr.parse::<f64>() {
                    return Ok(v);
                }
                Err(format!("Unable to resolve expression: {}", expr))
            }
            ParametricValue::String(value) => Err(format!(
                "Unable to resolve string value '{}' as a numeric expression",
                value
            )),
            ParametricValue::StringExpression(expr) => Err(format!(
                "Unable to resolve string expression '{}' as a numeric expression",
                expr
            )),
            ParametricValue::Array(_) => {
                Err("Unable to resolve an array value as a numeric expression".to_string())
            }
        }
    }
}

impl Default for ParametricValue {
    fn default() -> Self {
        ParametricValue::Resolved(0.0)
    }
}

impl From<Value> for ParametricValue {
    fn from(v: Value) -> Self {
        ParametricValue::Resolved(v)
    }
}

/// Parallel multiplicity attached to a current-producing source instance.
///
/// The authored flag is retained independently from the effective value so
/// hierarchy elaboration can distinguish an explicit device `M=1` from the
/// default while still composing an inherited X-line multiplier exactly once.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceMultiplicity {
    /// Resolved multiplicity. This remains `1` while `value_expr` is deferred.
    pub value: Value,
    /// Parameter expression captured in a subcircuit body and resolved in the
    /// concrete instance scope during flattening.
    pub value_expr: Option<String>,
    /// Whether the source line explicitly supplied `M=`.
    pub given: bool,
}

impl Default for SourceMultiplicity {
    fn default() -> Self {
        Self {
            value: 1.0,
            value_expr: None,
            given: false,
        }
    }
}

//======================================================================// Circuit Elements
//======================================================================
/// A circuit element (component instance)
#[derive(Debug, Clone)]
pub struct Element {
    /// Element name (e.g., "R1", "C1", "M1")
    pub name: String,
    /// Element type and parameters
    pub kind: ElementKind,
    /// Connected nodes
    pub nodes: Vec<String>,
    /// Internal construction provenance used to preserve semantic ownership
    /// across hierarchy flattening.
    pub provenance: ElementProvenance,
}

/// DC level and multiplicity before lowering a current source. The ordinary
/// SourceSpec contains effective levels for DC, AC and every waveform. When
/// a sweep replaces the authored level it must apply the multiplier again.
#[derive(Debug, Clone, Copy)]
pub struct CurrentSourceScale {
    pub authored_dc: Option<Value>,
    pub multiplier: Value,
}

impl PartialEq for CurrentSourceScale {
    fn eq(&self, other: &Self) -> bool {
        self.authored_dc.map(Value::to_bits) == other.authored_dc.map(Value::to_bits)
            && self.multiplier.to_bits() == other.multiplier.to_bits()
    }
}

impl Eq for CurrentSourceScale {}

impl Element {
    /// Whether this element's initial condition holds through every
    /// operating point in every dialect, the DC solves included, not only the
    /// transient bias: the state capacitor of a behavioral `idt()`, and the
    /// held state of a translated code model. Their integral is defined at
    /// the operating point, not an equilibrium of their input.
    pub fn holds_initial_condition(&self) -> bool {
        matches!(
            self.provenance,
            ElementProvenance::GeneratedDynamicInternalNode {
                form: SynthesizedTransferForm::Integral,
                ..
            } | ElementProvenance::TranslatedCodeModel {
                role: CodeModelTranslationRole::HeldState,
                ..
            }
        )
    }

    pub fn current_source_multiplier(&self) -> Value {
        match self.provenance {
            ElementProvenance::MultipliedCurrentSource(scale) => scale.multiplier,
            _ => 1.0,
        }
    }
}

/// Construction provenance for an element.
///
/// This is explicit metadata rather than a naming convention: valid authored
/// names may contain the same suffixes used for parser-generated elements.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ElementProvenance {
    #[default]
    Authored,
    MultipliedCurrentSource(CurrentSourceScale),
    /// Physical parasitic imported from one SPEF detailed or reduced-net
    /// record.  SPEF is authored circuit input, but retaining its source net,
    /// record identifier, and source line separately from a generated SPICE
    /// element name makes diagnostics and exported topology auditable.
    ImportedSpef {
        /// SPEF net name after `*NAME_MAP` resolution, preserving hierarchy.
        net: String,
        /// Positive record identifier for detailed R/L/C records.  Reduced
        /// models synthesize physical elements from a net-level record and
        /// therefore have no element record identifier.
        record_id: Option<u64>,
        /// One-based line of the owning detailed record or reduced-net header.
        line: usize,
    },
    GeneratedPassiveHelper {
        /// Name of the authored passive that owns this helper in the same
        /// hierarchy scope.
        owner: String,
        role: GeneratedPassiveHelperRole,
    },
    /// State-derivative equation generated while lowering a rational dynamic
    /// controlled source. A nonzero denominator constant term makes the
    /// complete controller-canonical state system nonsingular at DC.
    GeneratedDynamicStateDerivative {
        owner: String,
        form: SynthesizedTransferForm,
        dc_determined: bool,
    },
    /// Element whose terminal is a private node created while lowering a
    /// rational dynamic controlled source. The explicit node identity lets
    /// final flattening reject authored/generated aliases without relying on
    /// reserved spelling patterns.
    GeneratedDynamicInternalNode {
        owner: String,
        form: SynthesizedTransferForm,
        node: String,
    },
    /// Resistor explicitly generated by Xyce ADDRESISTORS materialization.
    GeneratedXyceAddResistor {
        mode: XyceAddResistorMode,
    },
    /// Internal element of a rational-transfer realization -- the state
    /// capacitors and the behavioral currents that integrate them.
    ///
    /// These carry nodes no one authored, and their operating point is fixed by
    /// the realization's own equations rather than by conduction to ground: the
    /// state currents read each other's node voltages, so the system is
    /// nonsingular even though no resistive path reaches ground. That is a rank
    /// property, which a connectivity walk cannot see, so the floating-node
    /// check has to be told rather than left to infer it.
    SynthesizedTransferState {
        /// Name of the authored controlled source this realization implements.
        owner: String,
        /// How that source was written, which nothing downstream can otherwise
        /// recover: once lowered, a designed filter and a hand-written
        /// behavioral source are the same elements.
        form: SynthesizedTransferForm,
    },
    /// Behavioral voltage source driving the private input node of a source
    /// known by its frequency response: a measured `FREQ` table, or a
    /// LAPLACE expression with a factor that is not rational in `s`.
    ///
    /// For a table, the owner's other elements realize a rational fit of
    /// `response` for the transient. Small-signal analyses use the response
    /// itself: there the owner's output is `response` times the small-signal
    /// voltage of `node`.
    GeneratedFrequencyResponseInput {
        owner: String,
        node: String,
        response: FrequencyResponse,
    },
    /// Behavioral voltage source driving the private node a source known by
    /// a measured frequency response outputs.
    ///
    /// Its expression reads `fitted`, the rational fit the transient follows.
    /// Operating points pass the source's input `input` through unscaled
    /// instead, as QSPICE and LTspice do; the engine builds it as a selector
    /// between the two. Every node named here is private to `owner`.
    GeneratedFrequencyResponseOutput {
        owner: String,
        node: String,
        input: String,
        fitted: String,
    },
    /// Behavioral voltage source standing for a `delay(x,td[,tdmax])` whose
    /// delay varies during the simulation.
    ///
    /// Its expression is the undelayed input, the operating point and the
    /// zero-delay limit; the engine builds it as a delay that keeps the
    /// input's history. Every node named here is private to `owner`'s
    /// lowering: `node` is the delayed output, `input` the input `x`, `delay`
    /// the delay `td` in seconds and `maximum`, when given, the bound `tdmax`.
    GeneratedVariableDelay {
        owner: String,
        node: String,
        input: String,
        delay: String,
        maximum: Option<String>,
    },
    /// Native element standing for part of an XSPICE code-model instance the
    /// circuit builder translated.
    ///
    /// `owner` is the A-card's name and `model_type` the code model it named,
    /// such as `gain` or `s_xfer`. The element with the
    /// [`CodeModelTranslationRole::Principal`] role keeps the A-card's name
    /// and drives its nodes; every other element is named
    /// `{owner}.__{role}{n}`, and so is every node the translation adds.
    TranslatedCodeModel {
        owner: String,
        model_type: String,
        role: CodeModelTranslationRole,
    },
    /// The Verilog instance RSpice writes for a PSpice CONSTRAINT or PINDLY
    /// U device: the module the device's sections describe, instanced on its
    /// nodes under its name.
    GeneratedPspiceHdl(Box<PspiceHdlDevice>),
}

/// What one native element does inside a translated XSPICE code model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeModelTranslationRole {
    /// The element that keeps the A-card's name and drives its output.
    Principal,
    /// Any other part: a sense source, an offset, one stage of a sum.
    Helper,
    /// A state capacitor that holds its initial condition through every
    /// operating point, as the code model's integrator state does.
    HeldState,
}

/// How a dynamic controlled source realized from existing elements was
/// authored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SynthesizedTransferForm {
    /// `LAPLACE {input} = {N(s)/D(s)}` — the transfer written out directly.
    Laplace,
    /// `CHEBYSHEV {input} = FAMILY (edges) ripple stop` — a transfer designed
    /// from requirements.
    Chebyshev,
    /// `ddt(x)` inside a behavioral expression.
    Derivative,
    /// `idt(x[,ic[,reset]])` inside a behavioral expression. Its state
    /// capacitor holds its initial condition through the operating point.
    Integral,
    /// `delay(x,td[,tdmax])` or `absdelay(...)` inside a behavioral expression.
    Delay,
    /// `FREQ {input} = (f, gain, phase)...` — a transfer fitted to a measured
    /// frequency response.
    Frequency,
}

impl SynthesizedTransferForm {
    /// The keyword this form is written with, for error messages.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Laplace => "LAPLACE",
            Self::Chebyshev => "CHEBYSHEV",
            Self::Derivative => "ddt",
            Self::Integral => "idt",
            Self::Delay => "delay",
            Self::Frequency => "FREQ",
        }
    }
}

/// A small-signal transfer known by its gain at each frequency.
///
/// An E/G `FREQ` table gives gains measured at increasing frequencies. The
/// end gains hold below the first entry and above the last. Between two
/// entries whose phases differ by at most a quarter turn, the magnitude in dB
/// and the phase are linear in log frequency; from a 0 Hz entry, or across a
/// wider turn, the real and imaginary parts are linear in frequency. That is
/// how QSPICE reads the table.
///
/// A LAPLACE expression with a factor that is not rational in `s` gives its
/// gain exactly, evaluated at `s = j·2π·frequency`.
#[derive(Debug, Clone)]
pub struct FrequencyResponse {
    kind: ResponseKind,
}

#[derive(Debug, Clone)]
enum ResponseKind {
    /// `(frequency in hertz, gain)`: at least one, frequencies non-negative
    /// and strictly increasing.
    Table(Vec<(Value, num_complex::Complex64)>),
    Transfer(std::sync::Arc<super::parser::TransferExpression>),
}

impl FrequencyResponse {
    pub(crate) fn new(entries: Vec<(Value, num_complex::Complex64)>) -> Self {
        debug_assert!(!entries.is_empty());
        debug_assert!(entries.windows(2).all(|pair| pair[0].0 < pair[1].0));
        Self {
            kind: ResponseKind::Table(entries),
        }
    }

    pub(crate) fn transfer(transfer: super::parser::TransferExpression) -> Self {
        Self {
            kind: ResponseKind::Transfer(std::sync::Arc::new(transfer)),
        }
    }

    /// How the source was written: `FREQ` or `LAPLACE`.
    #[doc(hidden)]
    #[must_use]
    pub fn form(&self) -> SynthesizedTransferForm {
        match self.kind {
            ResponseKind::Table(_) => SynthesizedTransferForm::Frequency,
            ResponseKind::Transfer(_) => SynthesizedTransferForm::Laplace,
        }
    }

    /// For a LAPLACE expression, its first factor that is not rational in
    /// `s`, as written: the source has no response in time.
    #[doc(hidden)]
    #[must_use]
    pub fn non_rational_factor(&self) -> Option<&str> {
        match &self.kind {
            ResponseKind::Table(_) => None,
            ResponseKind::Transfer(transfer) => Some(transfer.factor()),
        }
    }

    /// The gain at `frequency` hertz.
    #[must_use]
    pub fn gain(&self, frequency: Value) -> num_complex::Complex64 {
        let entries = match &self.kind {
            ResponseKind::Table(entries) => entries,
            ResponseKind::Transfer(transfer) => {
                let omega = 2.0 * std::f64::consts::PI * frequency;
                return transfer.at(num_complex::Complex64::new(0.0, omega));
            }
        };
        let upper = entries.partition_point(|&(at, _)| at <= frequency);
        if upper == 0 {
            return entries[0].1;
        }
        if upper == entries.len() {
            return entries[upper - 1].1;
        }
        let ((low, below), (high, above)) = (entries[upper - 1], entries[upper]);
        let turn = above.arg() - below.arg();
        if low > 0.0
            && turn.abs() <= std::f64::consts::FRAC_PI_2
            && below.norm() > 0.0
            && above.norm() > 0.0
        {
            let along = (frequency / low).ln() / (high / low).ln();
            let magnitude = below.norm() * (above.norm() / below.norm()).powf(along);
            num_complex::Complex64::from_polar(magnitude, below.arg() + turn * along)
        } else {
            below + (above - below) * ((frequency - low) / (high - low))
        }
    }
}

/// Bit for bit, so that provenance carrying a response keeps `Eq`.
impl PartialEq for FrequencyResponse {
    fn eq(&self, other: &Self) -> bool {
        let bits = |&(frequency, gain): &(Value, num_complex::Complex64)| {
            [frequency.to_bits(), gain.re.to_bits(), gain.im.to_bits()]
        };
        match (&self.kind, &other.kind) {
            (ResponseKind::Table(a), ResponseKind::Table(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| bits(a) == bits(b))
            }
            (ResponseKind::Transfer(a), ResponseKind::Transfer(b)) => a.same(b),
            _ => false,
        }
    }
}

impl Eq for FrequencyResponse {}

/// Role of a parser-generated passive parasitic element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedPassiveHelperRole {
    SeriesResistance,
    SeriesInductance,
    ParallelResistance,
    ParallelCapacitance,
}

impl GeneratedPassiveHelperRole {
    /// Check the parasitic once its value is known. Standalone R, L and C
    /// elements can be signed. A zero shunt is absent, while a series helper
    /// still connects its owner's private node at zero.
    #[doc(hidden)]
    pub fn is_present(self, owner: &str, kind: &ElementKind) -> Result<bool, String> {
        let value = match kind {
            ElementKind::Resistor {
                value,
                value_expr: None,
                ..
            }
            | ElementKind::Capacitor {
                value,
                value_expr: None,
                ..
            }
            | ElementKind::Inductor {
                value,
                value_expr: None,
                ..
            } => *value,
            _ => return Ok(true),
        };
        if value.is_finite() && value >= 0.0 {
            return Ok(
                value != 0.0 || matches!(self, Self::SeriesResistance | Self::SeriesInductance)
            );
        }
        let key = match self {
            Self::SeriesResistance => "RSER",
            Self::SeriesInductance => "LSER",
            Self::ParallelResistance => "RPAR",
            Self::ParallelCapacitance => "CPAR",
        };
        Err(format!(
            "Device '{owner}' {key}={value} must be finite and non-negative"
        ))
    }
}

/// PSpice Type-I Chebyshev controlled-source filter family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PspiceChebyshevKind {
    LowPass,
    HighPass,
    BandPass,
    BandReject,
}

/// The transfer of an `E`, `G` or `B` source, in terms of parameters that had
/// no value yet where its card was read.
#[derive(Debug, Clone)]
pub enum TransferSpec {
    /// `LAPLACE {input} = {H(s)}`: the transfer as written.
    Laplace { expression: String },
    /// PSpice `CHEBYSHEV`: the requirements the filter is designed from.
    Chebyshev {
        filter_kind: PspiceChebyshevKind,
        frequencies_hz: Vec<ParametricValue>,
        ripple_db: ParametricValue,
        stop_db: ParametricValue,
    },
    /// PSpice `FREQ`: the entries of the table one after another, and the
    /// transport delay their phase includes.
    Frequency {
        table: Vec<ParametricValue>,
        units: FreqTableUnits,
        delay: ParametricValue,
    },
    /// A `B` source's expression, scaled by temperature coefficients that
    /// each instance sets.
    Expression {
        tc1: ParametricValue,
        tc2: ParametricValue,
        jacobian: bool,
    },
}

impl TransferSpec {
    /// What messages call a source written this way.
    pub(crate) const fn label(&self) -> &'static str {
        match self {
            Self::Laplace { .. } => SynthesizedTransferForm::Laplace.label(),
            Self::Chebyshev { .. } => SynthesizedTransferForm::Chebyshev.label(),
            Self::Frequency { .. } => SynthesizedTransferForm::Frequency.label(),
            Self::Expression { .. } => "Behavioral",
        }
    }
}

/// How a `FREQ` table states its gain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreqTableUnits {
    /// Magnitude in dB (`DB`, the default) or as a ratio (`MAG`), with phase
    /// in degrees (`DEG`, the default) or radians (`RAD`).
    Polar { decibels: bool, degrees: bool },
    /// Real and imaginary parts (`R_I`).
    Rectangular,
}

/// An ngspice URC line, `Uxxx n1 n2 n3 mname L=len [N=lumps]`, in terms of
/// parameters each instance of its subcircuit sets.
#[derive(Debug, Clone)]
pub struct UrcLine {
    pub card: UrcCard,
    pub length: ParametricValue,
    /// How many sections the ladder has; ngspice's own choice when not given.
    pub lumps: Option<ParametricValue>,
    /// The parallel copies the enclosing instances multiply it to.
    pub multiplicity: Value,
}

/// The values of a `URC` model card.
#[derive(Debug, Clone, Copy)]
pub struct UrcCard {
    pub k: Value,
    pub fmax: Value,
    pub rperl: Value,
    pub cperl: Value,
    pub isperl: Option<Value>,
    pub rsperl: Value,
}

/// Types of circuit elements
#[derive(Debug, Clone)]
pub enum ElementKind {
    //-------------------------------------------------------------------------
    // Passive Components
    //-------------------------------------------------------------------------
    /// Resistor.
    ///
    /// Supports both numeric-value form (`R1 n+ n- 1k`) and model-based form
    /// (`R1 n+ n- RMOD L=10u W=2u`).
    Resistor {
        /// Explicit resistance value in Ohms when provided directly.
        value: Value,
        /// Optional deferred expression for parameterized resistor values.
        value_expr: Option<String>,
        /// Optional model name for model-based resistor instances.
        model: Option<String>,
        /// Optional instance parameters (e.g., `L`, `W`, `M`, `R`).
        instance_params: Vec<(String, Value)>,
        /// Instance parameters captured as expressions inside subcircuit
        /// bodies; resolved against the instance scope during flattening
        /// and merged over `instance_params`.
        deferred_params: Vec<(String, String)>,
    },

    /// Capacitor.
    ///
    /// Supports both numeric-value form (`C1 n+ n- 1u`) and model-based form
    /// (`C1 n+ n- CMOD W=10u L=20u`).
    Capacitor {
        /// Explicit capacitance value in Farads when provided directly.
        /// `NAN` when the value must be resolved from a model card.
        value: Value,
        /// Optional deferred expression for parameterized capacitance values.
        value_expr: Option<String>,
        initial_voltage: Option<Value>,
        /// Optional model name for model-based capacitor instances.
        model: Option<String>,
        /// Optional instance parameters (e.g. `W`, `L`, `M`, `SCALE`, `TC1`).
        instance_params: Vec<(String, Value)>,
        /// Instance parameters captured as expressions inside subcircuit
        /// bodies; resolved against the instance scope during flattening
        /// and merged over `instance_params`.
        deferred_params: Vec<(String, String)>,
    },

    /// Inductor.
    ///
    /// Supports both numeric-value form (`L1 n+ n- 1m`) and model-based form
    /// (`L1 n+ n- LMOD`); magnetic-core (Jiles-Atherton) models are detected
    /// from the referenced model card's type at circuit-build time.
    Inductor {
        /// Explicit inductance value in Henries when provided directly.
        /// `NAN` when the value must be resolved from a model card.
        value: Value,
        /// Optional deferred expression for parameterized inductance values.
        value_expr: Option<String>,
        initial_current: Option<Value>,
        /// Optional model name for model-based inductor instances.
        model: Option<String>,
        /// Optional instance parameters (e.g. `M`, `SCALE`, `TC1`, `TC2`).
        instance_params: Vec<(String, Value)>,
        /// Instance parameters captured as expressions inside subcircuit
        /// bodies; resolved against the instance scope during flattening
        /// and merged over `instance_params`.
        deferred_params: Vec<(String, String)>,
    },

    /// Jiles-Atherton hysteresis inductor: magnetic core with nonlinear B-H curve
    /// Syntax: L1 n+ n- value MODEL=JA_MODEL
    JilesAthertonInductor {
        /// Base inductance value (Henries)
        value: Value,
        /// Model name referencing a JA model definition
        model: String,
        /// Initial current (Amps)
        initial_current: Option<Value>,
    },

    //-------------------------------------------------------------------------
    // Sources
    //-------------------------------------------------------------------------
    /// Voltage source
    VoltageSource(SourceSpec),

    /// Voltage source captured inside a subcircuit body before instance
    /// parameter scope is known.
    VoltageSourceDeferred(String),

    /// A P-element whose source and impedance must use the instance parameter scope.
    RfPortDeferred {
        source: String,
        line: usize,
        multiplicity: Value,
    },

    /// Current source
    CurrentSource(SourceSpec),

    /// Current source captured inside a subcircuit body before instance
    /// parameter scope is known.
    CurrentSourceDeferred(String),

    //-------------------------------------------------------------------------
    // Semiconductor Devices
    //-------------------------------------------------------------------------
    /// Diode
    Diode {
        model: String,
        /// Instance parameters (e.g. `AREA`, `M`, `TEMP`, `DTEMP`, `OFF`).
        instance_params: Vec<(String, Value)>,
        /// Instance parameters captured as expressions inside subcircuit
        /// bodies; resolved against the instance scope during flattening
        /// and merged over `instance_params`.
        deferred_params: Vec<(String, String)>,
    },

    /// BJT (NPN or PNP)
    Bjt {
        model: String,
        bjt_type: BjtType,
        /// Instance parameters (e.g. `AREA`, `M`, `TEMP`).
        instance_params: Vec<(String, Value)>,
        /// Instance parameters captured as expressions inside subcircuit
        /// bodies; resolved against the instance scope during flattening
        /// and merged over `instance_params`.
        deferred_params: Vec<(String, String)>,
    },

    /// MOSFET
    Mosfet {
        model: String,
        mos_type: MosType,
        /// Parsed from compact `Mname D G S model` syntax. This is accepted
        /// only for VDMOS-compatible models; ordinary MOS devices require an
        /// explicit bulk node even when it is tied to source.
        compact_syntax: bool,
        /// Instance parameters (e.g. `W`, `L`, `M`, `NF`).
        instance_params: Vec<(String, Value)>,
        /// Instance parameters captured as expressions inside subcircuit
        /// bodies; resolved against the instance scope during flattening
        /// and merged over `instance_params`.
        deferred_params: Vec<(String, String)>,
    },

    /// JFET (NJF or PJF)
    Jfet {
        model: String,
        jfet_type: JfetType,
        /// Instance parameters (e.g. `AREA`, `M`, `W`, `L`).
        instance_params: Vec<(String, Value)>,
        /// Instance parameters captured as expressions inside subcircuit
        /// bodies; resolved against the instance scope during flattening
        /// and merged over `instance_params`.
        deferred_params: Vec<(String, String)>,
    },

    /// MESFET (GaAs FET: NMF or PMF)
    Mesfet {
        model: String,
        mesfet_type: MesfetType,
        /// Instance parameters (e.g. `AREA`, `M`, `W`, `L`).
        instance_params: Vec<(String, Value)>,
        /// Instance parameters captured as expressions inside subcircuit
        /// bodies; resolved against the instance scope during flattening
        /// and merged over `instance_params`.
        deferred_params: Vec<(String, String)>,
    },

    /// Xyce memristor lexical form (`YMEMRISTOR`).
    ///
    /// The model level selects the concrete family when the circuit is built,
    /// so model-card scoping and subcircuit flattening remain independent of
    /// declaration order. Assignments are retained syntactically for the
    /// selected device builder's fail-closed validation.
    XyceMemristor {
        model: String,
        /// Instance parameters resolved while parsing the current scope.
        instance_params: Vec<(String, Value)>,
        /// Instance parameters captured inside subcircuit bodies and resolved
        /// against the concrete instance scope during flattening.
        deferred_params: Vec<(String, String)>,
    },

    /// A linear N-port whose behaviour is a Touchstone file: HSPICE's
    /// `S n1 .. nN [nref] mname`, Xyce's `YLIN name p1 n1 .. pN nN mname`
    /// and Spectre's `nport`, which lowers to the Xyce form.
    ///
    /// The file and the defaults come from the model card, whose type is `S`
    /// or `LIN`; an instance may name its file itself (`file=`), as a
    /// Spectre `nport` instance does. Parameters are kept under Spectre's
    /// names (`file`, `m`, `interp`, ...), whatever spelling the deck used.
    NPort {
        model: Option<String>,
        /// How the nodes pair with the file's ports.
        terminals: NPortTerminals,
        /// Numeric instance parameters resolved while parsing the scope.
        instance_params: Vec<(String, Value)>,
        /// Numeric instance parameters resolved during flattening.
        deferred_params: Vec<(String, String)>,
        /// Word and file instance parameters (`file`, `interp`, ...).
        string_params: Vec<(String, String)>,
    },

    //-------------------------------------------------------------------------
    // Controlled Sources
    //-------------------------------------------------------------------------
    /// Voltage-controlled voltage source: E1 n+ n- nc+ nc- gain
    Vcvs {
        gain: Value,
        /// Gain expression captured inside subcircuits and resolved when the
        /// instance parameter scope is known.
        gain_expr: Option<String>,
        control_nodes: (String, String),
    },

    /// Current-controlled current source: F1 n+ n- Vname gain
    Cccs {
        gain: Value,
        /// Gain expression captured inside subcircuits and resolved when the
        /// instance parameter scope is known.
        gain_expr: Option<String>,
        control_element: String,
    },

    /// Voltage-controlled current source: G1 n+ n- nc+ nc- gm
    Vccs {
        transconductance: Value,
        /// Transconductance expression captured inside subcircuits and resolved
        /// when the instance parameter scope is known.
        transconductance_expr: Option<String>,
        /// Parallel multiplier applied to current, derivatives, and current
        /// observables.
        multiplicity: SourceMultiplicity,
        control_nodes: (String, String),
    },

    /// An `E`/`G` source given by a transfer, or a `B` source with
    /// temperature coefficients, retained until hierarchy flattening.
    ///
    /// Subcircuit instance parameters are not known while the definition is
    /// parsed. Keeping the transfer as it was written lets each concrete
    /// instance realize it from its own resolved parameter scope.
    DeferredTransfer {
        source_line: usize,
        input_expression: String,
        transfer: TransferSpec,
        voltage_output: bool,
        multiplicity: SourceMultiplicity,
    },

    /// An ngspice URC line whose length or section count its instances set,
    /// retained until hierarchy flattening builds each instance's ladder.
    UrcLine(Box<UrcLine>),

    /// Current-controlled voltage source: H1 n+ n- Vname rm
    Ccvs {
        transresistance: Value,
        /// Transresistance expression captured inside subcircuits and resolved
        /// when the instance parameter scope is known.
        transresistance_expr: Option<String>,
        control_element: String,
    },

    //-------------------------------------------------------------------------
    // Behavioral Sources
    //-------------------------------------------------------------------------
    /// Behavioral voltage source: B1 n+ n- V=expr
    BehavioralVoltage {
        expression: String,
        tc1: Value,
        tc2: Value,
        /// Accepted and range-checked for dialect compatibility. Xyce does
        /// not apply this multiplier to the voltage-form behavioral source.
        multiplicity: SourceMultiplicity,
        /// Whether the expression's partial derivatives enter the Jacobian
        /// and the small-signal matrix; see [`ElementKind::BehavioralCurrent`].
        jacobian: bool,
    },

    /// Behavioral current source: B1 n+ n- I=expr
    BehavioralCurrent {
        expression: String,
        tc1: Value,
        tc2: Value,
        /// Parallel multiplier applied to current, derivatives, and current
        /// observables.
        multiplicity: SourceMultiplicity,
        /// Whether the expression's partial derivatives enter the Jacobian
        /// and the small-signal matrix. LTspice's and QSPICE's `NoJacob`
        /// flag clears it: Newton then iterates the source's value as a
        /// fixed point, which may settle on another root, and small-signal
        /// analyses see no response through the source.
        jacobian: bool,
    },

    /// Electronic load: `I1 n+ n- <setpoint> LOAD=CC|CR|CP|CV [VKNEE=..]
    /// [VON=..] [LATCH=1|0] [ILIMIT=..] [RSLOPE=..] [REVERSE=BLOCK]`, and
    /// the loads other dialects write as LTspice's `load` flag, its `R=`
    /// current source and `B P=` line, and QSPICE's `Vsat=`, `VSAT2=` and
    /// `B P=`/`R=` lines.
    ///
    /// `nodes` holds the two terminals, then the node of the private voltage
    /// source that carries the setpoint, its waveform and its AC magnitude.
    ElectronicLoad {
        mode: ElectronicLoadMode,
        /// `VKNEE`, `VON`, `LATCH`, `ILIMIT` and `RSLOPE`, resolved while
        /// parsing, upper-cased.
        instance_params: Vec<(String, Value)>,
        /// The same parameters, when their value needs a scope the parser
        /// did not have, resolved against the instance scope while
        /// flattening.
        deferred_params: Vec<(String, String)>,
    },

    //-------------------------------------------------------------------------
    // Switches
    //-------------------------------------------------------------------------
    /// Voltage-controlled switch: S1 n+ n- nc+ nc- MODEL [ON|OFF]
    VSwitch {
        /// Control node positive
        control_pos: String,
        /// Control node negative
        control_neg: String,
        /// Switch model name
        model: String,
        /// Initial state
        initial_state: Option<SwitchState>,
    },

    /// Current-controlled switch: W1 n+ n- Vname MODEL [ON|OFF]
    ISwitch {
        /// Control element (voltage source for sensing)
        control_element: String,
        /// Switch model name
        model: String,
        /// Initial state
        initial_state: Option<SwitchState>,
    },

    /// Xyce generic expression-controlled switch:
    /// SW1 n+ n- MODEL [ON|OFF] CONTROL={expr}
    GenericSwitch {
        /// Switch model name
        model: String,
        /// Scalar control expression
        control_expression: String,
        /// Initial state
        initial_state: Option<SwitchState>,
    },

    //-------------------------------------------------------------------------
    // Transmission Lines
    //-------------------------------------------------------------------------
    /// Transmission line:
    /// - Inline form: T1 p1+ p1- p2+ p2- Z0=val TD=val
    /// - Model form: O1 p1+ p1- p2+ p2- MODELNAME
    TransmissionLine {
        /// Characteristic impedance (Ohms), optional when provided by model card
        z0: Option<Value>,
        /// Propagation delay (seconds) - specify TD or (F, NL)
        td: Option<Value>,
        /// Frequency for NL specification (Hz)
        freq: Option<Value>,
        /// Normalized electrical length at freq (wavelengths)
        nl: Option<Value>,
        /// Optional model name for O/Y/P-style transmission lines
        model: Option<String>,
        /// `Z0`/`TD`/`F`/`NL` expressions captured inside subcircuits, or
        /// citing a root `.PARAM` declared later, and resolved over the
        /// matching field when the parameter scope is known.
        deferred_params: Vec<(String, String)>,
    },

    //-------------------------------------------------------------------------
    // Coupled Inductors
    //-------------------------------------------------------------------------
    /// Coupling coefficient: `K1 L1 L2 [L3...] coefficient [model]`
    Coupling {
        /// Names of coupled inductors
        inductors: Vec<String>,
        /// Signed linear coupling (-1 ≤ k ≤ 1); nonlinear CORE cards use 0 ≤ k ≤ 1.
        coefficient: Value,
        /// Coefficient expression captured inside subcircuits, or naming a
        /// root `.PARAM` declared later, and resolved when its parameter
        /// scope is known.
        coefficient_expr: Option<String>,
        /// Optional nonlinear magnetic-core model name.  Xyce's nonlinear
        /// mutual-inductor form is `Kname L1 [L2 ...] 1 CoreModel`;
        /// retaining the model separately keeps ordinary mutual coupling
        /// semantics unambiguous while allowing the builder to dispatch the
        /// canonical core device.
        model: Option<String>,
    },

    //-------------------------------------------------------------------------
    // Subcircuits
    //-------------------------------------------------------------------------
    /// Subcircuit instance: X1 node1 node2... SUBCKTNAME [PARAM=val...]
    Subcircuit {
        subckt_name: String,
        params: Vec<(String, ParametricValue)>,
    },

    //-------------------------------------------------------------------------
    // XSPICE Code Models
    //-------------------------------------------------------------------------
    /// XSPICE code model instance: `A1 [in] out model_name [PARAM=val...]`
    ///
    /// XSPICE provides mixed-signal simulation capability through code models.
    /// Port connections use bracket syntax to distinguish port types:
    /// - `node` - Analog node (voltage/current)
    /// - `[node]` - Digital node (12-state logic)
    /// - `[n1 n2 n3]` - Vector of digital nodes
    /// - `%vd[n+ n-]` - Differential voltage input
    /// - `%id[n+ n-]` - Differential current input
    /// - `null` - Unconnected port
    ///
    /// Example: `A1 [clk] [d] [q] [qbar] d_dff rise_delay=10n`
    Xspice {
        /// Code model type name (e.g., "gain", "d_and", "adc_bridge")
        model: String,
        /// Internal metadata for PSpice U-device frontend lowering. Parser
        /// normalization applies its timing model as a generated model card;
        /// the record stays for the device's power pins, which the builder's
        /// boundary supply resolver reads.
        pspice_u_timing: Option<PspiceUTiming>,
        /// Port connections with type information
        ports: Vec<XspicePort>,
        /// Instance parameter overrides
        params: Vec<(String, Value)>,
        /// Instance parameter overrides captured as expressions inside
        /// subcircuit bodies; resolved against the instance scope during
        /// flattening and merged over `params`.
        expr_params: Vec<(String, String)>,
        /// String instance parameter overrides.
        string_params: Vec<(String, String)>,
        /// String instance parameter overrides captured as string parameter
        /// references inside subcircuit bodies.
        string_expr_params: Vec<(String, String)>,
        /// String-vector instance parameter overrides.
        string_vector_params: Vec<(String, Vec<String>)>,
        /// Deferred string-vector aliases, complex vectors, and ambiguous bare
        /// vector literals. Internal encodings preserve their authored syntax
        /// until the complete lexical, instance, and model bindings are known.
        string_vector_expr_params: Vec<(String, String)>,
        /// Real-vector instance parameter overrides.
        real_vector_params: Vec<(String, Vec<Value>)>,
        /// Real-vector instance parameter overrides captured as expressions
        /// inside subcircuit bodies.
        real_vector_expr_params: Vec<(String, Vec<String>)>,
    },

    //-------------------------------------------------------------------------
    // LTspice special functions
    //-------------------------------------------------------------------------
    /// LTspice special-function device: `Annn n1 ... n8 FUNCTION [NAME=value | FLAG ...]`.
    ///
    /// `nodes` holds the eight terminals in LTspice order. Terminal 8 is the
    /// device common; any other terminal tied to it is unused.
    SpecialFunction {
        function: SpecialFunction,
        /// Instance parameters resolved while parsing, upper-cased. A bare
        /// flag such as `LINEAR` is stored with the value 1.
        instance_params: Vec<(String, Value)>,
        /// Instance parameters whose value needs a scope the parser did not
        /// have, resolved against the concrete instance scope during
        /// flattening. A flattened element keeps here only the noise
        /// densities that read `freq` or the operating point, as prepared
        /// expressions in its own node names.
        deferred_params: Vec<(String, String)>,
    },

    /// LTspice `.machine` state machine.
    ///
    /// `nodes` holds each output's positive and negative terminal, in
    /// `.output` order.
    StateMachine(Box<StateMachine>),
}

/// An LTspice `.machine ... .endmachine` block.
///
/// Expressions keep their authored text: the state names and `state` in
/// them are bound when the machine is built.
#[derive(Debug, Clone, PartialEq)]
pub struct StateMachine {
    /// The `.machine` card's time tolerance for locating a rule's trip.
    pub tripdt: Option<String>,
    /// Each state's name and value expression, in declaration order. The
    /// first is the initial state.
    pub states: Vec<(String, String)>,
    /// The rules in declaration order.
    pub rules: Vec<MachineRule>,
    /// Each output's expression. Output `k` drives `nodes[2k]` from
    /// `nodes[2k + 1]`.
    pub outputs: Vec<String>,
}

/// One `.rule` of a [`StateMachine`].
#[derive(Debug, Clone, PartialEq)]
pub struct MachineRule {
    /// The state the rule leaves, as an index into the machine's states, or
    /// `None` for `*`, which matches every state.
    pub from: Option<usize>,
    /// The state the rule enters.
    pub to: usize,
    /// The condition; the rule fires when it reaches 0.5.
    pub condition: String,
}

/// What an electronic load holds constant, and for constant current, how it
/// gives way as the voltage across it collapses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ElectronicLoadMode {
    /// `LOAD=CC` and LTspice's `load`: a negative setpoint sinks nothing.
    ConstantCurrent,
    /// QSPICE's `Vsat=`: the knee scales a current of either sign.
    SaturatingCurrent,
    /// `LOAD=CC REVERSE=BLOCK` and QSPICE's `VSAT2=`: no current below 0 V.
    ConstantCurrentBlocking,
    /// `LOAD=CR`.
    ConstantResistance,
    /// `LOAD=CP`.
    ConstantPower,
    /// `LOAD=CV`.
    ConstantVoltage,
}

impl ElectronicLoadMode {
    /// The mode's `LOAD=` word.
    pub fn card_word(self) -> &'static str {
        match self {
            Self::ConstantCurrent | Self::SaturatingCurrent | Self::ConstantCurrentBlocking => "CC",
            Self::ConstantResistance => "CR",
            Self::ConstantPower => "CP",
            Self::ConstantVoltage => "CV",
        }
    }
}

/// The special-function devices, named by the model token of their `A`
/// line: LTspice's, which LTspice accepts exactly there (its symbol names,
/// `INV`, `SCHMTINV`, `DIFFSCHMITT`, ..., select a device and its terminals
/// but are not model tokens), and RSpice's own D, JK and T flip-flops, which
/// the functional library's flip-flops run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpecialFunction {
    Buf,
    And,
    Or,
    Xor,
    Schmitt,
    DFlop,
    SrFlop,
    Counter,
    PhaseDet,
    SampleHold,
    Modulator,
    Varistor,
    Ota,
    /// RSpice's D flip-flop, `DFF`.
    Dff,
    /// RSpice's JK flip-flop, `JKFF`.
    Jkff,
    /// RSpice's T flip-flop, `TFF`.
    Tff,
}

impl SpecialFunction {
    const ALL: [SpecialFunction; 16] = [
        Self::Buf,
        Self::And,
        Self::Or,
        Self::Xor,
        Self::Schmitt,
        Self::DFlop,
        Self::SrFlop,
        Self::Counter,
        Self::PhaseDet,
        Self::SampleHold,
        Self::Modulator,
        Self::Varistor,
        Self::Ota,
        Self::Dff,
        Self::Jkff,
        Self::Tff,
    ];

    /// The model token an `A` line names this device by.
    pub fn model_token(self) -> &'static str {
        match self {
            Self::Buf => "BUF",
            Self::And => "AND",
            Self::Or => "OR",
            Self::Xor => "XOR",
            Self::Schmitt => "SCHMITT",
            Self::DFlop => "DFLOP",
            Self::SrFlop => "SRFLOP",
            Self::Counter => "COUNTER",
            Self::PhaseDet => "PHASEDET",
            Self::SampleHold => "SAMPLEHOLD",
            Self::Modulator => "MODULATOR",
            Self::Varistor => "VARISTOR",
            Self::Ota => "OTA",
            Self::Dff => "DFF",
            Self::Jkff => "JKFF",
            Self::Tff => "TFF",
        }
    }

    /// The instance parameter that holds entry `index`, from 1, of the
    /// `table(x1 y1 x2 y2 ...)` a VARISTOR may be given.
    #[doc(hidden)]
    #[must_use]
    pub fn table_entry(index: usize) -> String {
        format!("TABLE[{index}]")
    }

    /// The device a model token names, ignoring ASCII case.
    pub(crate) fn from_model_token(token: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|function| token.eq_ignore_ascii_case(function.model_token()))
    }

    /// Whether instance parameter `name` is a noise density, which the noise
    /// analysis reads at each frequency point and so may be written as an
    /// expression of `freq` and the operating point.
    pub(crate) fn reads_noise_density(self, name: &str) -> bool {
        matches!(self, Self::Ota)
            && ["EN", "IN", "INCM"]
                .iter()
                .any(|density| name.eq_ignore_ascii_case(density))
    }
}

/// Internal metadata attached to XSPICE elements lowered from PSpice U devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PspiceUTiming {
    /// The timing model the line names. `PINDLY` and `STIM` name none, and
    /// `LOGICEXP`'s is not applied: its terms switch in 1 ps, as ngspice's.
    pub timing_model: Option<String>,
    /// The line's `MNTYMXDLY`: which of the timing model's delays it takes.
    pub delay_select: PspiceDelaySelect,
    /// The I/O model the line names, whose interface subcircuits the device's
    /// pins at analog nodes are converted through.
    pub io_model: Option<String>,
    /// The line's `IO_LEVEL`, 1 to 4, which picks the I/O model's interface
    /// subcircuits; `None` for 0 or none, which is `.OPTIONS DIGIOLVL`.
    pub io_level: Option<u8>,
    /// Digital power and ground nodes carried by a PSpice U-device.
    ///
    /// The device's analog boundaries convert at the DPWR pin's supply, and
    /// Xyce's `DIG` code model uses these pins as the analog reference rails
    /// for its input loads and finite-impedance outputs.  They are retained
    /// here instead of being folded into the typed XSPICE port list so the
    /// historical parser representation remains compatible with ordinary
    /// event-driven U-device lowerings.
    pub power_pins: Option<(String, String)>,
    /// `Some` for Xyce's deprecated Y-device form of the DIG device: the rail
    /// nodes its line names ahead of its pins, in order, one for each of
    /// VLO, VHI and VREF that its card leaves out (`N_DEV_Digital.C`). The
    /// builder matches them to the card. A Y-device has no `power_pins`.
    pub xyce_y_rail_nodes: Option<Vec<String>>,
}

/// PSpice min/typ/max timing selection carried by MNTYMXDLY.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PspiceUTimingMode {
    Min,
    #[default]
    Typ,
    Max,
}

/// PSpice's delay selector: a U line's `MNTYMXDLY`, or `.OPTIONS DIGMNTYMX`
/// for a line whose selector is 0 or unset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PspiceDelaySelect {
    /// 0 or unset: the circuit's `DIGMNTYMX`, typical unless it says
    /// otherwise.
    #[default]
    Circuit,
    /// 1, 2 or 3: the minimum, typical or maximum delays.
    Delay(PspiceUTimingMode),
    /// 4: PSpice's digital worst-case timing, which simulates every delay
    /// from the minimum to the maximum. RSpice has no ambiguity states, so a
    /// device selecting it runs at typical timing.
    WorstCase,
}

impl PspiceDelaySelect {
    /// The delays a device selecting this takes, in a circuit whose
    /// `DIGMNTYMX` is `circuit`.
    pub fn mode(self, circuit: Option<Self>) -> PspiceUTimingMode {
        match self {
            Self::Delay(mode) => mode,
            Self::WorstCase => PspiceUTimingMode::Typ,
            Self::Circuit => circuit.map_or(PspiceUTimingMode::Typ, |circuit| circuit.mode(None)),
        }
    }
}

/// A report of a module RSpice wrote for a PSpice device: the check its head
/// names, and its text with the names of the nets the instance binds,
/// `nodes` in port order, where the module marks a port's net. The module
/// names no net, so devices with the same specification share it wherever
/// they are wired.
pub fn pspice_report(
    text: &str,
    nodes: &[String],
) -> (Option<rspice_core_base::config::PspiceCheck>, String) {
    let mut chars = text.chars();
    let (check, text) = match (chars.next(), chars.next(), chars.next(), chars.next()) {
        (Some('\u{1}'), Some('k'), Some(letter), Some('\u{1}')) => {
            match rspice_core_base::config::PspiceCheck::from_letter(letter) {
                Some(check) => (Some(check), chars.as_str()),
                None => (None, text),
            }
        }
        _ => (None, text),
    };
    (check, pspice_report_nets(text, nodes))
}

/// `text` with the net of each port it marks.
fn pspice_report_nets(text: &str, nodes: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("\u{1}p") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let net = after.find('\u{1}').and_then(|end| {
            let port: usize = after[..end].parse().ok()?;
            Some((nodes.get(port)?, end))
        });
        match net {
            Some((net, end)) => {
                out.push_str(net);
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..start + 2]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A PSpice CONSTRAINT or PINDLY device, as the Verilog module RSpice writes
/// for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PspiceHdlDevice {
    /// The module's name, which its text decides: devices whose modules read
    /// the same share one.
    pub module: String,
    /// The module's Verilog text.
    pub source: std::sync::Arc<str>,
    /// The device's card, where its reports point.
    pub card: NetlistSourceLocation,
    /// The device's nodes as its card names them, in port order: its reports
    /// name these, so a device in a subcircuit reports in its card's terms.
    pub nodes: Vec<String>,
    /// Whether the module has a `MODE` parameter, which picks each DELAY's
    /// minimum, typical or maximum as the line's `MNTYMXDLY` or the circuit's
    /// `DIGMNTYMX` selects.
    pub takes_delay_mode: bool,
    /// The line's delay selection, I/O model, `IO_LEVEL` and power pins: a
    /// node of the device at an analog node converts as any U device's pin
    /// does.
    pub timing: PspiceUTiming,
    /// How each of the instance's nodes faces the module, in their order.
    pub ports: Vec<PspiceHdlPort>,
    /// For a PSpice RAM's write checks, how many of the instance's nodes
    /// after the write enable are write data; the rest are address. The
    /// checks are the RAM's timing card's, so the module is written once the
    /// card is read, and the instance is dropped when the card checks
    /// nothing.
    pub ram_write_checks: Option<usize>,
}

/// How a node of a generated PSpice module's instance faces the module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PspiceHdlPort {
    Input,
    Output,
    /// A TRISTATE output, which releases its node while not enabled.
    TristateOutput,
}

/// Switch initial state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchState {
    On,
    Off,
}

//======================================================================// Output selection (.save / .probe / .print / .plot)
//======================================================================
/// One requested output signal from a `.save`/`.probe`/`.print`/`.plot` card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveSignal {
    /// `all` — keep every computed vector.
    All,
    /// `v(node)` — a node voltage.
    Voltage(String),
    /// `v(a,b)` — a differential voltage probe.
    VoltageDiff(String, String),
    /// `i(elem)` — a branch/element current.
    Current(String),
    /// `@dev[param]` — a device-parameter probe.
    DeviceParam { device: String, param: String },
    /// A bare vector name (`out` is shorthand for `v(out)` in ngspice).
    Raw(String),
}

/// Accumulated output selection for a netlist.
///
/// Empty means "no directive given", in which case simulators keep every
/// vector. A non-empty set restricts stored/exported vectors to the selected
/// signals; analysis scale vectors (time, frequency, sweep) are always kept.
#[derive(Debug, Clone, Default)]
pub struct SaveSet {
    /// Selected signals in netlist order (duplicates are harmless).
    pub signals: Vec<SaveSignal>,
    /// Whether a selected name no vector answers to is passed over instead of
    /// refused, as a control-block `save` is in ngspice.
    pub ignores_unknown_names: bool,
}

impl SaveSet {
    /// `true` when no `.save`-family directive was given.
    pub fn is_empty(&self) -> bool {
        self.signals.is_empty()
    }

    /// Canonicalize node-zero aliases in every selected voltage probe.
    ///
    /// Frontends that replace the parsed output selection (for example a CLI
    /// `--save` override) must apply the netlist's effective
    /// [`GroundPolicy`](super::GroundPolicy)
    /// before execution so their synthetic selection has the same semantics
    /// as source-authored `.SAVE`/`.PRINT` cards.
    pub fn apply_ground_policy(&mut self, policy: super::GroundPolicy) {
        fn replace(node: &mut String, policy: super::GroundPolicy) {
            let canonical = policy.canonical_node(node);
            if canonical != node {
                *node = canonical.to_string();
            }
        }
        for signal in &mut self.signals {
            match signal {
                SaveSignal::Voltage(node) => replace(node, policy),
                SaveSignal::Raw(raw) => {
                    *raw = super::apply_ground_policy_to_probe_references(raw, policy);
                    replace(raw, policy);
                }
                SaveSignal::VoltageDiff(pos, neg) => {
                    replace(pos, policy);
                    replace(neg, policy);
                }
                SaveSignal::All | SaveSignal::Current(_) | SaveSignal::DeviceParam { .. } => {}
            }
        }
    }

    /// `true` when every vector should be kept (no directive, or `all`).
    pub fn keeps_everything(&self) -> bool {
        self.is_empty() || self.signals.iter().any(|s| matches!(s, SaveSignal::All))
    }

    /// Whether the saved-vector contract retains `node` as a voltage operand.
    ///
    /// Differential probes retain both of their node operands because result
    /// projection needs both waveforms to construct the requested voltage.
    /// Transient result projection uses this typed query so a current or
    /// device-parameter save cannot accidentally retain unrelated node
    /// waveforms.
    pub fn retains_voltage_operand(&self, node: &str) -> bool {
        if self.keeps_everything() {
            return true;
        }

        let node = node.trim().to_ascii_lowercase();
        self.signals.iter().any(|signal| match signal {
            SaveSignal::All => true,
            SaveSignal::Voltage(saved) | SaveSignal::Raw(saved) => {
                pattern_selects(&saved.to_ascii_lowercase(), &node)
            }
            SaveSignal::VoltageDiff(pos, neg) => {
                pattern_selects(&pos.to_ascii_lowercase(), &node)
                    || pattern_selects(&neg.to_ascii_lowercase(), &node)
            }
            SaveSignal::Current(_) | SaveSignal::DeviceParam { .. } => false,
        })
    }

    /// Whether an output vector named `variable` is selected.
    ///
    /// `variable` follows raw-file conventions: `v(out)`, `V(OUT)`, `i(v1)`,
    /// `vd#branch`, `time`, `frequency`. Matching is case-insensitive and
    /// scale vectors are always selected.
    ///
    /// Voltage, current and raw selections may carry `*` wildcards with
    /// Spectre `save` semantics: `*` matches within one hierarchy level and
    /// never crosses a `.` separator, so `v(x1.*)` selects every net directly
    /// inside `X1` while leaving `x1.xb.nref` to `v(x1.*.*)` or an explicit
    /// probe.
    pub fn selects(&self, variable: &str) -> bool {
        if self.keeps_everything() {
            return true;
        }

        let var = variable.trim().to_ascii_lowercase();
        if matches!(
            var.as_str(),
            "time" | "frequency" | "freq" | "v-sweep" | "v(v-sweep)" | "sweep" | "temp-sweep"
        ) {
            return true;
        }

        let inner_v = var.strip_prefix("v(").and_then(|s| s.strip_suffix(')'));
        let inner_i = var.strip_prefix("i(").and_then(|s| s.strip_suffix(')'));
        let branch = var.strip_suffix("#branch");

        for signal in &self.signals {
            match signal {
                SaveSignal::All => return true,
                SaveSignal::Voltage(node) => {
                    // A voltage names a node, `v(out)` or the bare `out`;
                    // never a current or a power, whatever its pattern.
                    let node = node.to_ascii_lowercase();
                    let other =
                        inner_i.is_some() || branch.is_some() || power_save_pattern(&var).is_some();
                    if !other && pattern_selects(&node, inner_v.unwrap_or(var.as_str())) {
                        return true;
                    }
                }
                SaveSignal::VoltageDiff(a, b) => {
                    let probe = format!("v({},{})", a.to_ascii_lowercase(), b.to_ascii_lowercase());
                    if var.replace(' ', "") == probe {
                        return true;
                    }
                }
                SaveSignal::Current(elem) => {
                    let elem = elem.to_ascii_lowercase();
                    if inner_i.or(branch).is_some_and(|t| {
                        pattern_selects(&elem, t)
                            || flat_instance_path(&elem)
                                .is_some_and(|path| pattern_selects(path, t))
                    }) {
                        return true;
                    }
                }
                SaveSignal::DeviceParam { device, param } => {
                    if param.eq_ignore_ascii_case("I")
                        && inner_i
                            .or(branch)
                            .is_some_and(|name| device_param_selects(device, param, name, "I"))
                    {
                        return true;
                    }
                    let probe = var
                        .strip_prefix('@')
                        .and_then(|rest| rest.strip_suffix(']'))
                        .and_then(|rest| rest.split_once('['))
                        .or_else(|| {
                            var.strip_prefix("n(")
                                .and_then(|rest| rest.strip_suffix(')'))
                                .and_then(|rest| rest.rsplit_once(':'))
                        });
                    if probe.is_some_and(|(probed_device, probed_param)| {
                        device_param_selects(device, param, probed_device, probed_param)
                    }) {
                        return true;
                    }
                }
                SaveSignal::Raw(name) => {
                    let name = name.to_ascii_lowercase();
                    if pattern_selects(&name, &var)
                        || inner_v.is_some_and(|t| pattern_selects(&name, t))
                        || name.strip_suffix(":i").is_some_and(|device| {
                            inner_i
                                .or(branch)
                                .is_some_and(|t| pattern_selects(device, t))
                        })
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Whether a device-parameter save names `device`'s operating-point
    /// `param`: `@m1[gm]`, or a pattern such as `@*[id]` or `@**[*]`.
    /// Unlike [`Self::selects`], an empty set or `all` selects none: device
    /// quantities are kept only when asked for.
    pub fn selects_device_param(&self, device: &str, param: &str) -> bool {
        self.signals.iter().any(|signal| match signal {
            SaveSignal::DeviceParam {
                device: saved_device,
                param: saved_param,
            } => device_param_selects(saved_device, saved_param, device, param),
            _ => false,
        })
    }

    /// Whether a power save names `device`: `P(m1)` or Xyce's `W(m1)`, or a
    /// pattern such as `P(*)` or `P(**)`.
    pub fn selects_power(&self, device: &str) -> bool {
        let device = device.trim().to_ascii_lowercase();
        self.signals.iter().any(|signal| match signal {
            SaveSignal::Raw(name) => {
                power_save_pattern(name).is_some_and(|pattern| pattern_selects(&pattern, &device))
            }
            SaveSignal::DeviceParam {
                device: pattern,
                param,
            } => {
                param.eq_ignore_ascii_case("P")
                    && device_param_selects(pattern, param, &device, "P")
            }
            _ => false,
        })
    }

    /// Whether any save names a device's power.
    pub fn requests_power(&self) -> bool {
        self.signals.iter().any(|signal| match signal {
            SaveSignal::Raw(name) => power_save_pattern(name).is_some(),
            SaveSignal::DeviceParam { param, .. } => param.eq_ignore_ascii_case("P"),
            _ => false,
        })
    }

    /// Whether a bare/raw output vector name is selected by a raw save entry.
    ///
    /// This intentionally ignores typed probes such as `v(out)` and `i(v1)`.
    /// It is useful for non-voltage/non-current vectors that have their own
    /// type, such as XSPICE digital traces.
    pub fn selects_raw_name(&self, variable: &str) -> bool {
        if self.keeps_everything() {
            return true;
        }

        let var = variable.trim().to_ascii_lowercase();
        self.signals.iter().any(|signal| match signal {
            SaveSignal::All => true,
            SaveSignal::Raw(name) => pattern_selects(&name.to_ascii_lowercase(), &var),
            _ => false,
        })
    }
}

/// The hierarchical path behind ngspice's flat spelling of a subcircuit
/// device: `v.xlf.vdd` names the source `vdd` inside `xlf`, whose flattened
/// name here is `xlf.vdd`. `None` for any other spelling.
#[doc(hidden)]
pub fn flat_instance_path(name: &str) -> Option<&str> {
    let (letter, path) = name.split_once('.')?;
    let (_, device) = path.rsplit_once('.')?;
    (letter.len() == 1
        && device
            .get(..1)
            .is_some_and(|initial| initial.eq_ignore_ascii_case(letter)))
    .then_some(path)
}

/// Whether the save pattern `pattern` names `text`, in any case: `*` within
/// one level, `**` across them.
pub(crate) fn save_pattern_selects(pattern: &str, text: &str) -> bool {
    pattern_selects(&pattern.to_ascii_lowercase(), &text.to_ascii_lowercase())
}

/// The device pattern of a power save, `P(pattern)` or `W(pattern)`, in lower
/// case.
fn power_save_pattern(name: &str) -> Option<String> {
    let name = name.trim().to_ascii_lowercase();
    let inner = name
        .strip_prefix("p(")
        .or_else(|| name.strip_prefix("w("))?
        .strip_suffix(')')?
        .trim();
    (!inner.is_empty() && !inner.contains(',')).then(|| inner.to_owned())
}

/// Whether the device-parameter save `device[param]` names `probed_device`'s
/// `probed_param`, each side a pattern as [`pattern_selects`] reads it.
fn device_param_selects(
    device: &str,
    param: &str,
    probed_device: &str,
    probed_param: &str,
) -> bool {
    pattern_selects(
        &device.trim().to_ascii_lowercase(),
        &probed_device.trim().to_ascii_lowercase(),
    ) && pattern_selects(
        &param.trim().to_ascii_lowercase(),
        &probed_param.trim().to_ascii_lowercase(),
    )
}

/// Match a save selection against a vector name, honoring `*` wildcards.
///
/// Without a `*` this is plain equality. With one, `*` matches any run of
/// characters except the `.` hierarchy separator (Spectre `save` semantics),
/// so `x1.*` covers `x1.ntail` but not `x1.xb.nref`; `**` matches any run
/// across levels too, so `**` is every name at every level and `x1.**` every
/// name inside `X1`. Inputs are expected pre-lowercased by the caller.
fn pattern_selects(pattern: &str, text: &str) -> bool {
    // Xyce prints hierarchical nodes with ':', while RSpice's flattened
    // solution vectors use '.'. Treat the two separators as aliases at the
    // output-selection boundary so a deck's own .PRINT/.SAVE directives keep
    // selecting the canonical flattened signal.
    let pattern = canonical_hierarchy_separators(pattern);
    let text = canonical_hierarchy_separators(text);
    let pattern = pattern.as_ref();
    let text = text.as_ref();
    if !pattern.contains('*') {
        return pattern == text;
    }
    if pattern.contains("**") {
        return levels_pattern_selects(pattern.as_bytes(), text.as_bytes());
    }

    // Iterative glob with single-star backtracking; the star is forbidden
    // from swallowing '.' so wildcards stay within one hierarchy level.
    let (pattern, text) = (pattern.as_bytes(), text.as_bytes());
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == text[t] && pattern[p] != b'*') {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            if text[star_t] == b'.' {
                return false;
            }
            star = Some((star_p, star_t + 1));
            p = star_p + 1;
            t = star_t + 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

/// [`pattern_selects`] of a pattern holding `**`: each split a star may take
/// is tried in turn, a `*` stopping at a `.` and a `**` not.
fn levels_pattern_selects(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => {
            let (crosses, rest) = match rest.split_first() {
                Some((b'*', rest)) => (true, rest),
                _ => (false, rest),
            };
            for taken in 0..=text.len() {
                if levels_pattern_selects(rest, &text[taken..]) {
                    return true;
                }
                if !crosses && text.get(taken) == Some(&b'.') {
                    return false;
                }
            }
            false
        }
        Some((&byte, rest)) => {
            text.first() == Some(&byte) && levels_pattern_selects(rest, &text[1..])
        }
    }
}

fn canonical_hierarchy_separators(name: &str) -> std::borrow::Cow<'_, str> {
    if name.contains(':') {
        std::borrow::Cow::Owned(name.replace(':', "."))
    } else {
        std::borrow::Cow::Borrowed(name)
    }
}

#[cfg(test)]
mod save_set_tests {
    use super::*;

    #[test]
    fn hierarchical_colon_and_dot_names_select_each_other() {
        let saves = SaveSet {
            signals: vec![SaveSignal::Voltage("xtest:2".to_string())],
            ..SaveSet::default()
        };
        assert!(saves.selects("V(XTEST.2)"));
        assert!(saves.selects("V(XTEST:2)"));
    }

    #[test]
    fn ngspices_flat_device_name_selects_the_flattened_branch() {
        assert_eq!(flat_instance_path("v.xlf.vdd"), Some("xlf.vdd"));
        assert_eq!(flat_instance_path("v.x1.x2.v3"), Some("x1.x2.v3"));
        for other in ["vdd", "xlf.vdd", "r.xlf.vdd", "vd.xlf.vdd"] {
            assert_eq!(flat_instance_path(other), None, "{other}");
        }
        let saves = SaveSet {
            signals: vec![SaveSignal::Current("v.xlf.vdd".to_string())],
            ..SaveSet::default()
        };
        assert!(saves.selects("I(Xlf.VDD)"));
        assert!(saves.selects("xlf.vdd#branch"));
    }

    #[test]
    fn hierarchical_wildcard_does_not_cross_colon_separator() {
        assert!(pattern_selects("x1:*", "x1:out"));
        assert!(!pattern_selects("x1:*", "x1:inner:out"));
    }

    #[test]
    fn a_double_star_save_matches_across_levels() {
        for (pattern, text) in [
            ("**", "out"),
            ("**", "x1.x2.n3"),
            ("x1.**", "x1.x2.n3"),
            ("**.v*", "x1.x2.vdd"),
            ("**.*", "x1.x2.n3"),
            ("*.**", "x1.n3"),
        ] {
            assert!(pattern_selects(pattern, text), "{pattern} selects {text}");
        }
        for (pattern, text) in [
            ("x1.**", "x2.n3"),
            ("**.v*", "vdd"),
            ("**.*", "out"),
            ("*.**.v*", "x1.vdd"),
        ] {
            assert!(!pattern_selects(pattern, text), "{pattern} leaves {text}");
        }
        let saves = SaveSet {
            signals: vec![
                SaveSignal::Voltage("**".into()),
                SaveSignal::Current("**.v*".into()),
            ],
            ..SaveSet::default()
        };
        assert!(saves.selects("V(x1.x2.n3)"));
        assert!(saves.selects("I(x1.vdd)"));
        assert!(
            !saves.selects("I(r1)"),
            "a voltage pattern names no current"
        );
        assert!(!saves.selects("I(vdd)"));
        assert!(!saves.selects("I(x1.r1)"));
    }

    #[test]
    fn a_power_save_names_devices_by_pattern() {
        let saves = SaveSet {
            signals: vec![
                SaveSignal::Raw("P(*)".into()),
                SaveSignal::Raw("w(x1.**)".into()),
            ],
            ..SaveSet::default()
        };
        assert!(saves.requests_power());
        assert!(saves.selects_power("R1"));
        assert!(saves.selects_power("x1.x2.m3"));
        assert!(!saves.selects_power("x2.r1"));
        for other in ["P(a,b)", "P()", "power", "V(p)"] {
            let saves = SaveSet {
                signals: vec![SaveSignal::Raw(other.into())],
                ..SaveSet::default()
            };
            assert!(!saves.requests_power(), "{other}");
        }
    }

    #[test]
    fn a_device_parameter_save_takes_patterns_and_selects_only_what_it_names() {
        let saves = SaveSet {
            signals: vec![
                SaveSignal::DeviceParam {
                    device: "*".into(),
                    param: "id".into(),
                },
                SaveSignal::DeviceParam {
                    device: "X1.**".into(),
                    param: "*".into(),
                },
            ],
            ..SaveSet::default()
        };
        assert!(saves.selects_device_param("M1", "ID"));
        assert!(saves.selects_device_param("x1.x2.m3", "gm"));
        assert!(!saves.selects_device_param("M1", "gm"));
        assert!(!saves.selects_device_param("x2.m1", "id"));
        assert!(saves.selects("@m1[id]"));
        assert!(saves.selects("n(x1.m2:vth)"));
        assert!(!saves.selects("@m1[vth]"));
        assert!(!SaveSet::default().selects_device_param("m1", "id"));
        let all = SaveSet {
            signals: vec![SaveSignal::All],
            ..SaveSet::default()
        };
        assert!(!all.selects_device_param("m1", "id"));
    }

    #[test]
    fn frontend_save_overrides_apply_the_selected_ground_policy() {
        let mut saves = SaveSet {
            signals: vec![
                SaveSignal::Voltage("GND!".into()),
                SaveSignal::VoltageDiff("out".into(), "GROUND".into()),
                SaveSignal::Raw("V(GND)+V(GROUND)".into()),
            ],
            ..SaveSet::default()
        };

        saves.apply_ground_policy(super::super::GroundPolicy::XyceReplace);

        assert_eq!(saves.signals[0], SaveSignal::Voltage("0".into()));
        assert_eq!(
            saves.signals[1],
            SaveSignal::VoltageDiff("out".into(), "0".into())
        );
        assert_eq!(saves.signals[2], SaveSignal::Raw("V(0)+V(0)".into()));
    }
}

//======================================================================// XSPICE Port Types
//======================================================================
/// XSPICE port connection specification
///
/// XSPICE uses bracket syntax to distinguish port types. This enum captures
/// the various connection types supported by XSPICE code models.
///
/// # Examples
/// ```text
/// A1 in out gain              ; 'in' and 'out' are analog nodes
/// A2 [clk] [d] [q] d_dff      ; [clk], [d], [q] are digital ports
/// A3 [a b c] [y] d_and        ; [a b c] is a digital vector
/// A4 %vd[n+ n-] out gain      ; differential voltage input
/// A5 %g out model             ; single-ended conductance terminal
/// A6 %gd[n+ n-] out model     ; differential conductance terminal
/// A7 %vnam vsrc out model     ; named voltage-source branch-current input
/// A8 %i out model             ; single-ended current terminal
/// A9 %h[winding] model        ; single-ended hybrid terminal
/// A10 %hd[core+ core-] model  ; differential hybrid terminal
/// A11 null out d_source       ; null = unconnected
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XspiceDigitalNode {
    pub name: String,
    pub inverted: bool,
}

impl XspiceDigitalNode {
    pub fn new(name: impl Into<String>, inverted: bool) -> Self {
        Self {
            name: name.into(),
            inverted,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum XspicePort {
    /// Single analog node (voltage or current)
    /// Syntax: `nodename`
    Analog(String),

    /// Explicit single-ended voltage node.
    /// Syntax: `%v node` or `%v(node)`
    ExplicitVoltage(String),

    /// Single digital node (12-state logic)
    /// Syntax: `[nodename]`
    Digital(String),

    /// Explicitly typed single digital node.
    /// Syntax: `%d nodename`
    ExplicitDigital(String),

    /// Single inverted digital node
    /// Syntax: `[~nodename]`
    DigitalInverted(String),

    /// Vector of analog nodes
    /// Syntax: `(n1 n2 n3)` (uncommon)
    AnalogVector(Vec<String>),

    /// Vector of digital nodes
    /// Syntax: `[n1 n2 n3]`
    DigitalVector(Vec<String>),

    /// Vector of digital nodes with one or more inverted entries.
    /// Syntax: `[n1 ~n2 n3]`
    DigitalVectorMixed(Vec<XspiceDigitalNode>),

    /// Single-ended conductance terminal
    /// Syntax: `%g node` or `%g(node)`
    Conductance(String),

    /// Single-ended current terminal.
    ///
    /// On input ports, ngspice interprets `%i name` as a named branch current.
    /// On output ports, it interprets `name` as a node with ground as the
    /// reference terminal.
    /// Syntax: `%i name` or `%i(name)`
    Current(String),

    /// Named voltage-source current input
    /// Syntax: `%vnam vsource_name`
    VoltageName(String),

    /// Differential voltage input/output
    /// Syntax: `%vd[n+ n-]` or `%vd(n+ n-)`
    DifferentialVoltage { pos: String, neg: String },

    /// Differential current input/output
    /// Syntax: `%id[n+ n-]` or `%id(n+ n-)`
    DifferentialCurrent { pos: String, neg: String },

    /// Differential conductance terminal pair
    /// Syntax: `%gd[n+ n-]`, `%gd(n+ n-)`, or `%gd n+ n-`
    DifferentialConductance { pos: String, neg: String },

    /// Single-ended hybrid terminal.
    /// Syntax: `%h node` or `%h(node)`
    Hybrid(String),

    /// Differential hybrid terminal pair.
    /// Syntax: `%hd[n+ n-]`, `%hd(n+ n-)`, or `%hd n+ n-`
    DifferentialHybrid { pos: String, neg: String },

    /// Null connection (unconnected port)
    /// Syntax: `null` or `[]`
    Null,
}

impl XspicePort {
    /// Create a single analog port
    pub fn analog(node: impl Into<String>) -> Self {
        XspicePort::Analog(node.into())
    }

    /// Create a single digital port
    pub fn digital(node: impl Into<String>) -> Self {
        XspicePort::Digital(node.into())
    }

    /// Check if this is an analog port
    pub fn is_analog(&self) -> bool {
        matches!(
            self,
            XspicePort::Analog(_)
                | XspicePort::ExplicitVoltage(_)
                | XspicePort::AnalogVector(_)
                | XspicePort::Conductance(_)
                | XspicePort::Current(_)
                | XspicePort::VoltageName(_)
                | XspicePort::DifferentialVoltage { .. }
                | XspicePort::DifferentialCurrent { .. }
                | XspicePort::DifferentialConductance { .. }
                | XspicePort::Hybrid(_)
                | XspicePort::DifferentialHybrid { .. }
        )
    }

    /// Check if this is a digital port
    pub fn is_digital(&self) -> bool {
        matches!(
            self,
            XspicePort::Digital(_)
                | XspicePort::ExplicitDigital(_)
                | XspicePort::DigitalInverted(_)
                | XspicePort::DigitalVector(_)
                | XspicePort::DigitalVectorMixed(_)
        )
    }

    /// Check if this is a null connection
    pub fn is_null(&self) -> bool {
        matches!(self, XspicePort::Null)
    }

    /// Get all node names referenced by this port
    pub fn node_names(&self) -> Vec<&str> {
        match self {
            XspicePort::Analog(n)
            | XspicePort::ExplicitVoltage(n)
            | XspicePort::Digital(n)
            | XspicePort::ExplicitDigital(n)
            | XspicePort::DigitalInverted(n)
            | XspicePort::Conductance(n)
            | XspicePort::Current(n)
            | XspicePort::Hybrid(n) => vec![n.as_str()],
            XspicePort::VoltageName(_) => vec![],
            XspicePort::AnalogVector(v) | XspicePort::DigitalVector(v) => {
                v.iter().map(|s| s.as_str()).collect()
            }
            XspicePort::DigitalVectorMixed(v) => v.iter().map(|node| node.name.as_str()).collect(),
            XspicePort::DifferentialVoltage { pos, neg }
            | XspicePort::DifferentialCurrent { pos, neg }
            | XspicePort::DifferentialConductance { pos, neg }
            | XspicePort::DifferentialHybrid { pos, neg } => {
                vec![pos.as_str(), neg.as_str()]
            }
            XspicePort::Null => vec![],
        }
    }
}

//======================================================================// Transistor Types
//======================================================================
/// BJT transistor type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BjtType {
    Npn,
    Pnp,
}

/// MOSFET type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MosType {
    Nmos,
    Pmos,
}

/// JFET type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JfetType {
    Njf,
    Pjf,
}

/// MESFET transistor type (GaAs)
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum MesfetType {
    #[default]
    Nmf, // N-channel MESFET
    Pmf, // P-channel MESFET
}

/// An outer source of a nested `.DC` sweep: the second source, or one
/// beyond it.
#[derive(Debug, Clone)]
pub struct DcSecondSweep {
    pub source: String,
    pub start: Value,
    pub stop: Value,
    pub step: Value,
    pub mode: DcSweepMode,
}

impl DcSecondSweep {
    pub fn linear(source: String, start: Value, stop: Value, step: Value) -> Self {
        Self {
            source,
            start,
            stop,
            step,
            mode: DcSweepMode::Linear,
        }
    }

    pub fn spec(&self) -> DcSweepSpec {
        DcSweepSpec {
            start: self.start,
            stop: self.stop,
            step: self.step,
            mode: self.mode.clone(),
            restart: false,
        }
    }

    /// A `.DC` card's outer sources, nearest the first source first: its
    /// second source, then every further one.
    pub fn nested(sweep2: Option<&Self>, further: &[Self]) -> Vec<Self> {
        sweep2.into_iter().chain(further).cloned().collect()
    }
}

/// DC sweep value generation mode.
#[derive(Debug, Clone, PartialEq)]
pub enum DcSweepMode {
    /// Classic SPICE linear sweep: start, stop, increment.
    Linear,
    /// Explicit value list, in source order.
    List(Vec<Value>),
    /// Logarithmic decade sweep with N points per decade.
    Decade { points_per_decade: usize },
    /// Logarithmic octave sweep with N points per octave.
    Octave { points_per_octave: usize },
}

/// Value specification for one `.DC` sweep variable.
#[derive(Debug, Clone, PartialEq)]
pub struct DcSweepSpec {
    pub start: Value,
    pub stop: Value,
    pub step: Value,
    pub mode: DcSweepMode,
    /// `RESTART=YES`: every point is an independent operating point, solved
    /// afresh from the deck's initial state. The default (`NO`) continues
    /// each point from the previous one's accepted state, analog seed and
    /// held discrete state alike, so hysteresis follows sweep order.
    pub restart: bool,
}

impl DcSweepSpec {
    pub fn linear(start: Value, stop: Value, step: Value) -> Self {
        Self {
            start,
            stop,
            step,
            mode: DcSweepMode::Linear,
            restart: false,
        }
    }

    pub fn list(values: Vec<Value>) -> Self {
        let start = values.first().copied().unwrap_or(0.0);
        let stop = values.last().copied().unwrap_or(start);
        Self {
            start,
            stop,
            step: 0.0,
            mode: DcSweepMode::List(values),
            restart: false,
        }
    }

    pub fn decade(start: Value, stop: Value, points_per_decade: usize) -> Self {
        Self {
            start,
            stop,
            step: points_per_decade as Value,
            mode: DcSweepMode::Decade { points_per_decade },
            restart: false,
        }
    }

    pub fn octave(start: Value, stop: Value, points_per_octave: usize) -> Self {
        Self {
            start,
            stop,
            step: points_per_octave as Value,
            mode: DcSweepMode::Octave { points_per_octave },
            restart: false,
        }
    }

    pub fn points(&self) -> Vec<Value> {
        if let DcSweepMode::List(values) = &self.mode {
            return if values.iter().all(|value| value.is_finite()) {
                values.clone()
            } else {
                Vec::new()
            };
        }
        self.points_controlled(
            crate::resource::ResourceLimits::default().max_result_values,
            false,
            &NoAbort,
        )
        .unwrap_or_default()
    }

    pub fn points_bounded_with_abort(
        &self,
        max_points: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SweepPointGenerationError> {
        self.points_controlled(max_points, true, abort)
    }

    fn points_controlled(
        &self,
        max_points: usize,
        reject_limit: bool,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SweepPointGenerationError> {
        self.mode.generate(
            self.start,
            self.stop,
            self.step,
            max_points,
            reject_limit,
            abort,
        )
    }
}

impl DcSweepMode {
    /// Count exactly the points the solver can materialize. This walks the
    /// same endpoint, spacing, resource-limit and cancellation checks without
    /// copying explicit lists or retaining generated coordinates.
    pub fn point_count_bounded_with_abort(
        &self,
        start: Value,
        stop: Value,
        step: Value,
        max_points: usize,
        abort: &dyn AbortSignal,
    ) -> Result<usize, SweepPointGenerationError> {
        self.generate::<PointCount>(start, stop, step, max_points, true, abort)
            .map(|points| points.count)
    }

    fn generate<S: SweepSink>(
        &self,
        start: Value,
        stop: Value,
        step: Value,
        max_points: usize,
        reject_limit: bool,
        abort: &dyn AbortSignal,
    ) -> Result<S, SweepPointGenerationError> {
        match self {
            DcSweepMode::Linear => {
                linear_sweep_points_controlled(start, stop, step, max_points, reject_limit, abort)
            }
            DcSweepMode::List(values) => {
                copy_sweep_values_controlled(values, max_points, reject_limit, abort)
            }
            DcSweepMode::Decade { points_per_decade } => logarithmic_sweep_points_controlled(
                start,
                stop,
                *points_per_decade,
                10.0,
                max_points,
                reject_limit,
                abort,
            ),
            DcSweepMode::Octave { points_per_octave } => logarithmic_sweep_points_controlled(
                start,
                stop,
                *points_per_octave,
                2.0,
                max_points,
                reject_limit,
                abort,
            ),
        }
    }
}

/// A count needs only its predecessor for spacing validation.
trait SweepSink: Default {
    fn with_capacity(capacity: usize) -> Self;
    fn previous(&self) -> Option<Value>;
    fn push(&mut self, value: Value);

    fn single(value: Value) -> Self {
        let mut points = Self::with_capacity(1);
        points.push(value);
        points
    }
}

impl SweepSink for Vec<Value> {
    fn with_capacity(capacity: usize) -> Self {
        Vec::with_capacity(capacity)
    }
    fn previous(&self) -> Option<Value> {
        self.last().copied()
    }
    fn push(&mut self, value: Value) {
        Vec::push(self, value);
    }
}

#[derive(Default)]
struct PointCount {
    count: usize,
    previous: Option<Value>,
}

impl SweepSink for PointCount {
    fn with_capacity(_: usize) -> Self {
        Self::default()
    }
    fn previous(&self) -> Option<Value> {
        self.previous
    }
    fn push(&mut self, value: Value) {
        self.previous = Some(value);
        self.count += 1;
    }
}

/// Failure while materializing a bounded sweep grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SweepPointGenerationError {
    /// The caller's cooperative cancellation signal fired.
    #[error("sweep point generation was aborted")]
    Aborted,
    /// The requested grid does not fit the caller's explicit resource limit.
    #[error("sweep requires at least {requested} points, exceeding the {limit}-point limit")]
    LimitExceeded { requested: usize, limit: usize },
    /// Generated points would repeat or leave the finite authored range.
    #[error(
        "sweep spacing cannot be represented as distinct finite values within the requested range"
    )]
    UnrepresentableSpacing,
}

impl SweepPointGenerationError {
    /// Hand the failure's fields to the constructor of its own name.
    ///
    /// Each sweep consumer converts the failure into its own error; the match
    /// is exhaustive only here, so a failure added later fails to compile
    /// until it is named, and then each conversion until it says what the
    /// failure becomes.
    #[doc(hidden)]
    pub fn fold<T>(
        self,
        aborted: impl FnOnce() -> T,
        limit_exceeded: impl FnOnce(usize, usize) -> T,
        unrepresentable_spacing: impl FnOnce() -> T,
    ) -> T {
        match self {
            Self::Aborted => aborted(),
            Self::LimitExceeded { requested, limit } => limit_exceeded(requested, limit),
            Self::UnrepresentableSpacing => unrepresentable_spacing(),
        }
    }
}

fn poll_sweep_abort(
    abort: &dyn AbortSignal,
    index: usize,
) -> Result<(), SweepPointGenerationError> {
    if index.is_multiple_of(64) && abort.is_aborted() {
        Err(SweepPointGenerationError::Aborted)
    } else {
        Ok(())
    }
}

fn copy_sweep_values_controlled<S: SweepSink>(
    values: &[Value],
    max_values: usize,
    reject_limit: bool,
    abort: &dyn AbortSignal,
) -> Result<S, SweepPointGenerationError> {
    if reject_limit && values.len() > max_values {
        return Err(SweepPointGenerationError::LimitExceeded {
            requested: values.len(),
            limit: max_values,
        });
    }
    let retained = values.len().min(max_values);
    let mut result = S::with_capacity(retained);
    for (index, value) in values.iter().take(retained).copied().enumerate() {
        poll_sweep_abort(abort, index)?;
        if !value.is_finite() {
            return Ok(S::default());
        }
        result.push(value);
    }
    Ok(result)
}

fn linear_sweep_points_controlled<S: SweepSink>(
    start: Value,
    stop: Value,
    step: Value,
    max_points: usize,
    reject_limit: bool,
    abort: &dyn AbortSignal,
) -> Result<S, SweepPointGenerationError> {
    if !start.is_finite() || !stop.is_finite() || !step.is_finite() || step == 0.0 {
        return Ok(S::default());
    }
    if (stop > start && step < 0.0) || (stop < start && step > 0.0) {
        return if max_points == 0 && reject_limit {
            Err(SweepPointGenerationError::LimitExceeded {
                requested: 1,
                limit: 0,
            })
        } else {
            Ok(S::single(start))
        };
    }

    let mut points = S::default();
    let eps = (step.abs() * 1e-9).max(f64::EPSILON * start.abs().max(stop.abs()));
    let mut point_index = 0usize;

    let done = |x: Value| -> bool {
        if !x.is_finite() {
            return true;
        }
        if step > 0.0 {
            x > stop && x - stop > eps
        } else {
            x < stop && stop - x > eps
        }
    };

    loop {
        poll_sweep_abort(abort, point_index)?;
        let value = start + step * point_index as Value;
        // A finite point can survive cancellation even when step * index
        // alone overflows, as in -MAX, 0, MAX. Fuse only that recovery path
        // to preserve ordinary grids' established rounding behavior.
        let value = if value.is_finite() {
            value
        } else {
            step.mul_add(point_index as Value, start)
        };
        if done(value) {
            break;
        }

        // Never replace the authored start with a nearby stop. Test progress
        // before snapping so sub-ULP increments cannot manufacture a grid.
        if points.previous().is_some_and(|previous| {
            if step > 0.0 {
                value <= previous
            } else {
                value >= previous
            }
        }) {
            return Err(SweepPointGenerationError::UnrepresentableSpacing);
        }
        let snapped_to_stop = value == stop || (point_index != 0 && (value - stop).abs() <= eps);
        if point_index >= max_points {
            if reject_limit {
                return Err(SweepPointGenerationError::LimitExceeded {
                    requested: point_index.saturating_add(1),
                    limit: max_points,
                });
            }
            break;
        }
        points.push(if snapped_to_stop { stop } else { value });
        point_index += 1;
        if snapped_to_stop {
            break;
        }
    }

    if points.previous().is_none() {
        points.push(start);
    }

    Ok(points)
}

fn logarithmic_sweep_points_controlled<S: SweepSink>(
    start: Value,
    stop: Value,
    points_per_interval: usize,
    base: Value,
    max_points: usize,
    reject_limit: bool,
    abort: &dyn AbortSignal,
) -> Result<S, SweepPointGenerationError> {
    if !start.is_finite()
        || !stop.is_finite()
        || start <= 0.0
        || stop <= 0.0
        || points_per_interval == 0
    {
        return Ok(S::default());
    }

    if start > stop {
        return if max_points == 0 && reject_limit {
            Err(SweepPointGenerationError::LimitExceeded {
                requested: 1,
                limit: 0,
            })
        } else {
            Ok(S::single(start))
        };
    }

    let multiplier = base.powf(1.0 / points_per_interval as Value);
    let span = if (base - 10.0).abs() <= Value::EPSILON {
        (stop.log10() - start.log10()).abs()
    } else {
        (stop.ln() - start.ln()).abs() / base.ln()
    };
    let raw_count = span * points_per_interval as Value + 1.0;
    let boundary_epsilon = 64.0 * Value::EPSILON * raw_count.abs().max(1.0);
    let requested = (raw_count + boundary_epsilon).floor() as usize;
    let requested = requested.max(1);
    if reject_limit && requested > max_points {
        return Err(SweepPointGenerationError::LimitExceeded {
            requested,
            limit: max_points,
        });
    }
    let count = requested.min(max_points);
    let mut points = S::with_capacity(count);
    for index in 0..count {
        poll_sweep_abort(abort, index)?;
        let factor = i32::try_from(index)
            .map(|index| multiplier.powi(index))
            .unwrap_or_else(|_| multiplier.powf(index as Value));
        let value = start * factor;
        // The ratio can overflow even though both endpoints and the final
        // point are representable (for example 1e-300 through 1e300).
        let value = if index == 0 {
            start
        } else if (index as Value - (raw_count - 1.0)).abs() <= boundary_epsilon {
            stop
        } else if value.is_finite() && value > 0.0 {
            value
        } else {
            base.powf(start.log(base) + index as Value / points_per_interval as Value)
        };
        if !value.is_finite()
            || value < start
            || value > stop
            || points.previous().is_some_and(|previous| value <= previous)
        {
            return Err(SweepPointGenerationError::UnrepresentableSpacing);
        }
        points.push(value);
    }
    Ok(points)
}

//======================================================================// Source Specifications
//======================================================================
/// RF source metadata, including the physical impedance used in every analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceRfPort {
    /// Port number as specified by `portnum`/`port`, 1-indexed.
    pub portnum: usize,
    /// Reference impedance in ohms. Ngspice defaults this to 50 ohms when
    /// `portnum` is present and `z0` is omitted.
    pub z0: Value,
    /// Optional RF power annotation used by ngspice's RF source path.
    pub power: Option<Value>,
    /// Optional RF source frequency annotation.
    pub frequency: Option<Value>,
    /// Optional RF source phase annotation in degrees.
    pub phase: Option<Value>,
    /// Node the port's reference plane sits at, when the source reaches it
    /// through a real reference-impedance resistor instead of driving it
    /// directly.
    ///
    /// Concise ngspice annotations have none; construction lowers their Z0 to
    /// an owned series resistor. Lowered copies retain this annotation and
    /// its ngspice power convention; port discovery follows the owned helper
    /// back to the reference plane. An authored `P` element records its plane
    /// here and uses the available-power convention below.
    pub reference_plane: Option<String>,
}

impl SourceRfPort {
    /// Power a port drives when it declares a drive without saying how much:
    /// 1 mW, which is 0 dBm (ngspice `vsrctemp.c`).
    pub const DEFAULT_DRIVE_POWER: Value = 1.0e-3;

    /// Frequency a port drives at when it declares a drive without naming one.
    pub const DEFAULT_DRIVE_FREQUENCY: Value = 1.0e9;

    /// The port's large-signal drive at `time`, or `None` if it declares none.
    ///
    /// A port that names neither a power nor a frequency is a measurement
    /// reference only, so its generator keeps whatever waveform it was given
    /// behind the physical Z0. Naming either one turns it into a
    /// generator, and the other then takes its default. This is the same rule
    /// ngspice applies by setting the source's function type to `PORT` from
    /// `PWR` and `FREQ` alone.
    ///
    /// The two port spellings retain different power conventions. A `P`
    /// element's `power` is the
    /// *available* power a matched load actually receives -- `P = E^2/(8 Z0)`,
    /// so `E = sqrt(8 P Z0)`. That is what a port means in ADS and Spectre, and
    /// what the schematic RF Port authors. An ngspice `portnum=` annotation
    /// uses ngspice's `sqrt(4 P Z0)` generator EMF (`vsrctemp.c`). Both have
    /// physical series impedance, so the latter supplies P/2 to a matched load.
    /// Keep that imported convention explicit instead of changing its drive
    /// amplitude when lowering the source topology.
    ///
    /// One deliberate divergence: ngspice converts `phase` to radians and then
    /// never reads it, so its ports always start at a cosine peak. A port phase
    /// that silently does nothing is a defect rather than a specification, and
    /// every commercial RF tool means by it what is applied here.
    #[must_use]
    pub fn drive_at(&self, time: Value) -> Option<Value> {
        let (amplitude, frequency, phase) = self.drive_tone()?;
        Some(amplitude * (std::f64::consts::TAU * frequency * time + phase).cos())
    }

    /// The port's drive as the cosine-reference tone
    /// `(peak amplitude, frequency in Hz, phase in radians)`, or `None` if the
    /// port declares no drive.
    ///
    /// Harmonic balance needs the tone rather than a sample of it, and deriving
    /// it separately would be two statements of the same physics waiting to
    /// disagree. The phasor convention is already cosine-referenced, so unlike
    /// a SIN waveform this needs no quarter-turn correction to become one.
    #[must_use]
    pub fn drive_tone(&self) -> Option<(Value, Value, Value)> {
        if self.power.is_none() && self.frequency.is_none() {
            return None;
        }
        let power = self.power.unwrap_or(Self::DEFAULT_DRIVE_POWER);
        let frequency = self.frequency.unwrap_or(Self::DEFAULT_DRIVE_FREQUENCY);
        let watts_to_volts_squared = if self.reference_plane.is_some() {
            8.0
        } else {
            4.0
        };
        let amplitude = (watts_to_volts_squared * power * self.z0).sqrt();
        let phase = self.phase.unwrap_or(0.0).to_radians();
        Some((amplitude, frequency, phase))
    }
}

/// One independent-source excitation used by small-signal Volterra
/// distortion analysis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SourceDistortionTone {
    /// Sinusoidal peak magnitude in volts or amperes.
    pub magnitude: Value,
    /// Sinusoidal phase in radians.
    pub phase: Value,
}

/// Timing policy that stays with the card when a library uses a different
/// input profile from the surrounding transient.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PulseTimingRule {
    /// Resolve authored durations under the analysis dialect.
    #[default]
    Dialect,
    /// QSPICE resolves authored zero edges against the transient stop time.
    Qspice,
}

/// How a bounded SIN source ends under its own input profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SinTimingRule {
    /// A negative frequency reverses phase. Damping continues after the burst.
    #[default]
    Dialect,
    /// Use the signed frequency to end the burst. Only the phase stops.
    Qspice,
    /// Use the signed frequency and hold both the final phase and envelope.
    Ltspice,
}

/// Timing policy for a six-field EXP card, including cards from libraries
/// whose input profile differs from the surrounding analysis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExpTimingRule {
    /// Use the analysis dialect and its source defaults.
    #[default]
    Dialect,
    /// QSPICE measures the second delay from the first onset.
    Qspice,
    /// LTspice can start a positive absolute fall before the rise.
    Ltspice,
}

impl ExpTimingRule {
    /// First active clock after resolving the card's two delays.
    pub fn first_edge(self, rise: Value, fall: Value) -> Value {
        if self == Self::Ltspice && fall > 0.0 {
            rise.min(fall)
        } else {
            rise
        }
    }

    /// Keep the legacy authored TD2 clock under the analysis dialect.
    /// Explicit profiles schedule only an active fall.
    pub fn schedules_fall(self, rise: Value, fall: Value) -> bool {
        fall.is_finite() && (self == Self::Dialect || fall >= self.first_edge(rise, fall))
    }
}

/// Source specification (DC, AC, or transient waveforms)
#[derive(Debug, Clone)]
pub enum SourceSpec {
    /// A source with one or both ngspice-compatible `DISTOF1`/`DISTOF2`
    /// small-signal distortion excitations. The wrapped source retains its
    /// independent DC, AC, transient, and RF-port behavior.
    Distortion {
        inner: Box<SourceSpec>,
        f1: Option<SourceDistortionTone>,
        f2: Option<SourceDistortionTone>,
    },

    /// A source with ngspice RF-port annotations. The wrapped source keeps
    /// ordinary DC/AC/transient electrical behavior.
    RfPort {
        inner: Box<SourceSpec>,
        port: SourceRfPort,
    },

    /// DC value
    Dc(Value),

    /// AC magnitude and phase
    Ac { magnitude: Value, phase: Value },

    /// Combined DC and AC specification (common SPICE syntax: `DC x AC y [phase]`)
    DcAc {
        dc_value: Value,
        ac_magnitude: Value,
        ac_phase: Value,
    },

    /// Combined DC operating value and transient waveform specification
    /// (common SPICE syntax: `DC x PULSE(...)`, `DC x PWL(...)`, etc).
    ///
    /// The explicit `dc_value` is used for operating point / DC analyses,
    /// while `transient` drives time-domain evaluation.
    DcTransient {
        dc_value: Value,
        transient: Box<SourceSpec>,
    },

    /// AC excitation and transient waveform with no explicit DC value.
    /// Operating-point analysis uses the waveform's initial value.
    AcTransient {
        ac_magnitude: Value,
        ac_phase: Value,
        transient: Box<SourceSpec>,
    },

    /// Combined DC, AC, and transient specification.
    ///
    /// Common in ngspice decks where one source drives:
    /// - DC operating point (`dc_value`)
    /// - AC small-signal excitation (`ac_magnitude`, `ac_phase`)
    /// - Time-domain excitation (`transient`)
    DcAcTransient {
        dc_value: Value,
        ac_magnitude: Value,
        ac_phase: Value,
        transient: Box<SourceSpec>,
    },

    /// Pulse source: PULSE(v1 v2 td tr tf pw per np)
    Pulse {
        v1: Value,
        v2: Value,
        delay: Value,
        rise: Value,
        fall: Value,
        width: Value,
        period: Value,
        /// How many periods the waveform runs for; zero means unbounded.
        ///
        /// The eighth PULSE argument is ngspice's `NP` extension
        /// (vsrcload.c): after `NP * PER` the source holds `v1` for the rest
        /// of the run. ngspice reads the same argument as a phase in degrees
        /// only under `set ngbehavior=xs`, which is not the mode these decks
        /// or the checked-in oracles are produced in.
        pulse_count: Value,
        width_defaults_to_zero: bool,
        /// How to interpret the authored timing values during analysis.
        timing_rule: PulseTimingRule,
    },

    /// Sinusoidal source: SIN(vo va freq td theta phase [ncycles])
    Sin {
        offset: Value,
        amplitude: Value,
        frequency: Value,
        delay: Value,
        damping: Value,
        phase: Value,
        /// Number of cycles before the phase stops. A missing or nonpositive
        /// count leaves the carrier running.
        cycles: Option<Value>,
        /// How to interpret the cycle count and damping at the burst end.
        timing_rule: SinTimingRule,
    },

    /// Sine source of several tones:
    /// `SIN(VO VA FREQ TD THETA PHASE) TONE(VA2 FREQ2 PHASE2) ...`.
    MultiTone(super::MultiTone),

    /// Piecewise linear source: PWL(t1 v1 t2 v2 ...) [TD=delay] [R=repeat_time]
    Pwl {
        points: Vec<(Value, Value)>,
        /// Delay that shifts the table. Before it the source holds the first
        /// point's value, as QSPICE and ngspice run it, and the operating
        /// point takes that value; under the Xyce dialect it is 0 until then.
        delay: Value,
        /// Optional source-time knot where repetition starts after the last
        /// point. `R=0` repeats the whole waveform.
        repeat_from: Option<Value>,
    },

    /// Piecewise linear source from external file: PWL FILE="filename", or
    /// LTspice's `WAVEFILE="filename" [CHAN=n]`.
    /// Supports CSV (time,value columns) and WAV audio files
    PwlFile {
        /// Path to the data file (CSV or WAV)
        path: String,
        /// Time scaling factor (default 1.0)
        time_scale: Value,
        /// Value scaling factor (default 1.0)  
        value_scale: Value,
        /// Time offset (default 0.0)
        time_offset: Value,
        /// Value offset (default 0.0)
        value_offset: Value,
        /// Delay that shifts the file's waveform. Before it the source holds
        /// the waveform's first value, as QSPICE runs it, and the operating
        /// point takes that value; under the Xyce dialect it is 0 until then.
        delay: Value,
        /// Optional source-time knot where repetition starts after the last
        /// point. `R=0` repeats the whole waveform.
        repeat_from: Option<Value>,
        /// `Some(n)`: the file is a WAV file played from its channel `n`,
        /// counted from 0, as a `WAVEFILE=` source's `CHAN=n` reads it.
        /// `None`: the extension says what the file holds, and a `.wav`
        /// file plays its first channel.
        wav_channel: Option<u16>,
        /// How to resolve authored table times, including in a library
        /// whose profile differs from the surrounding deck.
        data_rule: super::PwlDataRule,
    },

    /// Xyce/HSPICE digital pattern source: PAT(VHI VLO TD TR TF TSAMPLE DATA [R=n]).
    Pat {
        /// High output level.
        vhi: Value,
        /// Low output level.
        vlo: Value,
        /// Time delay. Xyce permits negative values.
        delay: Value,
        /// Rising edge duration.
        rise: Value,
        /// Falling edge duration.
        fall: Value,
        /// Bit sample interval.
        sample: Value,
        /// Pattern bits including the leading B marker, e.g. B1010.
        data: super::PatData,
        /// Number of repeated cycles after the first pattern. -1 repeats forever.
        repeat_count: i32,
    },

    /// Exponential source: EXP(v1 v2 td1 tau1 td2 tau2)
    Exp {
        v1: Value,
        v2: Value,
        td1: Value,
        tau1: Value,
        td2: Value,
        tau2: Value,
        timing_rule: ExpTimingRule,
    },

    /// `EXP` with a seventh value, which repeats it.
    ExpTrain(super::ExpTrain),

    /// Pseudo-random bit sequence: HSPICE's
    /// `LFSR(vlow vhigh tdelay trise tfall rate seed [taps])`, Spectre's
    /// `type=prbs`.
    Prbs(super::Prbs),

    /// Single-frequency FM source: SFFM(VO VA FC MDI FM TD PHASEM PHASEC)
    ///
    /// `v(t) = VO + VA*sin(2*pi*FC*t + MDI*sin(2*pi*FM*t))` from `t = 0`, as
    /// QSPICE, LTspice and Xyce read it. The ngspice dialect alone reads TD
    /// and the phases, as
    /// `VO + VA*sin(2*pi*FC*(t-TD) + PHASEC + MDI*sin(2*pi*FM*(t-TD) + PHASEM))`
    /// for `t > TD`, and exactly 0 before (vsrcload.c).
    /// Omitted `carrier_freq`/`signal_freq` are stored as NaN and resolved
    /// against the active transient's stop time at evaluation.
    Sffm {
        /// VO: output offset
        offset: Value,
        /// VA: carrier amplitude
        amplitude: Value,
        /// FC: carrier frequency in Hz (NaN/0 = 1/tstop; 5/tstop in the
        /// ngspice dialect)
        carrier_freq: Value,
        /// MDI: modulation index (NaN = none). The ngspice dialect defaults it
        /// to 90 and limits it: values above `FC/FM` land on `FC/FM` — even
        /// when FM < 0 makes it negative — else negative values land on 0
        modulation_index: Value,
        /// FM: signal (modulating) frequency in Hz (NaN/0 = 1/tstop; 500/tstop
        /// in the ngspice dialect)
        signal_freq: Value,
        /// TD: delay before the waveform starts (ngspice dialect only)
        delay: Value,
        /// PHASEM: modulation phase in degrees (ngspice dialect only)
        phase_modulation: Value,
        /// PHASEC: carrier phase in degrees (ngspice dialect only)
        phase_carrier: Value,
    },

    /// Amplitude-modulation source: AM(VO VMO VMA FM FC TD PHASEM PHASEC)
    ///
    /// `v(t) = VO + (VMO + VMA*sin(2*pi*FM*(t-TD) + PHASEM)) * sin(2*pi*FC*(t-TD) + PHASEC)`
    /// for `t > TD`, and exactly 0 before (ngspice vsrcload.c semantics).
    /// Omitted `modulating_freq`/`carrier_freq` are stored as NaN and
    /// resolved against the active transient's stop time at evaluation.
    Am {
        /// VO: overall output offset
        offset: Value,
        /// VMO: modulation offset
        modulation_offset: Value,
        /// VMA: modulation amplitude (ngspice default 1)
        modulation_amplitude: Value,
        /// FM: modulating frequency in Hz (NaN = ngspice default 5/tstop)
        modulating_freq: Value,
        /// FC: carrier frequency in Hz (NaN = ngspice default 500/tstop)
        carrier_freq: Value,
        /// TD: delay before the waveform starts
        delay: Value,
        /// PHASEM: modulation phase in degrees
        phase_modulation: Value,
        /// PHASEC: carrier phase in degrees
        phase_carrier: Value,
    },

    /// Transient noise source: TRNOISE(NA NT NALPHA NAMP)
    ///
    /// Gaussian white noise of RMS amplitude `NA` sampled every `NT`
    /// seconds, plus 1/f^NALPHA noise of amplitude `NAMP` (Kasdin
    /// fractional-integration filter, matching ngspice's trnoise). The
    /// transient front end expands this spec into a seeded, deterministic
    /// PWL sample train after hierarchy elaboration. Noise starts at zero;
    /// an explicit DC annotation offsets the complete waveform.
    TrNoise {
        /// NA: white-noise RMS amplitude (V or A). 0 disables.
        na: Value,
        /// NT: sample interval (s). Must be > 0 when white or flicker noise is active.
        nt: Value,
        /// NALPHA: 1/f exponent, 0 <= alpha < 2. Zero disables flicker noise.
        nalpha: Value,
        /// NAMP: 1/f^alpha amplitude. 0 disables flicker.
        namp: Value,
        /// RTSAM: random-telegraph signal amplitude. 0 disables RTS noise.
        rts_amplitude: Value,
        /// RTSCAPT: mean trap-capture dwell time.
        rts_capture: Value,
        /// RTSEMT: mean trap-emission dwell time.
        rts_emit: Value,
    },

    /// Piecewise-constant transient random source:
    /// `TRRANDOM(TYPE TS [TD [PARAM1 [PARAM2]]])`.
    TrRandom {
        /// 1 uniform, 2 Gaussian, 3 exponential, 4 Poisson.
        distribution: u8,
        /// Duration of each generated value.
        sample_interval: Value,
        /// Delay before random values start; the offset/mean is emitted first.
        delay: Value,
        /// Range, standard deviation, mean, or lambda according to TYPE.
        parameter1: Value,
        /// Offset/mean according to TYPE.
        parameter2: Value,
    },
}

impl SourceSpec {
    /// Whether this unwrapped source has already advanced from its
    /// initial level in the operating point of its own input profile.
    #[doc(hidden)]
    pub fn uses_advanced_dc_bias(&self) -> bool {
        match self {
            Self::Sin {
                amplitude,
                delay,
                timing_rule,
                ..
            } => *timing_rule != SinTimingRule::Dialect && *delay < 0.0 && *amplitude != 0.0,
            Self::Pulse {
                v1,
                v2,
                delay,
                timing_rule: PulseTimingRule::Qspice,
                ..
            } => *delay < 0.0 && v1 != v2,
            Self::Exp {
                v1,
                v2,
                td1,
                td2,
                timing_rule,
                ..
            } => {
                v1 != v2
                    && *timing_rule != ExpTimingRule::Dialect
                    && (*td1 < 0.0
                        || (*timing_rule == ExpTimingRule::Qspice && *td1 == 0.0 && *td2 < 0.0))
            }
            Self::ExpTrain(train) => train.advanced_dc && train.v1 != train.v2,
            _ => false,
        }
    }

    /// Apply a current source's multiplier to a newly supplied waveform.
    /// Delays, phases and other non-current fields are unchanged.
    pub fn scale_amplitudes(&mut self, multiplier: Value) {
        super::flattener::scale_source_amplitudes(self, multiplier);
    }

    /// An authored constant transient waveform, independently of its value
    /// or derivative at any sampled time. RF annotations may add a tone.
    #[doc(hidden)]
    pub fn is_constant_in_transient(&self) -> bool {
        match self {
            Self::Dc(_) | Self::Ac { .. } | Self::DcAc { .. } => true,
            Self::Distortion { inner, .. } => inner.is_constant_in_transient(),
            Self::DcTransient { transient, .. }
            | Self::AcTransient { transient, .. }
            | Self::DcAcTransient { transient, .. } => transient.is_constant_in_transient(),
            _ => false,
        }
    }

    /// Whether the DC/AC fields captured by the parameter reader completely
    /// describe this source's direction for the requested analysis. An AC-only
    /// wrapper uses its waveform's initial value for DC bias; that waveform
    /// derivative is not captured, so it remains on the DC refinement path.
    #[doc(hidden)]
    pub fn supports_parameter_direction(&self, ac: bool) -> bool {
        match self {
            Self::Dc(_)
            | Self::Ac { .. }
            | Self::DcAc { .. }
            | Self::DcTransient { .. }
            | Self::DcAcTransient { .. } => true,
            Self::AcTransient { .. } => ac,
            _ => false,
        }
    }

    /// File read when this waveform is instantiated, including wrapped DC/AC,
    /// distortion and RF-port specifications. Inspect after scope resolution
    /// when the source card contains deferred parameter expressions.
    pub(crate) fn file_dependency(&self) -> Option<&str> {
        match self {
            Self::PwlFile { path, .. } => Some(path),
            Self::Distortion { inner, .. }
            | Self::RfPort { inner, .. }
            | Self::DcTransient {
                transient: inner, ..
            }
            | Self::AcTransient {
                transient: inner, ..
            }
            | Self::DcAcTransient {
                transient: inner, ..
            } => inner.file_dependency(),
            _ => None,
        }
    }

    /// Return RF-port metadata when this source has ngspice `portnum`
    /// annotations.
    pub fn rf_port(&self) -> Option<&SourceRfPort> {
        match self {
            SourceSpec::RfPort { port, .. } => Some(port),
            SourceSpec::Distortion { inner, .. } => inner.rf_port(),
            _ => None,
        }
    }

    pub(super) fn rf_port_mut(&mut self) -> Option<&mut SourceRfPort> {
        match self {
            SourceSpec::RfPort { port, .. } => Some(port),
            SourceSpec::Distortion { inner, .. } => inner.rf_port_mut(),
            _ => None,
        }
    }

    /// Return the `DISTOF1` excitation when one was explicitly present.
    pub fn distortion_f1(&self) -> Option<SourceDistortionTone> {
        match self {
            SourceSpec::Distortion { f1, .. } => *f1,
            SourceSpec::RfPort { inner, .. } => inner.distortion_f1(),
            _ => None,
        }
    }

    /// Return the `DISTOF2` excitation when one was explicitly present.
    pub fn distortion_f2(&self) -> Option<SourceDistortionTone> {
        match self {
            SourceSpec::Distortion { f2, .. } => *f2,
            SourceSpec::RfPort { inner, .. } => inner.distortion_f2(),
            _ => None,
        }
    }

    /// Return this specification with its AC excitation replaced by the
    /// given magnitude and phase, preserving DC and transient content.
    ///
    /// Waveforms without an explicit DC value retain their initial-value
    /// bias through an `AcTransient` wrapper.
    pub fn with_ac(self, magnitude: Value, phase: Value) -> Self {
        match self {
            SourceSpec::Distortion { inner, f1, f2 } => SourceSpec::Distortion {
                inner: Box::new(inner.with_ac(magnitude, phase)),
                f1,
                f2,
            },
            SourceSpec::RfPort { inner, port } => SourceSpec::RfPort {
                inner: Box::new(inner.with_ac(magnitude, phase)),
                port,
            },
            SourceSpec::Dc(dc_value) => SourceSpec::DcAc {
                dc_value,
                ac_magnitude: magnitude,
                ac_phase: phase,
            },
            SourceSpec::Ac { .. } => SourceSpec::Ac { magnitude, phase },
            SourceSpec::DcAc { dc_value, .. } => SourceSpec::DcAc {
                dc_value,
                ac_magnitude: magnitude,
                ac_phase: phase,
            },
            SourceSpec::DcTransient {
                dc_value,
                transient,
            }
            | SourceSpec::DcAcTransient {
                dc_value,
                transient,
                ..
            } => SourceSpec::DcAcTransient {
                dc_value,
                ac_magnitude: magnitude,
                ac_phase: phase,
                transient,
            },
            SourceSpec::AcTransient { transient, .. } => SourceSpec::AcTransient {
                ac_magnitude: magnitude,
                ac_phase: phase,
                transient,
            },
            transient => SourceSpec::AcTransient {
                ac_magnitude: magnitude,
                ac_phase: phase,
                transient: Box::new(transient),
            },
        }
    }

    /// Replace the DC operating value, preserving AC and transient parts.
    pub fn set_dc_value(&mut self, value: Value) {
        *self = std::mem::replace(self, Self::Dc(0.0)).with_dc_value(value);
    }

    /// Replace the DC operating value, preserving AC and transient parts.
    /// A purely AC or transient spec gains an explicit DC component.
    pub fn with_dc_value(self, value: Value) -> SourceSpec {
        match self {
            SourceSpec::Distortion { inner, f1, f2 } => SourceSpec::Distortion {
                inner: Box::new(inner.with_dc_value(value)),
                f1,
                f2,
            },
            SourceSpec::RfPort { inner, port } => SourceSpec::RfPort {
                inner: Box::new(inner.with_dc_value(value)),
                port,
            },
            SourceSpec::Dc(_) => SourceSpec::Dc(value),
            SourceSpec::Ac { magnitude, phase } => SourceSpec::DcAc {
                dc_value: value,
                ac_magnitude: magnitude,
                ac_phase: phase,
            },
            SourceSpec::DcAc {
                ac_magnitude,
                ac_phase,
                ..
            } => SourceSpec::DcAc {
                dc_value: value,
                ac_magnitude,
                ac_phase,
            },
            SourceSpec::DcTransient { transient, .. } => SourceSpec::DcTransient {
                dc_value: value,
                transient,
            },
            SourceSpec::AcTransient {
                ac_magnitude,
                ac_phase,
                transient,
            }
            | SourceSpec::DcAcTransient {
                ac_magnitude,
                ac_phase,
                transient,
                ..
            } => SourceSpec::DcAcTransient {
                dc_value: value,
                ac_magnitude,
                ac_phase,
                transient,
            },
            transient => SourceSpec::DcTransient {
                dc_value: value,
                transient: Box::new(transient),
            },
        }
    }
}

//======================================================================// Analysis Commands
//======================================================================
/// Signal sampled by an HSPICE/Xyce-style `.FFT` post-processing directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FftOutput {
    /// A canonical probe such as `V(OUT)`, `V(P,N)`, or `I(V1)`.
    Probe(String),
    /// A braced expression evaluated at each transient sample.
    Expression(String),
}

/// Coefficient normalization selected by `.FFT FORMAT=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FftFormat {
    /// Normalize coefficients by the largest magnitude (the mode-0 default).
    #[default]
    Normalized,
    /// Preserve unnormalized coefficient magnitudes.
    Unnormalized,
}

/// Window function selected by `.FFT WINDOW=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FftWindow {
    #[default]
    Rectangular,
    Bartlett,
    BartlettHann,
    Hamming,
    Hann,
    Blackman67Db,
    Blackman,
    BlackmanHarris,
    Nuttall,
    HalfCycleSine,
    HalfCycleSine3,
    HalfCycleSine6,
    Cosine2,
    Cosine4,
    /// Gaussian window with `ALFA` controlling the standard deviation.
    Gaussian,
    /// Kaiser-Bessel window with `ALFA` as the beta parameter.
    Kaiser,
}

/// Typed `.FFT` post-processing request.
///
/// The directive is parsed and validated for every deck, but is active only
/// when transient analysis is selected. Xyce uses the same analysis gating.
#[derive(Debug, Clone, PartialEq)]
pub struct FftAnalysis {
    pub output: FftOutput,
    pub start: Option<Value>,
    pub stop: Option<Value>,
    pub points: usize,
    /// Explicit format. `None` preserves Xyce's `.OPTIONS FFT FFT_MODE`
    /// dependent default selection.
    pub format: Option<FftFormat>,
    pub window: FftWindow,
    /// Uppercase spelling retained for byte-exact Xyce-compatible headers.
    pub window_name: String,
    pub alpha: Value,
    pub fundamental_frequency: Option<Value>,
    pub minimum_frequency: Option<Value>,
    pub maximum_frequency: Option<Value>,
}

impl FftAnalysis {
    pub const DEFAULT_POINTS: usize = 1024;
    pub const DEFAULT_ALPHA: Value = 3.0;
}

/// Semantic subset of Xyce's `.LIN` linear-network directive.
///
/// `SPARCALC=0` explicitly selects the ordinary AC calculation and leaves
/// `.PRINT AC` as the primary output.  Other `.LIN` modes require the full
/// multi-port Touchstone contract and remain fail-closed in the Xyce runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinAnalysis {
    /// Disable S-parameter calculation; execute the deck's normal `.AC`.
    AcOnly,
}

/// One analysis reference plane named on a `.SP` card.
///
/// An analysis port exists for the scattering run that names it and for
/// nothing else. One executable deck carries every task's card, and a port is
/// a voltage source standing behind a reference impedance, so stating one as a
/// deck element would load every other analysis in the same deck. Naming it
/// here instead keeps the plane inside the run that asked for it; the
/// scattering runner realizes each entry as the `portnum=`/`z0=` annotation it
/// is equivalent to, for the duration of that run only.
///
/// Numbers run `1..=N` without gaps and each appears once. `node_neg` is
/// ground and `z0` is 50 ohms unless the card says otherwise; both nodes are
/// upper-cased by the parser, as every other card's names are.
#[derive(Debug, Clone, PartialEq)]
pub struct SpCardPort {
    /// Port number, one-indexed and dense across the card.
    pub number: usize,
    /// Positive reference-plane node.
    pub node_pos: String,
    /// Negative reference-plane node; `0` unless the card names another.
    pub node_neg: String,
    /// Reference impedance in ohms: finite and strictly positive.
    pub z0: Value,
}

/// A small-signal card that linearizes around an accepted transient state
/// instead of the operating point.
///
/// `.AC`, `.NOISE`, `.TF`, `.SP`, `.STB`, `.PZ`, `.SENS` and `.DISTO` accept
/// either `ACTIMES=t1[,t2,…]` (Spectre's `actimes`) or `CHECKPOINT="<file>"`
/// as their last fields. The card itself is unchanged; this request rides
/// beside it, naming the card by its position in [`super::Netlist::analyses`].
#[derive(Debug, Clone, PartialEq)]
pub struct SmallSignalStateRequest {
    /// Index of the card in the deck's analysis list.
    pub analysis_index: usize,
    /// Where the state the card linearizes around comes from.
    pub source: SmallSignalStateSource,
}

/// The state a small-signal card linearizes around.
#[derive(Debug, Clone, PartialEq)]
pub enum SmallSignalStateSource {
    /// `ACTIMES=`: run the deck's first `.TRAN` card and linearize at each
    /// accepted time, which are strictly increasing and inside its window.
    TransientTimes(Vec<Value>),
    /// `CHECKPOINT=`: linearize at the state a transient checkpoint file
    /// holds. The name follows the `.OPTIONS RESTART FILE=` rules: one
    /// portable file name in the deck's directory.
    CheckpointFile(String),
}

impl SmallSignalStateSource {
    /// The card keyword this source is spelled with.
    #[doc(hidden)]
    pub const fn keyword(&self) -> &'static str {
        match self {
            Self::TransientTimes(_) => "ACTIMES",
            Self::CheckpointFile(_) => "CHECKPOINT",
        }
    }
}

impl AnalysisCommand {
    /// Whether this is a small-signal card that may linearize around a
    /// transient state (`ACTIMES=`/`CHECKPOINT=`).
    #[doc(hidden)]
    pub const fn takes_small_signal_state(&self) -> bool {
        matches!(
            self,
            Self::Ac { .. }
                | Self::Noise { .. }
                | Self::Tf { .. }
                | Self::Sp { .. }
                | Self::Stb { .. }
                | Self::PoleZero { .. }
                | Self::Sensitivity { .. }
                | Self::Disto { .. }
        )
    }
}

/// Analysis command from netlist
#[derive(Debug, Clone)]
pub enum AnalysisCommand {
    /// DC operating point: .OP
    Op,

    /// DC sweep: .DC source start stop step [source2 start2 stop2 step2]
    /// [RESTART=YES|NO]
    Dc {
        source: String,
        start: Value,
        stop: Value,
        step: Value,
        mode: DcSweepMode,
        /// Optional second (outer) sweep source: the first source sweeps
        /// fully at every value of this one, ngspice-style.
        sweep2: Option<DcSecondSweep>,
        /// Sources after the second, in card order: each sweeps fully at
        /// every value of the next, so the last is outermost. Xyce takes any
        /// number of sources, LTspice three; empty unless `sweep2` is set.
        further_sweeps: Vec<DcSecondSweep>,
        /// `RESTART=YES`: every point is an independent operating point; see
        /// [`DcSweepSpec::restart`].
        restart: bool,
    },

    /// AC analysis: .AC DEC|LIN|OCT np fstart fstop
    Ac {
        variation: FreqVariation,
        points: usize,
        start_freq: Value,
        stop_freq: Value,
    },

    /// Xyce table-driven AC analysis: `.AC DATA=<table>`, where the table
    /// supplies an explicit `FREQ` column.
    AcData { table_name: String },

    /// Harmonic-balance analysis: `.HB f1 [f2 ...] [KEY=VALUE ...]`.
    ///
    /// Frequencies are the independent large-signal tones. A single entry
    /// is ordinary one-tone HB; multiple entries use their common spectral
    /// basis in the engine. Every other control the solve reads is an
    /// optional keyword on the same card: see [`HbCard`].
    Hb(Box<HbCard>),

    /// Driven quasiperiodic steady state on independent phase axes.
    Qpss(Box<super::QpssCard>),

    /// Complex small-signal conversion around an independent-phase QPSS orbit.
    Qpac(Box<super::QpacCard>),
    /// Quasi-periodic transfer functions from multiple source sidebands.
    Qpxf(Box<super::QpxfCard>),
    /// Quasi-periodic multi-output noise with an authenticated QPSS producer.
    Qpnoise(Box<super::QpnoiseCard>),
    /// Port scattering between the sidebands of an independent-phase QPSS orbit.
    Qpsp(Box<super::QpspCard>),
    /// Port scattering between the sidebands of a periodic steady state:
    /// `.PSP` around a shooting `.PSS`, `.HBSP` around an `.HB`.
    Psp(Box<super::PspCard>),

    /// S-parameter analysis:
    /// `.SP DEC|LIN|OCT np fstart fstop [donoise] [PORT<k>=(<n+>[,<n->[,<z0>]]) ...]`
    Sp {
        variation: FreqVariation,
        points: usize,
        start_freq: Value,
        stop_freq: Value,
        /// Ngspice RFSPICE accepts an optional integer noise flag. RSpice
        /// parses and carries it so decks round-trip even though the CLI
        /// currently exports the S-matrix only.
        do_noise: bool,
        /// Reference planes this run inserts, in port order.
        ///
        /// Empty on a deck whose ports are `portnum=` source annotations,
        /// which is the other way of saying the same thing; a card that
        /// states ports beside a circuit that declares them is refused.
        ports: Vec<SpCardPort>,
    },

    /// Loop-stability analysis:
    /// `.STB DEC|LIN|OCT np fstart fstop PROBE=vname [NYQUIST=yes|no] [FROM=HB|PSS]
    /// [LOOPGAIN=RATIO|TRANSMISSION]`
    ///
    /// Tian double-injection loop gain at a designated 0 V voltage source
    /// placed in series with the feedback path (the Spectre probe
    /// convention). The probe name also parses as a bare trailing token.
    /// `FROM=HB` measures it around the periodic steady state of the `.HB`
    /// before the card rather than at the operating point, and `FROM=PSS`
    /// around that of the shooting `.PSS` before it.
    Stb {
        variation: FreqVariation,
        points: usize,
        start_freq: Value,
        stop_freq: Value,
        /// Name of the 0 V voltage source serving as the loop probe.
        probe: String,
        /// Whether the run also samples the Nyquist contour.
        ///
        /// This is an engine input, not a display choice: it sizes the
        /// result and its resource accounting, and decides whether the
        /// stability document carries contour samples at all. Yes unless
        /// the card says otherwise, which is what every surface ran before
        /// the keyword existed. The margins are extracted either way.
        compute_nyquist: bool,
        /// The second half of a differential probe (`PROBE2=`) and which of
        /// its two loops is measured (`LOOP=DM|CM`). Absent is one probe.
        pair: Option<StbProbePair>,
        /// The steady state the loop gain is measured around (`FROM=`).
        carrier: StbCarrier,
        /// The sign the loop gain is reported with (`LOOPGAIN=`).
        loop_gain: StbLoopGain,
    },

    /// Distortion analysis: `.DISTO DEC|LIN|OCT np fstart fstop [f2overf1]`
    Disto {
        variation: FreqVariation,
        points: usize,
        start_freq: Value,
        stop_freq: Value,
        f2_over_f1: Option<Value>,
    },

    /// Transient analysis:
    /// `.TRAN tstep tstop [tstart [tmaxstep]] [UIC] [NOISEFMAX=… …]`
    ///
    /// The `NOISE*` keyword family is authored here and stored in
    /// [`SimulationOptions::transient_noise`]; see that field for why.
    Tran {
        step: Value,
        stop: Value,
        start: Option<Value>,
        max_step: Option<Value>,
        /// Skip the operating point and integrate from user initial
        /// conditions (.IC node voltages, per-element IC= values).
        uic: bool,
    },

    /// Noise analysis: .NOISE V(out) Vsource DEC|LIN|OCT np fstart fstop
    Noise {
        output_node: String,
        reference_node: Option<String>,
        input_source: String,
        variation: FreqVariation,
        points: usize,
        start_freq: Value,
        stop_freq: Value,
    },

    /// Xyce table-driven noise analysis: `.NOISE V(out) Vsource DATA=<table>`,
    /// where each row supplies `FREQ` and may override circuit parameters.
    NoiseData {
        output_node: String,
        reference_node: Option<String>,
        input_source: String,
        table_name: String,
    },

    /// Pole-zero analysis: .PZ in+ in- out+ out- VOL|CUR PZ|POL|ZER
    PoleZero {
        input_pos: String,
        input_neg: String,
        output_pos: String,
        output_neg: String,
        transfer_type: PoleZeroTransferType,
        analysis_type: PoleZeroAnalysisType,
    },

    /// Sensitivity analysis:
    /// `.SENS V(out[,ref])|I(vsource) [devspec ...] [AC DEC|LIN|OCT np fstart fstop]`
    Sensitivity {
        /// Output node for voltage probes, branch-owning element for current probes.
        output_node: String,
        /// Optional reference node for differential voltage probes.
        reference_node: Option<String>,
        /// True for an `I(element)` output probe.
        output_is_current: bool,
        /// Optional case-insensitive device/parameter glob filters.
        filters: Vec<String>,
        ac_sweep: Option<SensitivityAcSweep>,
    },

    /// DC small-signal transfer function: `.TF V(out[,ref]) insrc`
    /// or .TF I(element) insrc — gain, input resistance, output resistance.
    Tf {
        /// Output node for `V(...)` probes, element name for `I(...)`.
        output_node: String,
        /// Reference node of a differential `V(out,ref)` probe.
        reference_node: Option<String>,
        /// True when the probe is a branch current `I(element)`.
        output_is_current: bool,
        /// Independent source the transfer function is taken from. Empty on
        /// a swept card, which takes the transfer from every source.
        input_source: String,
        /// The frequency sweep of a swept card, `.TF V(out) DEC 10 1 1G`:
        /// the transfer from every independent source to the output at each
        /// frequency. Absent is the DC card of `input_source`.
        sweep: Option<TfSweep>,
    },

    /// Fourier analysis:
    /// `.FOUR freq [num_harmonics] output1 [output2...] [PERIODS=k] [FROM=t] [TO=t]`
    Four {
        fundamental: Value,
        outputs: Vec<String>,
        num_harmonics: usize,
        /// Whole fundamental periods the projection integrates over (`1`
        /// unless the card authors `PERIODS=`).
        periods: usize,
        /// Earliest time the window may reach (`FROM=`), or `None` when the
        /// card states no settling guard.
        window_from: Option<Value>,
        /// Time the window ends at (`TO=`), or `None` for the last accepted
        /// transient time.
        window_to: Option<Value>,
    },

    /// Monte Carlo analysis:
    /// .MC runs [SEED n] [DIST GAUSS|UNIFORM] [SPREAD rel] [PARAMS p1 p2 ...]
    MonteCarlo(MonteCarloCommand),

    /// Parametric sweep: .STEP PARAM name start stop increment
    Step(StepCommand),

    /// Temperature sweep: .TEMP t1 [t2 t3...]
    Temp { temperatures: Vec<Value> },

    /// Shooting periodic steady state: `.PSS`.
    Pss(Box<PssCard>),

    /// Periodic small-signal AC around a periodic operating point: `.PAC`.
    Pac(Box<PacCard>),

    /// Periodic transfer function between one input sideband and one output
    /// sideband around a periodic operating point: `.PXF`.
    Pxf(Box<PxfCard>),

    /// Periodic transfer functions from every independent source, at every
    /// input sideband, to one output around a harmonic-balance steady state:
    /// `.PXF ... SOURCES=`.
    Hbxf(Box<super::HbxfCard>),

    /// Periodic (cyclostationary) noise around a periodic operating
    /// point: `.PNOISE`.
    Pnoise(Box<PnoiseCard>),

    /// Floquet stability of a periodic orbit, read at one loop probe:
    /// `.PSTB`.
    Pstb(Box<PstbCard>),

    /// Harmonic-balance envelope continuation: `.ENVELOPE`.
    Envelope(Box<EnvelopeCard>),

    /// DC mismatch variance of one output, with ranked contributors:
    /// `.DCMATCH`.
    DcMatch(Box<DcMatchCard>),

    /// The spread device mismatch puts on one output's AC response, at each
    /// frequency of a sweep, with ranked contributors: `.ACMATCH`.
    AcMatch(Box<AcMatchCard>),
}

//======================================================================// DC mismatch card
//======================================================================
/// Authored `.DCMATCH` card.
///
/// `.DCMATCH OUT=V(node[,ref])|I(element) [MISMATCH=yes|no] [PROCESS=yes|no]
/// [CONTRIBUTORS=<n>] [THRESHOLD=<share>] [SIGMA=<k>]
/// [MOMENT_RELTOL=<tolerance>] [MOMENT_MAX_POINTS=<n>]`
///
/// Every field is validated by the parser, so the analysis layer converts the
/// card rather than re-deriving what the deck asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct DcMatchCard {
    /// Numerical integration policy for bounded statistical populations.
    pub moments: super::StatisticalMomentOptions,
    /// Node for a `V(...)` probe, element name for an `I(...)` probe.
    pub output_node: String,
    /// Reference node of a differential `V(out,ref)` probe.
    pub reference_node: Option<String>,
    /// True when the probe is a branch current `I(element)`.
    pub output_is_current: bool,
    /// Include the per-instance `mismatch` variations of the design's
    /// `statistics` block.
    pub mismatch: bool,
    /// Include the design-wide `process` variations, which every instance
    /// reads as one perfectly correlated variable.
    pub process: bool,
    /// Contributors retained in the report, largest variance share first.
    /// Zero retains every contributor.
    pub contributor_limit: usize,
    /// Smallest variance share a contributor must carry to be listed.
    pub threshold: Value,
    /// Multiple of sigma the report quotes.
    pub sigma_multiplier: Value,
}

impl DcMatchCard {
    /// Contributors retained when the card does not say.
    pub const DEFAULT_CONTRIBUTORS: usize = 10;

    /// A card probing `V(output)` with every other field defaulted.
    ///
    /// This is how the parser's and the engine's tests state one `.DCMATCH`
    /// request at a time; every frontend reads cards the parser produced
    /// instead of building them, so it is not API.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn voltage_probe(output_node: impl Into<String>) -> Self {
        Self {
            moments: Default::default(),
            output_node: output_node.into(),
            reference_node: None,
            output_is_current: false,
            mismatch: true,
            process: false,
            contributor_limit: Self::DEFAULT_CONTRIBUTORS,
            threshold: 0.0,
            sigma_multiplier: 1.0,
        }
    }
}

/// Authored `.ACMATCH` card.
///
/// `.ACMATCH DEC|OCT|LIN <points> <fstart> <fstop> OUT=V(node[,ref])|I(element)
/// [MISMATCH=yes|no] [PROCESS=yes|no] [CONTRIBUTORS=<n>] [THRESHOLD=<share>]
/// [SIGMA=<k>] [MOMENT_RELTOL=<tolerance>] [MOMENT_MAX_POINTS=<n>]`
///
/// The sweep is `.AC`'s and reads as `.AC` reads it. Everything after it is
/// `.DCMATCH`'s grammar with `.DCMATCH`'s defaults, so one output, scope and
/// report vocabulary serves both mismatch analyses. Spectre's own
/// `name (p n) acmatch start= stop= dec=|lin= oprobe= mth=` lowers to this.
#[derive(Debug, Clone, PartialEq)]
pub struct AcMatchCard {
    pub variation: FreqVariation,
    /// Points per decade or octave, or the total for a linear sweep.
    pub points: usize,
    pub start_freq: Value,
    pub stop_freq: Value,
    /// The output, the statistical scopes and the report limits, exactly as
    /// `.DCMATCH` reads them.
    pub report: DcMatchCard,
}

impl AcMatchCard {
    /// The card as RSpice writes it: the sweep, then every report field by
    /// name, so reading it back yields this card.
    pub fn directive(&self) -> String {
        let report = &self.report;
        let output = if report.output_is_current {
            format!("I({})", report.output_node)
        } else {
            match &report.reference_node {
                Some(reference) => format!("V({},{reference})", report.output_node),
                None => format!("V({})", report.output_node),
            }
        };
        let variation = match self.variation {
            FreqVariation::Dec => "DEC",
            FreqVariation::Oct => "OCT",
            FreqVariation::Lin => "LIN",
        };
        let yes_no = |value: bool| if value { "yes" } else { "no" };
        format!(
            ".ACMATCH {variation} {} {:e} {:e} OUT={output} MISMATCH={} PROCESS={} \
             CONTRIBUTORS={} THRESHOLD={:e} SIGMA={:e} MOMENT_RELTOL={:e} MOMENT_MAX_POINTS={}",
            self.points,
            self.start_freq,
            self.stop_freq,
            yes_no(report.mismatch),
            yes_no(report.process),
            report.contributor_limit,
            report.threshold,
            report.sigma_multiplier,
            report.moments.relative_tolerance,
            report.moments.max_points,
        )
    }
}

//======================================================================// Periodic large-signal analysis cards
//======================================================================
/// Authored `.PSS` card.
///
/// Every field is validated by the parser, so the analysis layer converts
/// rather than re-deriving what the deck asked for. The field set mirrors the
/// shooting configuration one-for-one; the conversion and the test pinning
/// these defaults to that configuration's own live beside it, because a
/// parsed deck may not reach up into the analysis layer.
#[derive(Debug, Clone, PartialEq)]
pub struct PssCard {
    /// Fundamental frequency in Hz. Zero only for an autonomous card that
    /// authored no frequency, where `period_guess` seeds the search instead.
    pub fundamental_freq: Value,
    /// Harmonics retained in the result.
    pub num_harmonics: usize,
    /// Stabilization time in seconds before shooting begins.
    pub tstab: Value,
    /// Stabilization periods used when `tstab` is zero.
    pub tstab_periods: usize,
    /// Maximum shooting iterations.
    pub max_iterations: usize,
    /// Relative periodicity convergence tolerance.
    pub tolerance: Value,
    /// Absolute convergence tolerance.
    pub abstol: Value,
    /// Detect the period instead of taking `fundamental_freq` as exact.
    pub auto_period: bool,
    /// Node the autonomous period is detected on.
    pub oscillator_node: Option<String>,
    /// Autonomous period seed in seconds.
    pub period_guess: Value,
    /// Newton damping factor.
    pub damping_factor: Value,
    /// Maximum relative period change per autonomous iteration.
    pub max_period_change: Value,
    /// Integration method override; `None` keeps the engine default.
    pub integration_method: Option<crate::numerics::integration::IntegrationMethod>,
    /// Samples per period retained for the periodic waveforms.
    pub points_per_period: usize,
    /// Log convergence progress.
    pub verbose: bool,
}

impl PssCard {
    /// Harmonics retained when the card does not say.
    pub(crate) const DEFAULT_HARMONICS: usize = 9;
    /// Samples per period retained when the card does not say.
    pub(crate) const DEFAULT_POINTS_PER_PERIOD: usize = 256;
    /// Maximum shooting iterations when the card does not say.
    pub(crate) const DEFAULT_MAX_ITERATIONS: usize = 100;
    /// Relative periodicity tolerance when the card does not say.
    pub(crate) const DEFAULT_TOLERANCE: Value = 1e-6;
    /// Absolute tolerance when the card does not say.
    pub(crate) const DEFAULT_ABSTOL: Value = 1e-12;
    /// Newton damping when the card does not say.
    pub(crate) const DEFAULT_DAMPING: Value = 1.0;
    /// Relative period-change bound when the card does not say.
    pub(crate) const DEFAULT_MAX_PERIOD_CHANGE: Value = 0.1;
    /// Autonomous period seed when the card does not say.
    pub(crate) const DEFAULT_PERIOD_GUESS: Value = 1e-9;
    /// Stabilization periods for a driven card that does not say.
    pub(crate) const DEFAULT_DRIVEN_TSTAB_PERIODS: usize = 10;
    /// Stabilization periods for an autonomous card that does not say.
    /// Detecting a period needs more startup than tracking a known one.
    pub(crate) const DEFAULT_AUTONOMOUS_TSTAB_PERIODS: usize = 20;

    /// A driven card at `fundamental_freq`, every optional field defaulted.
    pub fn driven(fundamental_freq: Value) -> Self {
        Self {
            fundamental_freq,
            num_harmonics: Self::DEFAULT_HARMONICS,
            tstab: 0.0,
            tstab_periods: Self::DEFAULT_DRIVEN_TSTAB_PERIODS,
            max_iterations: Self::DEFAULT_MAX_ITERATIONS,
            tolerance: Self::DEFAULT_TOLERANCE,
            abstol: Self::DEFAULT_ABSTOL,
            auto_period: false,
            oscillator_node: None,
            period_guess: Self::DEFAULT_PERIOD_GUESS,
            damping_factor: Self::DEFAULT_DAMPING,
            max_period_change: Self::DEFAULT_MAX_PERIOD_CHANGE,
            integration_method: None,
            points_per_period: Self::DEFAULT_POINTS_PER_PERIOD,
            verbose: false,
        }
    }

    /// An autonomous card with period detection on, every optional field
    /// defaulted.
    pub fn autonomous() -> Self {
        Self {
            fundamental_freq: 0.0,
            auto_period: true,
            tstab_periods: Self::DEFAULT_AUTONOMOUS_TSTAB_PERIODS,
            ..Self::driven(0.0)
        }
    }

    /// Period the stabilization run is measured in.
    pub fn period(&self) -> Value {
        if self.fundamental_freq > 0.0 {
            1.0 / self.fundamental_freq
        } else {
            self.period_guess
        }
    }

    /// Stabilization time the card asks for, resolving the period form.
    pub(crate) fn effective_tstab(&self) -> Value {
        if self.tstab > 0.0 {
            self.tstab
        } else {
            self.tstab_periods as Value * self.period()
        }
    }
}

/// Authored `.PAC` card.
///
/// The large-signal fundamental is deliberately absent: it comes from the
/// upstream `.PSS`/`.HB` instance when the analysis runs, exactly as the
/// direct PAC entry points bind it from their operating point.
#[derive(Debug, Clone, PartialEq)]
pub struct PacCard {
    /// Input-frequency sweep.
    pub sweep: PeriodicSweep,
    /// Small-signal source swept across the sweep.
    pub input_source: String,
    /// Output probe node, when the card names one. Every node's sideband
    /// spectra are reported either way; a named output adds the conversion
    /// matrix read at it.
    pub output_node: Option<String>,
    /// Reference node of a differential `V(out,ref)` probe; only beside an
    /// output node.
    pub output_ref: Option<String>,
    /// Lowest output sideband index relative to the input.
    pub sideband_min: i32,
    /// Highest output sideband index relative to the input.
    pub sideband_max: i32,
    /// Relative tolerance for the frequency-domain solve; `None` where the
    /// card states none.
    pub reltol: Option<Value>,
    /// Absolute tolerance for small-signal currents, in amps; `None` where
    /// the card states none.
    pub abstol: Option<Value>,
    /// Amplitude of the small-signal drive applied at `input_source`, in the
    /// source's own unit. The conversion matrix stays a unit-normalized
    /// transfer; every published response spectrum is this amplitude's.
    pub pac_magnitude: Value,
    /// Retain the sideband-zero spectra in the published result. A mixer
    /// measurement that only wants the converted sidebands says
    /// `INCLUDEDC=NO`; the solve itself always holds `sideband_min..=sideband_max`,
    /// and on a harmonic-balance steady state every sideband beyond them it
    /// couples, because dropping a sideband from the lifted system would
    /// change the answer at the sidebands that remain.
    pub include_dc: bool,
    /// Which upstream periodic analysis this card linearizes around.
    pub source: PeriodicSourceSelector,
    /// The harmonic a relative sweep counts from: `SWEEPTYPE=RELATIVE`, with
    /// `RELHARMNUM=` naming it (1 when unsaid). Each input frequency is the
    /// swept value plus this many fundamentals, and the sweep's own values
    /// stay its axis. `None` for an absolute sweep, the default.
    pub relative_harmonic: Option<u32>,
}

impl PacCard {
    /// Lowest sideband index when the card does not say.
    #[doc(hidden)]
    pub const DEFAULT_SIDEBAND_MIN: i32 = -5;
    /// Highest sideband index when the card does not say.
    #[doc(hidden)]
    pub const DEFAULT_SIDEBAND_MAX: i32 = 5;
    /// Relative tolerance when the card does not say.
    #[doc(hidden)]
    pub const DEFAULT_RELTOL: Value = 1e-3;
    /// Absolute tolerance when the card does not say.
    #[doc(hidden)]
    pub const DEFAULT_ABSTOL: Value = 1e-12;
    /// Small-signal drive amplitude when the card does not say.
    #[doc(hidden)]
    pub const DEFAULT_PAC_MAGNITUDE: Value = 1.0;
    /// Whether sideband zero is published when the card does not say.
    #[doc(hidden)]
    pub const DEFAULT_INCLUDE_DC: bool = true;
}

/// Authored `.PXF` card: the periodic transfer function from one small-signal
/// source at one input sideband to one probe at one output sideband.
///
/// Like [`PacCard`], the large-signal fundamental is deliberately absent: it
/// comes from the upstream `.PSS`/`.HB` instance when the analysis runs.
///
/// `.PXF` is `.PAC` read along a single conversion path. The run is the same
/// periodic small-signal solve; what the card adds is the *pair* of sidebands
/// the transfer is taken between, which is why the sideband depth the solve
/// spans (`MAXSIDEBAND`) and the two ends of the path are separate fields.
#[derive(Debug, Clone, PartialEq)]
pub struct PxfCard {
    /// Input-frequency offset sweep, shared with `.PAC` and `.PNOISE`.
    pub sweep: PeriodicSweep,
    /// Small-signal source the transfer is measured from.
    pub input_source: String,
    /// Sideband the drive is applied at, relative to the fundamental.
    pub input_sideband: i32,
    /// Output probe node.
    pub output_node: String,
    /// Reference node of a differential `V(out,ref)` probe.
    pub output_ref: Option<String>,
    /// Sideband the response is read at, relative to the fundamental.
    ///
    /// A card that does not say means **1**, not the `0` that
    /// `PxfConfig::default()` carries. The Studio's manual-deck reader and its
    /// `.PXF` dialog writer have both defaulted this key to 1 since `.PXF`
    /// became authorable, so 1 is what every `.pxf` line written without
    /// `OUTSIDEBAND=` has always meant; taking core's 0 would silently
    /// re-point every such deck at baseband and change the number it reports.
    pub output_sideband: i32,
    /// Sidebands `-n..=n` the transfer's input and output may name. On a
    /// harmonic-balance steady state the solve spans every sideband its
    /// harmonics couple, as `.PAC`'s does.
    pub max_sideband: i32,
    /// Relative tolerance for the periodic operating point; `None` where the
    /// card states none.
    pub reltol: Option<Value>,
    /// Absolute tolerance for small-signal currents, in amps; `None` where
    /// the card states none.
    pub abstol: Option<Value>,
    /// Which upstream periodic analysis this card linearizes around.
    pub source: PeriodicSourceSelector,
}

impl PxfCard {
    /// Input sideband when the card does not say.
    pub(crate) const DEFAULT_INPUT_SIDEBAND: i32 = 1;
    /// Output sideband when the card does not say; see the field's own note
    /// for why this is 1 rather than `PxfConfig::default()`'s 0.
    pub(crate) const DEFAULT_OUTPUT_SIDEBAND: i32 = 1;
    /// Conversion depth when the card does not say; the same depth
    /// [`PacCard::DEFAULT_SIDEBAND_MAX`] gives a `.PAC` that does not say.
    pub(crate) const DEFAULT_MAX_SIDEBAND: i32 = PacCard::DEFAULT_SIDEBAND_MAX;
    /// Relative tolerance when the card does not say.
    pub const DEFAULT_RELTOL: Value = PacCard::DEFAULT_RELTOL;
    /// Absolute tolerance when the card does not say.
    pub const DEFAULT_ABSTOL: Value = PacCard::DEFAULT_ABSTOL;
}

/// What a `.PNOISE` card measures the noise against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PnoiseReference {
    /// Absolute output noise density at the probe, in V^2/Hz.
    #[default]
    Output,
    /// Output noise divided by the squared transfer from `input_source`, so
    /// the density is stated at the input. Requires `INPUT=`.
    Input,
    /// Carrier-normalized single-sideband phase noise in dBc/Hz, from the
    /// perturbation projection vector. Requires an autonomous carrier: a
    /// driven orbit has no free phase to diffuse.
    Phase,
}

/// Authored `.PNOISE` card.
///
/// The card defines the offset grid, voltage probe, optional input source,
/// measured conversion channels and folding window for a retained-state
/// periodic-noise request.
#[derive(Debug, Clone, PartialEq)]
pub struct PnoiseCard {
    /// Optional coherent voltage, crossing-time, or edge-delay measurement.
    pub sampling: Option<crate::netlist::PeriodicNoiseSampling>,
    /// Signal channel at offset + k * fundamental (input-referred mode).
    pub input_sideband: i32,
    /// Observed noise channel at offset + k * fundamental.
    pub output_sideband: i32,
    /// Offset-frequency sweep; generates the offsets the runners consume.
    pub sweep: PeriodicSweep,
    /// Output voltage probe node.
    pub output_node: String,
    /// Reference node of a differential `V(out,ref)` probe.
    pub reference_node: Option<String>,
    /// Independent source used for input-referred noise, when authored.
    pub input_source: Option<String>,
    /// Highest folded sideband index; sidebands `-n..=n` participate.
    pub max_sideband: i32,
    /// What the noise is measured against. `INPUT=` alone implies
    /// [`PnoiseReference::Input`], which is the spelling that predates this
    /// field; `NOISEREF=` states it outright.
    pub noise_reference: PnoiseReference,
    /// Integrate the published density over the swept band and report the
    /// total as an RMS scalar beside the spectrum.
    pub integrated_noise: bool,
    /// Publish each noise source's own contribution beside the total.
    pub noise_summary: bool,
    /// Which upstream periodic analysis this card folds noise around.
    pub source: PeriodicSourceSelector,
}

impl PnoiseCard {
    /// Whether a card that does not say publishes a contributor breakdown.
    pub(crate) const DEFAULT_NOISE_SUMMARY: bool = true;
    /// Whether a card that does not say reports an integrated total.
    pub(crate) const DEFAULT_INTEGRATED_NOISE: bool = false;
}

/// Authored `.PSTB` card: Spectre's pstb, the loop gain at a probe around
/// the shooting `.PSS` before it, with its crossover and margins.
///
/// It measures what `.STB FROM=PSS` measures, and [`PstbCard::as_stb`]
/// states it as that card, which is how every surface runs it. Like
/// [`PacCard`], the carrier is absent: the orbit comes from the upstream
/// `.PSS` instance when the analysis runs.
#[derive(Debug, Clone, PartialEq)]
pub struct PstbCard {
    /// `DEC|LIN|OCT np fstart fstop`.
    pub sweep: PeriodicSweep,
    /// The 0 V source standing in the loop.
    pub probe: String,
    /// The second probe of a differential or common-mode pair.
    pub pair: Option<StbProbePair>,
    /// `NYQUIST=`: whether the Nyquist contour is sampled.
    pub compute_nyquist: bool,
    /// `LOOPGAIN=`: the return ratio or the loop transmission.
    pub loop_gain: StbLoopGain,
}

impl PstbCard {
    /// The `.STB FROM=PSS` card this one measures as.
    pub fn as_stb(&self) -> AnalysisCommand {
        AnalysisCommand::Stb {
            variation: self.sweep.variation,
            points: self.sweep.points,
            start_freq: self.sweep.start_freq,
            stop_freq: self.sweep.stop_freq,
            probe: self.probe.clone(),
            compute_nyquist: self.compute_nyquist,
            pair: self.pair.clone(),
            carrier: StbCarrier::Shooting,
            loop_gain: self.loop_gain,
        }
    }
}

/// Authored `.ENVELOPE` card: harmonic-balance envelope continuation.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvelopeCard {
    /// Slow-time continuation length in seconds.
    pub duration: Value,
    /// Maximum continued timestep in seconds.
    pub max_step: Value,
    /// Independent sources frozen at their exact time-zero values during the
    /// carrier solve, canonicalized to upper case like every other authored
    /// instance name.
    pub frozen_sources: Vec<String>,
}

/// `DEC|LIN|OCT np fstart fstop` sweep shared by `.PAC`, `.PNOISE` and `.PSTB`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeriodicSweep {
    pub variation: FreqVariation,
    pub points: usize,
    pub start_freq: Value,
    pub stop_freq: Value,
}

/// Which upstream periodic large-signal analysis a `.PAC`/`.PNOISE` card
/// attaches to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PeriodicSourceSelector {
    /// The nearest preceding `.PSS` or `.HB` card, whichever is closer.
    #[default]
    Preceding,
    /// The nearest preceding `.PSS` card.
    Pss,
    /// The nearest preceding `.HB` card.
    Hb,
}

/// Authored `.HB` card: the large-signal tones a harmonic-balance run solves
/// for, and every control the solve itself reads.
///
/// A typed card rather than a bare frequency list, on the shape `.PSS`,
/// `.PSTB` and `.DCMATCH` already carry: a harmonic-balance run has as many
/// controls as a shooting one, and a card that can hold only frequencies
/// forces every surface that wants one of the others to invent a channel of
/// its own beside the deck.
///
/// The tone frequencies are positional and required; every control is an
/// optional keyword, so an unauthored one is `None` and the resolution
/// applies the engine's own default rather than a spelling of "default"
/// invented by whoever wrote the card. That distinction is what lets one
/// surface state a control while another leaves it alone and still get
/// `HbConfig`s that differ in exactly the
/// authored field.
///
/// The card is the only channel:
/// `HbConfig::from_hb_card` is the
/// one place a `.HB` card becomes a configuration, and it takes the card, so
/// a field added here reaches every surface at once.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HbCard {
    /// Independent large-signal tone frequencies, in authored order.
    pub frequencies: Vec<Value>,
    /// `HARMS=`: harmonics retained per tone, empty when unauthored.
    ///
    /// One entry broadcasts across every tone; one entry per tone pairs
    /// positionally. This is the per-card statement of what
    /// `.OPTIONS HBINT NUMFREQ` says deck-wide.
    pub harmonics: Vec<usize>,
    /// `SOURCE<k>=`: the independent source tone `k` drives.
    ///
    /// The named source must carry a waveform at the tone's frequency, such
    /// as a SIN: harmonic balance takes each source's drive from its transient
    /// waveform, and an `AC` value is only the small-signal excitation. Empty
    /// when no tone names a source; otherwise one slot per tone, `None` where
    /// the tone was not given one and so is broadcast to every independent
    /// source.
    pub sources: Vec<Option<String>>,
    /// `OVERSAMPLE=`: collocation oversampling factor, at least two.
    pub oversample: Option<usize>,
    /// `POINTS=`: exact odd collocation grid, replacing the implied one.
    pub collocation_points: Option<usize>,
    /// `POINTS=AUTO`: retain the oversampled grid even with explicit HARMS.
    pub automatic_collocation: bool,
    /// `MAXMIXING=`: highest intermodulation order the basis must carry.
    pub max_mixing_order: Option<usize>,
    /// `RELTOL=`: relative Newton residual tolerance.
    pub reltol: Option<Value>,
    /// `ABSTOL=`: absolute residual tolerance for node equations.
    pub abstol: Option<Value>,
    /// `MAXITER=`: Newton iteration budget for the harmonic-balance system.
    pub max_iterations: Option<usize>,
    /// `DAMPING=`: first trial scale of the Armijo line search, in `[0.1, 1]`.
    pub damping: Option<Value>,
    /// `MINDAMPING=`: smallest step scale the line search will take.
    pub min_damping: Option<Value>,
    /// `SOLVER=`: `AUTO` leaves the linear solve to the size rule, `KRYLOV`
    /// forces it. Both spellings are Newton solves; only the inner linear
    /// solve is chosen here, which is why there is no `NEWTON`.
    pub use_krylov: Option<bool>,
    /// `GMRESRESTART=`: retained Arnoldi vectors of the Krylov solve.
    pub gmres_restart: Option<usize>,
    /// `SOURCESTEPPING=`: ramp the sources for a difficult convergence.
    pub source_stepping: Option<bool>,
    /// `EXACTJACOBIAN=`: solve Newton steps with the exact real-split
    /// Jacobian rather than the Toeplitz-only complex one.
    pub use_exact_jacobian: Option<bool>,
    /// `VERBOSE=`: log the solve's iteration history.
    pub verbose: Option<bool>,
}

/// Which authored analysis card a card-level parse failure came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalysisCard {
    Pss,
    Pac,
    Pxf,
    Pnoise,
    Pstb,
    Envelope,
    DcMatch,
    AcMatch,
    Sp,
    Stb,
    Four,
    Hb,
    Qpss,
    Qpac,
    Qpxf,
    Qpnoise,
    Qpsp,
    Psp,
    Hbsp,
}

impl AnalysisCard {
    /// Dot-command spelling used in diagnostics.
    pub const fn directive(self) -> &'static str {
        match self {
            Self::Pss => ".PSS",
            Self::Pac => ".PAC",
            Self::Pxf => ".PXF",
            Self::Pnoise => ".PNOISE",
            Self::Pstb => ".PSTB",
            Self::Envelope => ".ENVELOPE",
            Self::DcMatch => ".DCMATCH",
            Self::AcMatch => ".ACMATCH",
            Self::Sp => ".SP",
            Self::Stb => ".STB",
            Self::Four => ".FOUR",
            Self::Hb => ".HB",
            Self::Qpss => ".QPSS",
            Self::Qpac => ".QPAC",
            Self::Qpxf => ".QPXF",
            Self::Qpnoise => ".QPNOISE",
            Self::Qpsp => ".QPSP",
            Self::Psp => ".PSP",
            Self::Hbsp => ".HBSP",
        }
    }
}

impl std::fmt::Display for AnalysisCard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.directive())
    }
}

/// What is wrong with one authored analysis card.
#[derive(Debug, Clone, PartialEq)]
pub enum AnalysisCardIssue {
    /// A field the card cannot default was not authored.
    MissingField { field: &'static str },
    /// A keyword this card does not define.
    UnknownKeyword { keyword: String },
    /// The same keyword was authored more than once.
    DuplicateKeyword { keyword: &'static str },
    /// A numeric field is non-finite or outside its admissible range.
    InvalidNumber {
        field: &'static str,
        value: Value,
        expected: &'static str,
    },
    /// A choice-valued field received a spelling the card does not define.
    InvalidChoice {
        field: &'static str,
        value: String,
        expected: &'static str,
    },
    /// Two authored fields describe the same quantity.
    ConflictingFields {
        first: &'static str,
        second: &'static str,
    },
    /// A name field was empty or repeated where it must be unique.
    InvalidName { field: &'static str, value: String },
    /// A field another simulator accepts here that RSpice cannot honour.
    ///
    /// Ignoring it would silently change what the deck asked for, so the
    /// card is refused instead.
    UnhonourableField {
        field: &'static str,
        detail: &'static str,
    },
    /// Tokens remain after the card's grammar is complete.
    TrailingToken { token: String },
    /// A field that means something only beside another field's setting,
    /// authored without it.
    RequiresSetting {
        field: &'static str,
        setting: &'static str,
    },
    /// A field this form of the card does not read; `reason` finishes the
    /// sentence after the field's name and says what to write instead.
    Inapplicable {
        field: &'static str,
        reason: &'static str,
    },
}

impl std::fmt::Display for AnalysisCardIssue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingField { field } => write!(formatter, "missing required field {field}"),
            Self::UnknownKeyword { keyword } => write!(formatter, "unknown keyword '{keyword}'"),
            Self::DuplicateKeyword { keyword } => {
                write!(formatter, "keyword {keyword} authored more than once")
            }
            Self::InvalidNumber {
                field,
                value,
                expected,
            } => write!(formatter, "{field} must be {expected}, got {value}"),
            Self::InvalidChoice {
                field,
                value,
                expected,
            } => write!(formatter, "{field} must be {expected}, got '{value}'"),
            Self::ConflictingFields { first, second } => write!(
                formatter,
                "{first} and {second} set the same quantity; author only one"
            ),
            Self::InvalidName { field, value } => {
                write!(formatter, "invalid {field} name '{value}'")
            }
            Self::UnhonourableField { field, detail } => {
                write!(formatter, "{field} cannot be honoured by RSpice: {detail}")
            }
            Self::TrailingToken { token } => {
                write!(formatter, "unexpected trailing token '{token}'")
            }
            Self::RequiresSetting { field, setting } => write!(
                formatter,
                "{field} only applies with {setting}; add {setting} or remove {field}"
            ),
            Self::Inapplicable { field, reason } => write!(formatter, "{field} {reason}"),
        }
    }
}

/// Source-located failure of one authored analysis card.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{card} at {location}: {issue}", location = self.source_location())]
pub struct AnalysisCardError {
    pub card: AnalysisCard,
    /// Physical source line once attributed; otherwise the parser's input line.
    pub line: usize,
    pub issue: AnalysisCardIssue,
    /// Physical owner of the logical card, including an expanded include path.
    pub origin: Option<NetlistSourceLocation>,
}

impl AnalysisCardError {
    pub fn new(card: AnalysisCard, line: usize, issue: AnalysisCardIssue) -> Self {
        Self {
            card,
            line,
            issue,
            origin: None,
        }
    }

    /// Physical owner when available, with a line-only fallback for constructors.
    pub fn source_location(&self) -> NetlistSourceLocation {
        self.origin
            .clone()
            .unwrap_or_else(|| NetlistSourceLocation::in_memory(self.line))
    }
}

/// Mean-confidence estimator selected by an authored Monte Carlo card.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MonteCarloMeanConfidenceMethod {
    #[default]
    StudentT,
    /// Percentile bootstrap with a stream independent of circuit sampling.
    PercentileBootstrap { resamples: usize, seed: u64 },
}

/// Monte Carlo command configuration
#[derive(Debug, Clone)]
pub struct MonteCarloCommand {
    /// First requested trial in the original zero-based sequence.
    pub first_trial: usize,
    /// Two-sided confidence level in percent, strictly between zero and 100.
    pub confidence_pct: Value,
    pub confidence_method: MonteCarloMeanConfidenceMethod,
    /// Number of Monte Carlo runs
    pub runs: usize,
    /// Optional RNG seed (deterministic when set)
    pub seed: Option<u64>,
    /// Statistical distribution used for parameter perturbation
    pub distribution: MonteCarloDistribution,
    /// Relative spread:
    /// - Gaussian: sigma (e.g. 0.01 = 1% sigma)
    /// - Uniform: half-width tolerance (e.g. 0.05 = +/-5%)
    pub relative_spread: Value,
    /// Optional explicit parameter list (empty = all eligible parameters)
    pub params: Vec<String>,
    /// Whether the card itself writes `DIST`, `SPREAD`, a law or `PARAMS`,
    /// and so asks for the parameters to vary beside the spreads the circuit
    /// writes.
    pub states_spread: bool,
}

impl MonteCarloCommand {
    /// Create a Monte Carlo command with Spectre-like defaults:
    /// Gaussian 1% variation, no explicit parameter filter.
    pub fn new(runs: usize) -> Self {
        Self {
            first_trial: 0,
            runs,
            confidence_pct: 95.0,
            confidence_method: MonteCarloMeanConfidenceMethod::StudentT,
            seed: None,
            distribution: MonteCarloDistribution::Gaussian,
            relative_spread: 0.01,
            params: Vec::new(),
            states_spread: false,
        }
    }
}

/// Monte Carlo distribution choice
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonteCarloDistribution {
    Gaussian,
    Uniform,
    /// Two-point worst-case spread (nominal ± relative_spread).
    WorstCase,
}

/// Parametric sweep specification
#[derive(Debug, Clone)]
pub struct StepCommand {
    /// Type of parameter being swept
    pub target: StepTarget,
    /// Name of parameter/device/model
    pub name: String,
    /// Parameter name (for device/model params)
    pub param_name: Option<String>,
    /// Sweep type and values
    pub sweep: StepSweep,
}

/// Named table captured from a `.DATA ... .ENDDATA` block.
#[derive(Debug, Clone)]
pub struct DataTable {
    /// Table name referenced by `DATA=<name>`.
    pub name: String,
    /// Parameter columns updated simultaneously for each table row.
    pub params: Vec<String>,
    /// Row-major numeric values. Each row length must match `params.len()`.
    pub rows: Vec<Vec<Value>>,
}

/// What is being swept in a .STEP command
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepTarget {
    /// .STEP PARAM name - global parameter
    Param,
    /// .STEP name - device instance parameter
    Device,
    /// .STEP MODEL name - model parameter
    Model,
    /// .STEP TEMP - temperature (special case)
    Temp,
}

/// Sweep specification for .STEP command
#[derive(Debug, Clone)]
pub enum StepSweep {
    /// Linear sweep with increment: start stop increment
    Linear {
        start: Value,
        stop: Value,
        step: Value,
    },
    /// Decade sweep: DEC np start stop
    Decade {
        points_per_decade: usize,
        start: Value,
        stop: Value,
    },
    /// Octave sweep: OCT np start stop
    Octave {
        points_per_octave: usize,
        start: Value,
        stop: Value,
    },
    /// List of specific values: LIST v1 v2 v3...
    List(Vec<Value>),
    /// Row-wise parameter table reference: `DATA=<table-name>`
    Data { table_name: String },
}

impl StepSweep {
    pub fn values(&self) -> Vec<Value> {
        match self {
            StepSweep::Linear { start, stop, step } => {
                DcSweepSpec::linear(*start, *stop, *step).points()
            }
            StepSweep::Decade {
                points_per_decade,
                start,
                stop,
            } => DcSweepSpec::decade(*start, *stop, *points_per_decade).points(),
            StepSweep::Octave {
                points_per_octave,
                start,
                stop,
            } => DcSweepSpec::octave(*start, *stop, *points_per_octave).points(),
            StepSweep::List(values) => {
                if values.iter().all(|value| value.is_finite()) {
                    values.clone()
                } else {
                    Vec::new()
                }
            }
            StepSweep::Data { .. } => Vec::new(),
        }
    }

    /// Materialize this sweep without exceeding `max_values`.
    ///
    /// Unlike [`Self::values`], this entry point fails before returning a
    /// truncated grid. It is a resource bound, not semantic validation:
    /// frontends must still reject invalid sweep specifications according to
    /// their dialect and user-facing diagnostics policy.
    #[cfg(test)]
    pub fn values_bounded(
        &self,
        max_values: usize,
    ) -> Result<Vec<Value>, SweepPointGenerationError> {
        self.values_bounded_with_abort(max_values, &NoAbort)
    }

    /// Materialize a bounded sweep while polling cooperative cancellation.
    pub fn values_bounded_with_abort(
        &self,
        max_values: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SweepPointGenerationError> {
        match self {
            StepSweep::Linear { start, stop, step } => DcSweepSpec::linear(*start, *stop, *step)
                .points_bounded_with_abort(max_values, abort),
            StepSweep::Decade {
                points_per_decade,
                start,
                stop,
            } => DcSweepSpec::decade(*start, *stop, *points_per_decade)
                .points_bounded_with_abort(max_values, abort),
            StepSweep::Octave {
                points_per_octave,
                start,
                stop,
            } => DcSweepSpec::octave(*start, *stop, *points_per_octave)
                .points_bounded_with_abort(max_values, abort),
            StepSweep::List(values) => {
                copy_sweep_values_controlled(values, max_values, true, abort)
            }
            StepSweep::Data { .. } => Ok(Vec::new()),
        }
    }
}

#[cfg(test)]
mod controlled_step_sweep_tests {
    use super::*;

    #[test]
    fn adjacent_linear_endpoints_preserve_the_authored_start() {
        for (start, stop) in [(1.0, 1.0_f64.next_up()), (1.0_f64.next_up(), 1.0)] {
            let sweep = StepSweep::Linear {
                start,
                stop,
                step: stop - start,
            };
            assert_eq!(sweep.values_bounded(2).unwrap(), vec![start, stop]);
        }
    }

    #[test]
    fn linear_grids_reject_sub_ulp_increments() {
        for (start, stop, step) in [(1.0, 2.0, 1e-50), (2.0, 1.0, -1e-50)] {
            assert_eq!(
                StepSweep::Linear { start, stop, step }.values_bounded(100),
                Err(SweepPointGenerationError::UnrepresentableSpacing)
            );
        }
    }

    #[test]
    fn finite_linear_points_survive_an_overflowing_intermediate_product() {
        for sign in [-1.0, 1.0] {
            let start = -sign * Value::MAX;
            let stop = sign * Value::MAX;
            assert_eq!(
                DcSweepSpec::linear(start, stop, stop)
                    .points_bounded_with_abort(3, &NoAbort)
                    .unwrap(),
                vec![start, 0.0, stop]
            );
        }
    }

    #[test]
    fn logarithmic_grids_preserve_extreme_authored_endpoints() {
        for sweep in [
            DcSweepSpec::decade(Value::MAX / 1000.0, Value::MAX, 32),
            DcSweepSpec::octave(Value::MAX / 1024.0, Value::MAX, 32),
        ] {
            let values = sweep.points_bounded_with_abort(400, &NoAbort).unwrap();
            assert_eq!(values[0], sweep.start);
            assert_eq!(values.last(), Some(&sweep.stop));
            assert!(values.iter().all(|value| value.is_finite()));
            assert!(values.windows(2).all(|pair| pair[0] < pair[1]));
        }
    }

    #[test]
    fn logarithmic_sweeps_do_not_overflow_the_intermediate_ratio() {
        for sweep in [
            DcSweepSpec::decade(1e-300, 1e300, 1),
            DcSweepSpec::octave(2.0_f64.powi(-1000), 2.0_f64.powi(1000), 1),
        ] {
            let values = sweep.points_bounded_with_abort(2001, &NoAbort).unwrap();
            assert_eq!(values[0], sweep.start);
            assert!(values.iter().all(|value| value.is_finite() && *value > 0.0));
            assert!(values.windows(2).all(|pair| pair[1] > pair[0]));
            assert!((values.last().unwrap() / sweep.stop - 1.0).abs() < 1e-12);
        }
    }

    #[test]
    fn linear_sweeps_never_overshoot_a_nonintegral_endpoint() {
        let values = StepSweep::Linear {
            start: 0.0,
            stop: 1.0,
            step: 0.6,
        }
        .values_bounded(3)
        .unwrap();
        assert_eq!(values, vec![0.0, 0.6]);
    }

    #[test]
    fn bounded_step_grids_exactly_match_compatibility_generation() {
        let sweeps = [
            StepSweep::Linear {
                start: -1.0,
                stop: 1.0,
                step: 0.25,
            },
            StepSweep::Decade {
                points_per_decade: 5,
                start: 1.0,
                stop: 10_001.0,
            },
            StepSweep::Octave {
                points_per_octave: 3,
                start: 1.0,
                stop: 8.0,
            },
            StepSweep::List(vec![3.0, 1.0, 4.0, 1.5]),
        ];

        for sweep in sweeps {
            let expected = sweep.values();
            let bounded = sweep
                .values_bounded_with_abort(expected.len(), &NoAbort)
                .expect("exact compatibility grid fits its bound");
            assert_eq!(bounded, expected, "grid changed for {sweep:?}");

            let error = sweep
                .values_bounded_with_abort(expected.len() - 1, &NoAbort)
                .expect_err("too-small bound must reject the whole grid");
            assert!(matches!(
                error,
                SweepPointGenerationError::LimitExceeded { .. }
            ));
        }

        let decade = StepSweep::Decade {
            points_per_decade: 5,
            start: 1.0,
            stop: 10_001.0,
        }
        .values();
        assert_eq!(decade.len(), 21);
        assert!((decade[20] - 10_000.0).abs() <= 1.0e-10);
    }

    #[test]
    fn linear_sweep_tolerance_scales_below_the_atto_range() {
        let sweep = StepSweep::Linear {
            start: 1.0e-20,
            stop: 3.0e-20,
            step: 1.0e-20,
        };
        let expected = vec![1.0e-20, 2.0e-20, 3.0e-20];
        assert_eq!(sweep.values(), expected);
        assert_eq!(
            sweep.values_bounded(3).expect("three tiny points fit"),
            expected
        );
        assert!(matches!(
            sweep.values_bounded(2),
            Err(SweepPointGenerationError::LimitExceeded {
                requested: 3,
                limit: 2
            })
        ));

        let min_subnormal = f64::from_bits(1);
        let subnormal = StepSweep::Linear {
            start: min_subnormal,
            stop: f64::from_bits(3),
            step: min_subnormal,
        }
        .values_bounded(3)
        .expect("three subnormal points fit");
        assert_eq!(
            subnormal
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn linear_sweep_termination_is_overflow_safe_at_finite_extremes() {
        for (start, stop, step) in [
            (f64::MAX * 0.90, f64::MAX, f64::MAX * 0.06),
            (-f64::MAX * 0.90, -f64::MAX, -f64::MAX * 0.06),
        ] {
            let values = StepSweep::Linear { start, stop, step }
                .values_bounded(3)
                .expect("finite extreme grid terminates before overflow");
            assert_eq!(values.len(), 2);
            assert_eq!(values[0].to_bits(), start.to_bits());
            assert!(values.iter().all(|value| value.is_finite()));
        }
    }

    #[test]
    fn list_compatibility_is_unbounded_while_controlled_generation_rejects() {
        let sweep = DcSweepSpec::list(vec![1.0, 2.0, 3.0, 4.0]);
        assert_eq!(sweep.points(), vec![1.0, 2.0, 3.0, 4.0]);
        assert!(matches!(
            sweep.points_bounded_with_abort(3, &NoAbort),
            Err(SweepPointGenerationError::LimitExceeded {
                requested: 4,
                limit: 3
            })
        ));
    }

    #[test]
    fn inconsistent_sweep_direction_runs_only_the_authored_start_point() {
        for sweep in [
            DcSweepSpec::linear(100.0, 1.0, 1.0),
            DcSweepSpec::linear(1.0, 100.0, -1.0),
            DcSweepSpec::decade(100.0, 1.0, 4),
            DcSweepSpec::octave(100.0, 1.0, 4),
        ] {
            assert_eq!(sweep.points(), vec![sweep.start]);
            assert_eq!(
                sweep
                    .points_bounded_with_abort(1, &NoAbort)
                    .expect("one authored start point fits the resource bound"),
                vec![sweep.start]
            );
            assert!(matches!(
                sweep.points_bounded_with_abort(0, &NoAbort),
                Err(SweepPointGenerationError::LimitExceeded {
                    requested: 1,
                    limit: 0
                })
            ));
        }
    }

    #[test]
    fn bounded_step_generation_honors_delayed_cancellation() {
        let sweep = StepSweep::List((0..128).map(|value| value as Value).collect());
        let abort = crate::abort_signal::CountingAbort::new(1);
        assert!(matches!(
            sweep.values_bounded_with_abort(128, &abort),
            Err(SweepPointGenerationError::Aborted)
        ));
        assert!(abort.count() >= 2);
    }

    #[test]
    fn bounded_log_grid_honors_the_callers_resource_ceiling() {
        let sweep = StepSweep::Decade {
            points_per_decade: 2_000_001,
            start: 1.0,
            stop: 10.0,
        };
        let values = sweep
            .values_bounded_with_abort(2_000_002, &NoAbort)
            .expect("explicit ceiling above the default permits the requested grid");
        assert_eq!(values.len(), 2_000_002);
    }
}

/// Which loop a pair of probes breaks: the two halves driven in opposite
/// phase (the differential loop) or in phase (the common-mode loop).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StbLoopMode {
    Differential,
    CommonMode,
}

impl StbLoopMode {
    /// The second probe's drive relative to the first's.
    pub const fn sign(self) -> f64 {
        match self {
            Self::Differential => -1.0,
            Self::CommonMode => 1.0,
        }
    }
}

/// The steady state a `.STB` card measures its loop gain around.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StbCarrier {
    /// The DC operating point, or the transient state `ACTIMES=` or
    /// `CHECKPOINT=` names.
    #[default]
    OperatingPoint,
    /// `FROM=HB`: the periodic steady state of the nearest preceding `.HB`.
    /// The loop is broken at the probe for the swept frequency, sideband
    /// zero, alone; every path the pump converts through another sideband
    /// stays closed.
    HarmonicBalance,
    /// `FROM=PSS`: the periodic steady state of the nearest preceding
    /// shooting `.PSS`, its loop broken as `FROM=HB` breaks it.
    Shooting,
}

/// The sign a `.STB` card reports its loop gain with. The margins are the
/// same numbers either way; only the swept loop gain, its phase and its
/// Nyquist contour change sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StbLoopGain {
    /// `LOOPGAIN=RATIO`: the return ratio T of Tian's method, positive at DC
    /// around a negative-feedback loop. Its phase starts near 0 degrees, the
    /// phase margin is 180 degrees plus its phase at unity gain, and the
    /// loop is unstable where it reaches -1.
    #[default]
    ReturnRatio,
    /// `LOOPGAIN=TRANSMISSION`: the loop transmission -T, negative at DC
    /// around a negative-feedback loop. Its phase starts near 180 degrees,
    /// the phase margin is its phase at unity gain, and the loop is unstable
    /// where it reaches +1. This is the loop gain Spectre's `stb` reports.
    Transmission,
}

/// The second probe of a differential `.STB` card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StbProbePair {
    /// The 0 V source in the other half of the loop.
    pub second: String,
    pub mode: StbLoopMode,
}

/// The frequency sweep of a swept `.TF` card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TfSweep {
    pub variation: FreqVariation,
    pub points: usize,
    pub start_freq: Value,
    pub stop_freq: Value,
}

/// Frequency variation type for AC/noise analysis
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreqVariation {
    /// Linear sweep
    Lin,
    /// Octave sweep
    Oct,
    /// Decade sweep
    Dec,
}

/// Transfer type for .PZ analysis
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoleZeroTransferType {
    /// Voltage transfer function
    Voltage,
    /// Current transfer function
    Current,
}

/// Analysis mode for .PZ analysis
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoleZeroAnalysisType {
    /// Compute both poles and zeros
    PoleZero,
    /// Compute poles only
    PolesOnly,
    /// Compute zeros only
    ZerosOnly,
}

/// AC sweep configuration for sensitivity analysis
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SensitivityAcSweep {
    pub variation: FreqVariation,
    pub points: usize,
    pub start_freq: Value,
    pub stop_freq: Value,
}

//======================================================================// Initial Conditions
//======================================================================
/// Startup directive that supplied a node-voltage seed or hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartupDirectiveKind {
    Ic,
    NodeSet,
}

impl StartupDirectiveKind {
    pub fn as_spice_directive(self) -> &'static str {
        match self {
            Self::Ic => ".IC",
            Self::NodeSet => ".NODESET",
        }
    }
}

/// Semantic stage at which a startup diagnostic is established.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartupDiagnosticStage {
    Parse,
    StartupTopology,
}

/// Stable, typed startup-directive diagnostic code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartupDiagnosticCode {
    EmptyDirective,
    UndefinedNode,
    ScopedGlobalNode,
}

impl StartupDiagnosticCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EmptyDirective => "startup-empty-directive",
            Self::UndefinedNode => "startup-undefined-node",
            Self::ScopedGlobalNode => "startup-scoped-global-node",
        }
    }

    pub fn stage(self) -> StartupDiagnosticStage {
        match self {
            Self::EmptyDirective | Self::ScopedGlobalNode => StartupDiagnosticStage::Parse,
            Self::UndefinedNode => StartupDiagnosticStage::StartupTopology,
        }
    }
}

/// Source scope that owns a startup directive card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupDirectiveScope {
    TopLevel,
    Subcircuit {
        /// Qualified definition name (nested definitions use `PARENT:CHILD`).
        qualified_definition: String,
        /// Deterministic concrete instance paths after hierarchy expansion.
        qualified_instances: Vec<String>,
    },
}

/// Whether a startup card or one of its entries affects simulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartupDirectiveDisposition {
    Applied,
    PartiallyApplied,
    Ignored(StartupDiagnosticCode),
    /// The assignment named a real node, but a later card assigned every one
    /// of the same concrete targets and owns them instead.
    ///
    /// This is a resolution, not a defect: both reference simulators write a
    /// single-ended startup assignment into a per-node map, so the last card
    /// naming a node wins and neither reports a diagnostic. The entry is kept
    /// with full provenance and contributes nothing to execution.
    Superseded,
}

/// One ordered `V(node)=value` assignment retained for diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct StartupDirectiveEntry {
    /// Node spelling exactly as parsed from the authored card.
    pub(crate) authored_node: String,
    /// Parser-normalized node spelling used by the existing numeric startup
    /// representation. Kept distinct so diagnostics never alter execution.
    pub(crate) execution_node: String,
    /// Optional negative terminal of a differential `V(positive,negative)`
    /// startup constraint. `None` is the canonical single-ended form.
    pub(crate) authored_reference: Option<String>,
    pub(crate) execution_reference: Option<String>,
    /// Case- and hierarchy-separator-normalized node identity.
    pub(crate) canonical_node: String,
    pub(crate) canonical_reference: Option<String>,
    /// Concrete execution node after hierarchy expansion, when applicable.
    pub(crate) qualified_nodes: Vec<String>,
    /// Concrete negative terminals aligned one-for-one with
    /// [`Self::qualified_nodes`]. Ground is retained as `0`.
    pub(crate) qualified_references: Vec<Option<String>>,
    pub(crate) disposition: StartupDirectiveDisposition,
    /// Immutable parsed payload used to rebuild the effective execution
    /// vectors transactionally during semantic revalidation.
    pub(crate) voltage: Value,
    pub(crate) voltage_expr: Option<String>,
}

impl StartupDirectiveEntry {
    pub fn authored_node(&self) -> &str {
        &self.authored_node
    }

    pub fn execution_node(&self) -> &str {
        &self.execution_node
    }

    pub fn authored_reference(&self) -> Option<&str> {
        self.authored_reference.as_deref()
    }

    pub fn execution_reference(&self) -> Option<&str> {
        self.execution_reference.as_deref()
    }

    pub fn canonical_node(&self) -> &str {
        &self.canonical_node
    }

    pub fn canonical_reference(&self) -> Option<&str> {
        self.canonical_reference.as_deref()
    }

    pub fn qualified_nodes(&self) -> &[String] {
        &self.qualified_nodes
    }

    pub fn qualified_references(&self) -> &[Option<String>] {
        &self.qualified_references
    }

    pub fn disposition(&self) -> StartupDirectiveDisposition {
        self.disposition
    }

    pub fn voltage(&self) -> Value {
        self.voltage
    }
}

/// One physical `.IC` or `.NODESET` card with its ordered assignments.
///
/// Empty cards are retained with an empty `entries` vector. This sidecar owns
/// diagnostic provenance only; execution continues to use
/// [`InitialCondition`] and [`NodeSet`].
#[derive(Debug, Clone, PartialEq)]
pub struct StartupDirectiveRecord {
    pub(crate) kind: StartupDirectiveKind,
    pub(crate) origin: super::NetlistSourceLocation,
    pub(crate) scope: StartupDirectiveScope,
    pub(crate) entries: Vec<StartupDirectiveEntry>,
    pub(crate) disposition: StartupDirectiveDisposition,
}

impl StartupDirectiveRecord {
    pub fn kind(&self) -> StartupDirectiveKind {
        self.kind
    }

    pub fn origin(&self) -> &super::NetlistSourceLocation {
        &self.origin
    }

    pub fn scope(&self) -> &StartupDirectiveScope {
        &self.scope
    }

    pub fn entries(&self) -> &[StartupDirectiveEntry] {
        &self.entries
    }

    pub fn disposition(&self) -> StartupDirectiveDisposition {
        self.disposition
    }
}

/// Typed warning projection derived deterministically from startup records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupDiagnostic {
    pub code: StartupDiagnosticCode,
    pub stage: StartupDiagnosticStage,
    pub kind: StartupDirectiveKind,
    pub origins: Vec<super::NetlistSourceLocation>,
    pub scopes: Vec<StartupDirectiveScope>,
    /// Canonical affected nodes, sorted and deduplicated. Empty-directive
    /// warnings naturally retain an empty vector.
    pub canonical_nodes: Vec<String>,
}

/// Initial condition specification
#[derive(Debug, Clone)]
pub struct InitialCondition {
    /// Positive node name.
    pub node: String,
    /// Optional negative terminal. `None` means ground.
    pub reference: Option<String>,
    /// Initial voltage
    pub voltage: Value,
    /// Deferred voltage expression for subcircuit-scoped startup directives.
    pub voltage_expr: Option<String>,
}

/// One device-targeted initial-condition override from Xyce's `.INITCOND`
/// directive.
///
/// Device names are retained exactly as authored for diagnostics. Matching is
/// case-insensitive and treats Xyce's `:` hierarchy separator as equivalent to
/// RSpice's canonical `.` separator when the hierarchy is flattened.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInitialConditionEntry {
    /// Fully qualified device name, for example `XINV1:MN1`.
    pub device: String,
    /// Device-specific `IC=` vector in authored order.
    pub values: Vec<Value>,
    /// Exact source record that supplied this entry.
    pub origin: super::NetlistSourceLocation,
}

/// Origin of a device-targeted `.INITCOND` data set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceInitialConditionSource {
    /// Values were authored directly on the `.INITCOND` card.
    Inline,
    /// Values were loaded from an external text resource.
    File {
        /// Path exactly as authored on the `.INITCOND FILE` card.
        requested_path: String,
        /// Canonical provider identity after successful resolution.
        resolved_path: Option<std::path::PathBuf>,
        /// BLAKE3 identity of the exact decoded source text consumed by the
        /// parser.
        content_identity: Option<String>,
    },
}

/// Typed representation of one netlist-wide `.INITCOND` directive.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInitialConditionDirective {
    /// Exact source location of the directive itself.
    pub origin: super::NetlistSourceLocation,
    /// Inline or external-file provenance.
    pub source: DeviceInitialConditionSource,
    /// Resolved entries. External-file directives remain empty until a source
    /// provider resolves them.
    pub entries: Vec<DeviceInitialConditionEntry>,
}

/// Nodeset hint for operating point
#[derive(Debug, Clone)]
pub struct NodeSet {
    /// Positive node name.
    pub node: String,
    /// Optional negative terminal. `None` means ground.
    pub reference: Option<String>,
    /// Suggested voltage
    pub voltage: Value,
    /// Deferred voltage expression for subcircuit-scoped startup directives.
    pub voltage_expr: Option<String>,
}

//======================================================================// Simulation Options
//======================================================================
/// Device designator selected by Xyce `.PREPROCESS REMOVEUNUSED`.
///
/// The variants are intentionally limited to the eight device families Xyce
/// 7.10 accepts. Keeping this typed prevents an unknown designator from
/// becoming an inert string that silently changes preprocessing behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RemoveUnusedDeviceType {
    Capacitor,
    Diode,
    CurrentSource,
    Inductor,
    Mosfet,
    Bjt,
    Resistor,
    VoltageSource,
}

impl RemoveUnusedDeviceType {
    /// Parse one canonical one-letter Xyce selector.
    pub fn from_xyce_selector(selector: &str) -> Option<Self> {
        match selector.to_ascii_uppercase().as_str() {
            "C" => Some(Self::Capacitor),
            "D" => Some(Self::Diode),
            "I" => Some(Self::CurrentSource),
            "L" => Some(Self::Inductor),
            "M" => Some(Self::Mosfet),
            "Q" => Some(Self::Bjt),
            "R" => Some(Self::Resistor),
            "V" => Some(Self::VoltageSource),
            _ => None,
        }
    }

    /// Canonical Xyce spelling used in diagnostics and serialization.
    pub fn xyce_selector(self) -> &'static str {
        match self {
            Self::Capacitor => "C",
            Self::Diode => "D",
            Self::CurrentSource => "I",
            Self::Inductor => "L",
            Self::Mosfet => "M",
            Self::Bjt => "Q",
            Self::Resistor => "R",
            Self::VoltageSource => "V",
        }
    }
}

/// Normalized device-family selection for `.PREPROCESS REMOVEUNUSED`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RemoveUnusedPolicy {
    /// Selected families. A set makes repeated authored selectors idempotent
    /// and keeps semantic/checkpoint identity deterministic.
    pub device_types: std::collections::BTreeSet<RemoveUnusedDeviceType>,
}

/// Xyce `.PREPROCESS ADDRESISTORS` connectivity category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum XyceAddResistorMode {
    OneTerminal,
    NoDcPath,
}

impl XyceAddResistorMode {
    pub fn xyce_keyword(self) -> &'static str {
        match self {
            Self::OneTerminal => "ONETERMINAL",
            Self::NoDcPath => "NODCPATH",
        }
    }
}

/// One root-authored ADDRESISTORS mode and its unevaluated resistance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XyceAddResistorSpec {
    /// Exact logical token retained from the root netlist.
    pub raw_resistance: String,
    /// Root physical line that selected this mode.
    pub source_line: usize,
}

/// Typed root-wide Xyce ADDRESISTORS selection.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct XyceAddResistorsPolicy {
    pub one_terminal: Option<XyceAddResistorSpec>,
    pub no_dc_path: Option<XyceAddResistorSpec>,
}

impl XyceAddResistorsPolicy {
    pub fn spec(&self, mode: XyceAddResistorMode) -> Option<&XyceAddResistorSpec> {
        match mode {
            XyceAddResistorMode::OneTerminal => self.one_terminal.as_ref(),
            XyceAddResistorMode::NoDcPath => self.no_dc_path.as_ref(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.one_terminal.is_none() && self.no_dc_path.is_none()
    }
}

impl RemoveUnusedPolicy {
    pub fn contains(&self, device_type: RemoveUnusedDeviceType) -> bool {
        self.device_types.contains(&device_type)
    }

    pub fn is_empty(&self) -> bool {
        self.device_types.is_empty()
    }
}

/// Ngspice-style XSPICE auto-bridge template from `pre_set auto_bridge_* = (...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XspiceAutoBridgeTemplate {
    pub key: String,
    pub setup_card: String,
    pub device_card: String,
    pub max_nodes: Option<usize>,
}

/// Ngspice-style XSPICE auto-bridge parameter selector from
/// `pre_set auto_bridge_parm_* = <param>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XspiceAutoBridgeParamName {
    pub node_type: String,
    pub param_name: String,
}

/// One Xyce `.OPTIONS RESTART` checkpoint-interval transition.
///
/// `time` is the simulation time at which `interval` becomes the checkpoint
/// cadence. Both values are stored in seconds. The parser requires transition
/// times to be finite, nonnegative, and strictly increasing, and intervals to
/// be finite and positive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct XyceRestartInterval {
    /// Simulation time at which this checkpoint cadence takes effect.
    pub time: Value,
    /// Positive checkpoint cadence from `time` until the next transition.
    pub interval: Value,
}

/// One Xyce `.OPTIONS OUTPUT INITIAL_INTERVAL` cadence transition.
///
/// `time` is the simulation time at which `interval` becomes the output
/// cadence. Interval output is a presentation schedule: Xyce interpolates
/// output rows from accepted transient history rather than forcing solver
/// breakpoints at every requested row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct XyceOutputInterval {
    /// Simulation time at which this output cadence takes effect.
    pub time: Value,
    /// Positive output cadence from `time` until the next transition.
    pub interval: Value,
}

/// Typed Xyce 7.10 `.OPTIONS OUTPUT INITIAL_INTERVAL` schedule.
#[derive(Debug, Clone, PartialEq)]
pub struct XyceOutputIntervalSchedule {
    /// Positive cadence before the first transition.
    pub initial_interval: Value,
    /// Ordered output-cadence transitions.
    pub intervals: Vec<XyceOutputInterval>,
}

/// One ordered Xyce interval-output event and the accepted step that supplies
/// its solution state.
#[derive(Debug, Clone, Copy, PartialEq)]
#[doc(hidden)]
pub struct XyceOutputEvent {
    pub output_time: Value,
    pub accepted_index: usize,
    pub interpolation_time: Option<Value>,
}

/// Output-grid validation and policy failures retain distinct typed causes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OutputScheduleError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    ResourceLimit(#[from] crate::resource::ResourceLimitError),
}

impl From<String> for OutputScheduleError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

impl From<&str> for OutputScheduleError {
    fn from(message: &str) -> Self {
        Self::Invalid(message.to_owned())
    }
}

impl XyceOutputIntervalSchedule {
    /// Replay Xyce 7.10's interval-output scheduler over accepted transient
    /// steps.
    ///
    /// Xyce's exact output grid is accepted-step dependent once cadence
    /// transitions are present: it drains missed targets by repeated addition,
    /// then recomputes the following target from the accepted step. Keeping the
    /// accepted grid here preserves those IEEE-754 details. The first accepted
    /// step at or after `output_start_time` is emitted without interpolation,
    /// matching Xyce's TSTART handling.
    #[doc(hidden)]
    pub fn output_events(
        &self,
        accepted_times: &[Value],
        output_start_time: Value,
        final_time: Value,
        max_points: usize,
    ) -> Result<Vec<XyceOutputEvent>, OutputScheduleError> {
        let mut output = XyceIntervalOutput::new(self, output_start_time, final_time, max_points)?;
        let mut events = Vec::new();
        for (index, &time) in accepted_times.iter().enumerate() {
            output.accept(time, index + 1 == accepted_times.len(), &mut |event| {
                events.push(event);
            })?;
        }
        output.finish()?;
        Ok(events)
    }
}

/// Xyce 7.10's interval-output scheduler fed one accepted transient step at a
/// time, so an output can be scheduled from a run's accepted times as they are
/// read rather than from the whole grid held at once.
/// [`XyceOutputIntervalSchedule::output_events`] is this fed the whole grid.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct XyceIntervalOutput<'s> {
    schedule: &'s XyceOutputIntervalSchedule,
    output_start_time: Value,
    final_time: Value,
    max_points: usize,
    /// The run's first accepted time, once it is fed.
    run_initial_time: Option<Value>,
    previous_time: Option<Value>,
    /// The index the next accepted step has.
    index: usize,
    /// The first accepted time at or after the output start, once it is fed.
    first_time: Option<Value>,
    /// Accepted steps fed at or after the output start.
    window_steps: usize,
    next_output_time: Value,
    update_additions: usize,
    emitted: usize,
    last_output: Option<Value>,
    /// Whether the step at the final time has been fed.
    finished: bool,
}

impl<'s> XyceIntervalOutput<'s> {
    /// A scheduler for `schedule`'s output from `output_start_time` to
    /// `final_time`, emitting at most `max_points` events.
    pub fn new(
        schedule: &'s XyceOutputIntervalSchedule,
        output_start_time: Value,
        final_time: Value,
        max_points: usize,
    ) -> Result<Self, OutputScheduleError> {
        if !output_start_time.is_finite()
            || !final_time.is_finite()
            || output_start_time < 0.0
            || final_time < output_start_time
        {
            return Err(format!(
                "invalid Xyce interval-output window [{output_start_time}, {final_time}]"
            )
            .into());
        }
        if !schedule.initial_interval.is_finite() || schedule.initial_interval <= 0.0 {
            return Err("Xyce output initial interval must be finite and positive".into());
        }
        let mut previous_transition = None;
        for (index, transition) in schedule.intervals.iter().enumerate() {
            if !transition.time.is_finite()
                || transition.time < 0.0
                || previous_transition.is_some_and(|previous| transition.time <= previous)
            {
                return Err(format!(
                    "Xyce output transition {index} time must be finite, nonnegative, and strictly increasing"
                ).into());
            }
            if !transition.interval.is_finite() || transition.interval <= 0.0 {
                return Err(format!(
                    "Xyce output transition {index} interval must be finite and positive"
                )
                .into());
            }
            previous_transition = Some(transition.time);
        }
        Ok(Self {
            schedule,
            output_start_time,
            final_time,
            max_points,
            run_initial_time: None,
            previous_time: None,
            index: 0,
            first_time: None,
            window_steps: 0,
            next_output_time: 0.0,
            update_additions: 0,
            emitted: 0,
            last_output: None,
            finished: false,
        })
    }

    /// Feed the next accepted time, `last` when the run accepted no later
    /// step, and pass the output events it makes due to `emit`, in order.
    pub fn accept(
        &mut self,
        current_time: Value,
        last: bool,
        emit: &mut impl FnMut(XyceOutputEvent),
    ) -> Result<(), OutputScheduleError> {
        let accepted_index = self.index;
        self.index += 1;
        let run_initial_time = match self.run_initial_time {
            Some(time) => time,
            None => {
                if !current_time.is_finite() || current_time < 0.0 {
                    return Err("Xyce interval output has an invalid run initial time".into());
                }
                self.run_initial_time = Some(current_time);
                self.next_output_time = current_time;
                current_time
            }
        };
        if let Some(previous) = self.previous_time.replace(current_time)
            && (!current_time.is_finite() || current_time <= previous)
        {
            return Err(
                "Xyce interval output requires finite, strictly increasing accepted times".into(),
            );
        }
        if self.finished {
            return Ok(());
        }
        // Xyce finishes a run once its clock is within 1e-10 of the span of
        // the final time (N_TIA_StepErrorControl.h:158-163), so the last
        // accepted step may sit just short of it. No row is due there: the
        // cadence target stays clamped to the final time the run never reached.
        let final_time = self.final_time;
        let at_final = match current_time.total_cmp(&final_time) {
            std::cmp::Ordering::Equal => true,
            std::cmp::Ordering::Less
                if !last
                    || final_time - current_time < 1.0e-10 * (final_time - run_initial_time) =>
            {
                last
            }
            _ => {
                return Err(format!(
                    "accepted transient grid does not contain final output time {final_time}"
                )
                .into());
            }
        };
        if current_time < self.output_start_time {
            if at_final {
                return Err("Xyce interval output selected no accepted steps".into());
            }
            return Ok(());
        }
        self.finished = at_final;
        let accepted_offset = self.window_steps;
        self.window_steps += 1;
        self.first_time.get_or_insert(current_time);

        let schedule = self.schedule;
        let tolerance = 2.0 * Value::EPSILON;
        let first_transition = schedule.intervals.first().map(|transition| transition.time);
        let output_is_due = current_time >= self.next_output_time
            || (current_time - self.next_output_time).abs() < tolerance;
        if !output_is_due {
            return Ok(());
        }

        if accepted_offset == 0 {
            self.push(current_time, accepted_index, false, emit)?;
        } else if first_transition.is_none_or(|first| current_time <= first) {
            let mut interpolation_time = self.next_output_time;
            while interpolation_time < current_time && current_time - interpolation_time > tolerance
            {
                self.push(interpolation_time, accepted_index, true, emit)?;
                let next = interpolation_time + schedule.initial_interval;
                if !next.is_finite() || next <= interpolation_time {
                    return Err(format!(
                        "Xyce output cadence cannot advance beyond {interpolation_time:.17e}s"
                    )
                    .into());
                }
                interpolation_time = next;
            }
            if interpolation_time - current_time <= tolerance {
                self.push(current_time, accepted_index, false, emit)?;
            }
            if interpolation_time - final_time > tolerance {
                self.push(final_time, accepted_index, false, emit)?;
            }
        } else {
            let mut active_index = schedule
                .intervals
                .partition_point(|transition| transition.time <= self.next_output_time)
                .saturating_sub(1);
            let mut interpolation_time = self.next_output_time;
            while interpolation_time <= current_time {
                let interpolate = current_time - interpolation_time >= tolerance;
                self.push(interpolation_time, accepted_index, interpolate, emit)?;
                let next = interpolation_time + schedule.intervals[active_index].interval;
                if !next.is_finite() || next <= interpolation_time {
                    return Err(format!(
                        "Xyce output cadence cannot advance beyond {interpolation_time:.17e}s"
                    )
                    .into());
                }
                interpolation_time = next;
                if let Some(next_interval) = schedule.intervals.get(active_index + 1)
                    && interpolation_time >= next_interval.time
                {
                    active_index += 1;
                    interpolation_time = next_interval.time;
                }
            }
        }

        let mut next_output_time = self.next_output_time;
        next_output_time = if schedule.intervals.is_empty() {
            while next_output_time < current_time
                || (current_time - next_output_time).abs() < tolerance
            {
                crate::resource::ResourceLimitError::ensure(
                    crate::resource::ResourceKind::ResultValues,
                    self.update_additions.saturating_add(1),
                    self.max_points,
                )?;
                let next = next_output_time + schedule.initial_interval;
                if !next.is_finite() || next <= next_output_time {
                    return Err(format!(
                        "Xyce output cadence cannot advance beyond {next_output_time:.17e}s"
                    )
                    .into());
                }
                next_output_time = next;
                self.update_additions = self.update_additions.saturating_add(1);
            }
            next_output_time
        } else if current_time < schedule.intervals[0].time {
            while next_output_time <= current_time {
                crate::resource::ResourceLimitError::ensure(
                    crate::resource::ResourceKind::ResultValues,
                    self.update_additions.saturating_add(1),
                    self.max_points,
                )?;
                let next = next_output_time + schedule.initial_interval;
                if !next.is_finite() || next <= next_output_time {
                    return Err(format!(
                        "Xyce output cadence cannot advance beyond {next_output_time:.17e}s"
                    )
                    .into());
                }
                next_output_time = next;
                self.update_additions = self.update_additions.saturating_add(1);
            }
            next_output_time.min(schedule.intervals[0].time)
        } else {
            let active_index = schedule
                .intervals
                .partition_point(|transition| transition.time <= current_time)
                - 1;
            let active = schedule.intervals[active_index];
            let quotient = (current_time - active.time) / active.interval;
            if !quotient.is_finite() || quotient < 0.0 || quotient >= f64::from(i32::MAX) {
                return Err("Xyce output cadence step index exceeds its supported range".into());
            }
            let step = quotient as i32;
            let candidate = active.time + f64::from(step + 1) * active.interval;
            schedule
                .intervals
                .get(active_index + 1)
                .map_or(candidate, |next| candidate.min(next.time))
        };
        if next_output_time >= final_time {
            next_output_time = final_time;
        }
        self.next_output_time = next_output_time;
        Ok(())
    }

    /// Check the schedule reached its final time, once every accepted time is
    /// fed.
    pub fn finish(&self) -> Result<(), OutputScheduleError> {
        if self.run_initial_time.is_none() {
            return Err("Xyce interval output requires accepted transient steps".into());
        }
        if !self.finished {
            return Err(format!(
                "accepted transient grid does not contain final output time {}",
                self.final_time
            )
            .into());
        }
        Ok(())
    }

    fn push(
        &mut self,
        time: Value,
        accepted_index: usize,
        interpolate: bool,
        emit: &mut impl FnMut(XyceOutputEvent),
    ) -> Result<(), OutputScheduleError> {
        if !time.is_finite()
            || self.first_time.is_none_or(|first| time < first)
            || time > self.final_time
            || self.last_output.is_some_and(|previous| time < previous)
        {
            return Err(format!(
                "Xyce interval output produced a decreasing or out-of-window time {time:.17e}s"
            )
            .into());
        }
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ResultValues,
            self.emitted.saturating_add(1),
            self.max_points,
        )?;
        self.emitted += 1;
        self.last_output = Some(time);
        emit(XyceOutputEvent {
            output_time: time,
            accepted_index,
            interpolation_time: interpolate.then_some(time),
        });
        Ok(())
    }
}

/// Typed Xyce 7.10 `.OPTIONS RESTART` configuration.
///
/// Optional scalar fields distinguish an authored value from Xyce's package
/// default. This matters when option sets are layered: an override changes
/// only the fields it actually states. `intervals` preserves the authored
/// order of Xyce's untagged `<time> <interval>` pairs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct XyceRestartOptions {
    /// Whether serialized restart data should use Xyce's packed form.
    pub pack: Option<bool>,
    /// Whether restored time-integration options should be printed.
    pub print_timeint_options: Option<bool>,
    /// Prefix used when naming newly written checkpoint files.
    pub job: Option<String>,
    /// Time represented by an inferred restart filename.
    pub start_time: Option<Value>,
    /// Explicit checkpoint file to restore.
    pub file: Option<String>,
    /// Positive checkpoint cadence before the first interval transition.
    pub initial_interval: Option<Value>,
    /// Ordered checkpoint-cadence transitions.
    pub intervals: Vec<XyceRestartInterval>,
}

impl XyceRestartOptions {
    /// Merge another restart configuration, preferring its authored scalars.
    ///
    /// A non-empty schedule replaces the previous schedule as one coherent
    /// unit. Replacing rather than splicing avoids creating an order-dependent
    /// transition table when a caller layers a complete run configuration.
    pub fn merge(&mut self, other: &Self) {
        if other.pack.is_some() {
            self.pack = other.pack;
        }
        if other.print_timeint_options.is_some() {
            self.print_timeint_options = other.print_timeint_options;
        }
        if other.job.is_some() {
            self.job = other.job.clone();
        }
        if other.start_time.is_some() {
            self.start_time = other.start_time;
        }
        if other.file.is_some() {
            self.file = other.file.clone();
        }
        if other.initial_interval.is_some() {
            self.initial_interval = other.initial_interval;
        }
        if !other.intervals.is_empty() {
            self.intervals = other.intervals.clone();
        }
    }
}

/// Preconditioner selected by Xyce's `.OPTIONS LINSOL-HB PREC_TYPE`.
///
/// This enum contains only algorithms whose authored semantics RSpice can
/// preserve. Unsupported names fail parsing instead of silently selecting a
/// different harmonic-balance linear solve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XyceHbPreconditioner {
    /// Block-Jacobi preconditioning over the harmonic-balance block system.
    BlockJacobi,
}

/// Initial-state strategy selected by Xyce `.OPTIONS HBINT TAHB`.
///
/// Xyce 7.10 assigns distinct behavior to all three accepted integer modes:
/// direct frequency-domain initialization (`0`), a transient-assisted initial
/// trajectory (`1`), and a repeated DC operating-point initial state (`2`).
/// Keeping the authored mode typed lets an analysis reject a strategy it
/// cannot implement instead of silently running a different HB algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XyceHbTimeDomainMode {
    /// `TAHB=0`: enter the frequency-domain solve without a transient or DC
    /// initial-state construction.
    Direct,
    /// `TAHB=1`: construct the initial HB trajectory with a transient solve.
    TransientAssisted,
    /// `TAHB=2`: initialize every HB time point from a DC operating point.
    DcOperatingPoint,
}

impl XyceHbTimeDomainMode {
    /// Integer spelling accepted by Xyce 7.10's `TAHB` option.
    #[doc(hidden)]
    pub const fn xyce_value(self) -> usize {
        match self {
            Self::Direct => 0,
            Self::TransientAssisted => 1,
            Self::DcOperatingPoint => 2,
        }
    }
}

/// Compatibility mode selected by Xyce `.OPTIONS FFT FFT_MODE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum XyceFftMode {
    /// `FFT_MODE=0`: HSPICE-compatible symmetric windows and normalized
    /// magnitudes by default.
    #[default]
    HspiceCompatible,
    /// `FFT_MODE=1`: Spectre-compatible periodic windows and unnormalized
    /// magnitudes by default.
    SpectreCompatible,
}

impl XyceFftMode {
    /// Effective `.FFT FORMAT` when the directive does not specify one.
    #[doc(hidden)]
    pub const fn default_format(self) -> FftFormat {
        match self {
            Self::HspiceCompatible => FftFormat::Normalized,
            Self::SpectreCompatible => FftFormat::Unnormalized,
        }
    }

    /// Whether window functions use the periodic denominator `N` rather than
    /// the symmetric denominator `N-1`.
    #[doc(hidden)]
    pub const fn uses_periodic_windows(self) -> bool {
        matches!(self, Self::SpectreCompatible)
    }
}

/// Time-domain device-noise settings authored on a `.TRAN` card.
///
/// This is Spectre's `tran noisefmax=… noisefmin=… noiseseed=…
/// noisescale=…` family, spelled as SPICE keywords on the transient card:
/// `NOISEFMAX=` turns the run's device-noise injection on and fixes both the
/// sample interval `NT = 1/(2·fmax)` and the injected noise bandwidth.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransientNoiseConfig {
    /// Highest represented noise frequency in hertz. Finite and positive.
    pub fmax: Value,
    /// Lowest flicker frequency represented, in hertz. `None` means the run
    /// derives it as `1/tstop`, the longest period the run can resolve.
    pub fmin: Option<Value>,
    /// Seed for this analysis only, overriding `.OPTIONS SEED`.
    pub seed: Option<u64>,
    /// Multiplies every injected noise amplitude. One leaves the device
    /// models' own densities untouched; zero reproduces the deterministic
    /// run exactly.
    pub scale: Value,
}

impl TransientNoiseConfig {
    /// The keyword this card spells `fmax` with, for diagnostics.
    pub(crate) const FMAX_KEYWORD: &'static str = "NOISEFMAX";

    /// Validate the authored combination, naming the field that is wrong.
    #[doc(hidden)]
    pub fn validate(&self) -> Result<(), String> {
        if !self.fmax.is_finite() || self.fmax <= 0.0 {
            return Err(format!(
                "NOISEFMAX must be a positive finite frequency, found {}",
                self.fmax
            ));
        }
        if let Some(fmin) = self.fmin {
            if !fmin.is_finite() || fmin <= 0.0 {
                return Err(format!(
                    "NOISEFMIN must be a positive finite frequency, found {fmin}"
                ));
            }
            if fmin >= self.fmax {
                return Err(format!(
                    "NOISEFMIN ({fmin}) must be below NOISEFMAX ({})",
                    self.fmax
                ));
            }
        }
        if !self.scale.is_finite() || self.scale < 0.0 {
            return Err(format!(
                "NOISESCALE must be a finite nonnegative number, found {}",
                self.scale
            ));
        }
        Ok(())
    }
}

/// Which event nets and HDL signals a transient records: ngspice's `esave`
/// (`evtprint.c` `EVTsave`), widened to the signals inside an HDL design.
/// Without a card every event net is recorded, and the signals of an HDL
/// instance that connects to no net of the deck, a testbench, whose signals
/// are all a run of it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventSaveSelection {
    /// Every event net, and every signal inside each HDL instance down to
    /// `depth` levels of its design, all of them without one: `esave all
    /// [depth=n]`.
    All { depth: Option<u32> },
    /// No event net or HDL signal: `esave none`.
    None,
    /// These names, as the deck spells them: `esave n1 xtb.cnt xtb.y[3]
    /// xtb.* xtb [depth=n]`. Each is an event net or declared bus, an HDL
    /// signal (a port of a child instance, a bit of a vector), an HDL
    /// instance or scope (its signals, down to `depth` levels), or a pattern
    /// with `*` and `?` over all of these. A list that names an event net
    /// records only the event nets it names; one that names none records
    /// every event net beside the HDL signals it names.
    Nets {
        names: Vec<String>,
        depth: Option<u32>,
    },
}

/// How a plain `wreal` net combines several drivers: `.options
/// wreal_resolution=single|sum|avg|min|max`, Cadence's `-wreal_resolution`.
///
/// [`Self::Single`] is Verilog-AMS LRM 2.4 section 6.5.3's one driver of a
/// real-valued net, a second refused. The others read `wreal` as the
/// `wrealsum`, `wrealavg`, `wrealmin` or `wrealmax` net type. A net that
/// names its own resolution keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WrealResolution {
    /// One driver, a second refused: the LRM, and the default.
    #[default]
    Single,
    /// The sum of the drivers, as `wrealsum`.
    Sum,
    /// Their mean, as `wrealavg`.
    Average,
    /// The least of them, as `wrealmin`.
    Minimum,
    /// The greatest of them, as `wrealmax`.
    Maximum,
}

/// How a part tolerance spreads its parameter about the nominal value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PartToleranceDistribution {
    /// Normal, with the tolerance at `sigmas` standard deviations.
    Gaussian { sigmas: Value },
    /// Flat across nominal ± tolerance.
    Uniform,
}

/// `.TOLERANCE param rel [GAUSS [SIGMA n] | UNIFORM]`: one parameter's own
/// relative tolerance, the way a part's datasheet states it.
#[derive(Debug, Clone, PartialEq)]
pub struct PartTolerance {
    /// Upper-case parameter name.
    pub parameter: String,
    /// Relative tolerance: 0.05 is ±5 %.
    pub relative: Value,
    pub distribution: PartToleranceDistribution,
    /// Recording metadata from the schematic. The path is the placement,
    /// and the factor converts one deck draw into its physical R, L or C.
    /// A top-level draw already has physical units. A nested literal uses
    /// its exact nominal. Dynamic nested values keep the independent scale.
    pub physical: Option<(String, Value)>,
}

impl PartTolerance {
    /// Project the recorded quantity and return the factor for its samples.
    /// The sampler, parameter values and circuit always use deck units.
    #[must_use]
    pub fn recorded_quantity(
        &self,
        quantity: rspice_core_base::statistical_draws::VariedQuantity,
    ) -> (rspice_core_base::statistical_draws::VariedQuantity, Value) {
        use rspice_core_base::statistical_draws::{DrawOwner, DrawSpread};
        let mut quantity = quantity.as_part_tolerance();
        let Some((path, scale)) = &self.physical else {
            return (quantity, 1.0);
        };
        quantity.owner = DrawOwner::Instance(path.clone());
        quantity.parameter = "value".to_owned();
        quantity.nominal *= scale;
        quantity.spread = match quantity.spread {
            DrawSpread::StandardDeviation(s) => DrawSpread::StandardDeviation(s * scale.abs()),
            DrawSpread::HalfRange(s) => DrawSpread::HalfRange(s * scale.abs()),
        };
        (quantity, *scale)
    }
}

/// LTspice's `.TRAN ... STEADY`: the run ends once the circuit repeats
/// itself from one clock cycle to the next, after a few more whole cycles.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SteadyStateOptions {
    /// `.TRAN ... STEADY` asks for it.
    pub requested: bool,
    /// `.TRAN ... NODISCARD`: the points before steady state stay in the
    /// result; without it they are dropped, as LTspice drops them.
    pub keep_startup: bool,
    /// `.OPTIONS SSTOL`: the fraction of each element's swing over a cycle
    /// that its net charge or flux, and the state's remaining drift, must
    /// fall under.
    pub tolerance: Option<Value>,
    /// `.OPTIONS STSTDELAY`: no cycle ending before this time is tested.
    pub delay: Option<Value>,
    /// `.OPTIONS STSTCLOCKS`: the whole cycles run after steady state is
    /// detected; the run ends on the last one's closing edge.
    pub cycles: Option<usize>,
    /// `.OPTIONS STSTNODE`, RSpice's own: the switching node whose rising
    /// crossings clock a circuit that oscillates on its own.
    pub node: Option<String>,
}

impl SteadyStateOptions {
    /// LTspice's `sstol` default.
    pub const DEFAULT_TOLERANCE: Value = 1e-3;
    /// LTspice's `ststclocks` default.
    pub const DEFAULT_CYCLES: usize = 10;

    /// The tolerance in force.
    pub fn tolerance(&self) -> Value {
        self.tolerance.unwrap_or(Self::DEFAULT_TOLERANCE)
    }

    /// The time before which no cycle is tested.
    pub fn delay(&self) -> Value {
        self.delay.unwrap_or(0.0)
    }

    /// The whole cycles run after detection.
    pub fn cycles(&self) -> usize {
        self.cycles.unwrap_or(Self::DEFAULT_CYCLES)
    }

    /// Overlay the settings `other` states.
    pub fn merge(&mut self, other: &Self) {
        self.requested |= other.requested;
        self.keep_startup |= other.keep_startup;
        if other.tolerance.is_some() {
            self.tolerance = other.tolerance;
        }
        if other.delay.is_some() {
            self.delay = other.delay;
        }
        if other.cycles.is_some() {
            self.cycles = other.cycles;
        }
        if other.node.is_some() {
            self.node.clone_from(&other.node);
        }
    }
}

/// RSpice's own `.OPTIONS EFFINPUT=<source> EFFLOAD=<device>`: the input and the load of a
/// transient's efficiency report, where LTspice's rule (the circuit's one voltage source, its one
/// current source or a resistor named Rload) does not settle them. Naming either asks for the
/// report on any transient, as `.TRAN ... STEADY` does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EfficiencyOptions {
    /// `.OPTIONS EFFINPUT`: the device whose delivered power is the input power.
    pub input: Option<String>,
    /// `.OPTIONS EFFLOAD`: the device whose absorbed power is the output power.
    pub load: Option<String>,
}

impl EfficiencyOptions {
    /// Whether the deck names the input or the load.
    pub fn requested(&self) -> bool {
        self.input.is_some() || self.load.is_some()
    }

    /// Overlay the settings `other` states.
    pub fn merge(&mut self, other: &Self) {
        if other.input.is_some() {
            self.input.clone_from(&other.input);
        }
        if other.load.is_some() {
            self.load.clone_from(&other.load);
        }
    }
}

/// Simulation options from .OPTIONS command
///
/// Controls numerical parameters for simulation accuracy and convergence.
/// All fields are optional - unspecified values use engine defaults.
#[derive(Debug, Clone, Default)]
pub struct SimulationOptions {
    /// RSpice `.OPTIONS RSPICE_DIALECT=RSPICE|NGSPICE|XYCE|LTSPICE|QSPICE` selects
    /// device and numerical compatibility defaults, independently of the
    /// expression syntax chosen when parsing the deck.
    pub spice_dialect: Option<crate::config::SpiceDialect>,
    /// RSpice `.OPTIONS RSPICE_SOURCE=QSPICE|LTSPICE`, the program a drawn deck
    /// came from, and so the simulator whose defaults its sources' omitted
    /// fields ask for.
    pub source_simulator: Option<super::SourceSimulator>,
    /// The program named by `RSPICE_SOURCE` also decides how a VDMOS card's
    /// `subthres` reads, which the two programs differ on: QSPICE as
    /// the weak-inversion slope in volts (the default), LTspice as a current
    /// per volt of Vds.
    pub vdmos_subthres_is_ltspice: bool,
    /// A deck from either program leaves an `m=` on an `X` line whose
    /// subcircuit declares no `m` as an ordinary parameter that scales nothing:
    /// both give 1 mA where ngspice, Xyce and a native deck give 2 mA.
    pub undeclared_subcircuit_m_is_ignored: bool,
    /// Xyce `.OPTIONS FFT FFT_MODE=0|1` compatibility selection. Omission is
    /// mode 0: symmetric windows and normalized magnitudes by default.
    pub fft_mode: Option<XyceFftMode>,
    /// Xyce `.OPTIONS FFT FFT_ACCURATE=0|1`. Omission follows Xyce's enabled
    /// default and makes every FFT sample time a transient solver stop. Zero
    /// uses linear interpolation over accepted transient history; an output
    /// `INITIAL_INTERVAL` schedule also selects interpolation because Xyce
    /// defines those modes as incompatible.
    pub fft_accurate: Option<bool>,
    /// Xyce `.OPTIONS FFT FFTOUT=0|1`. This requests the optional ENOB/SFDR/
    /// SNR/SNDR/THD report (disabled when omitted). The engine retains these
    /// figures and the ranked harmonic list in the typed spectrum result.
    pub fft_output_metrics: Option<bool>,
    /// Xyce `.PREPROCESS REPLACEGROUND TRUE|FALSE`. When enabled, the exact
    /// case-insensitive fields `GND`, `GND!`, and `GROUND` are node-zero
    /// aliases throughout circuit elaboration and output expressions.
    pub replace_ground: Option<bool>,
    /// Xyce `.PREPROCESS REMOVEUNUSED` device-family selection. `None` is the
    /// semantic default and leaves every authored device in the circuit.
    pub remove_unused: Option<RemoveUnusedPolicy>,
    /// Xyce `.PREPROCESS ADDRESISTORS` generation policy. Parsing records the
    /// request but never mutates the first-run circuit; callers opt into the
    /// generated semantic copy through `Netlist::materialize_xyce_add_resistors_with_abort`.
    pub add_resistors: Option<XyceAddResistorsPolicy>,
    /// Xyce `.OPTIONS MEASURE MEASFAIL`: emit `FAILED` rather than the
    /// calculation default value in machine-readable measurement files.
    /// Xyce defaults this to enabled.
    pub measure_fail_output: Option<bool>,
    /// Xyce `.OPTIONS MEASURE DEFAULT_VAL`: global measurement initialization
    /// and failure value. It overrides a per-equation default and defaults to
    /// zero when `MEASFAIL=0` serializes an unevaluated measurement.
    pub measure_default_value: Option<Value>,
    /// Xyce `.OPTIONS MEASURE USE_CONT_FILES`: route continuous measurement
    /// records to per-measure files instead of the aggregate measurement
    /// file. Xyce enables this by default.
    pub measure_use_cont_files: Option<bool>,
    /// Xyce `.OPTIONS MEASURE USE_LTTM`: select the pre-7.5 legacy
    /// RiseFallDelay implementation for non-continuous transient TRIG/TARG
    /// measurements. Xyce disables this compatibility mode by default.
    pub measure_use_lttm: Option<bool>,
    /// Xyce `.OPTIONS OUTPUT SNAPSHOTS`: replace each transient print list
    /// with every solved node voltage and MNA branch-current variable.
    ///
    /// Snapshot output is intentionally represented as a capture policy on
    /// the netlist.  The authored `.PRINT` probes remain available for
    /// contract parsing, while the transient engine retains the complete
    /// solution-variable set needed by Xyce's snapshot writer.
    pub output_snapshots: Option<bool>,
    /// RSpice `.OPTIONS SAVEPRECISION=SINGLE`: the run keeps its waveforms
    /// in single precision, as Spectre's `psfbinf` does; its time axis stays
    /// double. `None` or `Some(false)` keeps them double.
    pub single_precision_saves: Option<bool>,
    /// ngspice `.OPTIONS INTERP`: ngspice prints a transient on the TSTEP
    /// grid, interpolated from its accepted points, instead of at them. The
    /// solved state is unchanged; a printed INTERP table is not where the
    /// reference run stepped.
    pub interp: Option<bool>,
    /// Xyce `.OPTIONS OUTPUT PRINTHEADER`: emit the column-name line for
    /// formatted output. Xyce enables it by default.
    pub output_print_header: Option<bool>,
    /// Xyce `.OPTIONS OUTPUT PRINTFOOTER`: emit the terminal simulation or
    /// parameter-sweep marker for formatted output. Xyce enables it by
    /// default.
    pub output_print_footer: Option<bool>,
    /// Xyce `.OPTIONS OUTPUT PHASE_OUTPUT_RADIANS`: a printed phase (`VP(x)`,
    /// `IP(x)`) is in radians instead of Xyce's default degrees
    /// (N_IO_OpBuilders.C:704).
    pub output_phase_radians: Option<bool>,
    /// Xyce 7.10 `.OPTIONS RESTART` checkpoint and restore metadata.
    ///
    /// The core parser owns syntax, validation, and bounded schedule storage;
    /// a platform frontend decides how the retained logical file names map to
    /// desktop, browser, or mobile storage.
    pub restart: Option<XyceRestartOptions>,
    /// Xyce `.OPTIONS OUTPUT INITIAL_INTERVAL=<dt> [<time> <dt> ...]`.
    ///
    /// This is distinct from `output_time_points`: interval rows are obtained
    /// by interpolation and therefore do not become transient breakpoints.
    pub output_interval_schedule: Option<XyceOutputIntervalSchedule>,
    /// Xyce `.OPTIONS OUTPUT OUTPUTTIMEPOINTS` output schedule.
    ///
    /// These times are also transient solver breakpoints. The accepted-step
    /// history remains complete; output writers project it onto this exact
    /// schedule and the final transient stop time.
    pub output_time_points: Vec<Value>,
    /// Xyce `.OPTIONS TIMEINT BREAKPOINTS` user-requested transient solver
    /// breakpoints. Unlike `output_time_points`, these do not filter output.
    pub timeint_breakpoints: Vec<Value>,
    /// Xyce `.OPTIONS TIMEINT ERROPTION=0|1` transient acceptance policy.
    pub timeint_error_control: Option<TransientErrorControl>,
    /// Explicit nonnegative Xyce `MINTIMESTEPSBP`; zero disables the ceiling.
    /// When omitted, `ERROPTION=1` activates Xyce's implicit default of ten.
    pub timeint_min_steps_between_breakpoints: Option<usize>,
    /// Xyce iteration-count growth threshold used by `ERROPTION=1`.
    pub timeint_nlmin: Option<usize>,
    /// Xyce iteration-count shrink/reversal threshold used by `ERROPTION=1`.
    pub timeint_nlmax: Option<usize>,
    /// Xyce `TIMEINT MINORD`, clamped to 1 or 2 and to at most MAXORD.
    pub timeint_min_order: Option<u8>,
    /// Xyce `TIMEINT MAXORD`, clamped to 1 or 2.
    pub timeint_max_order: Option<u8>,
    /// Xyce `TIMESTEPSREVERSAL` acceptance policy.
    pub timeint_timesteps_reversal: Option<bool>,
    /// Xyce `TIMEINT NLNEARCONV`: whether a near-converged transient Newton
    /// solve succeeds (`+3`) rather than fails (`-3`).
    pub timeint_nl_near_convergence: Option<bool>,
    /// Xyce `TIMEINT NLSMALLUPDATE`: whether a transient Newton solve that
    /// stops on a tiny update succeeds (`+4`) rather than fails (`-4`).
    pub timeint_nl_small_update: Option<bool>,
    /// Xyce `.OPTIONS SENSITIVITY DIRECT`: whether a `.SENS` table prints the
    /// direct-method derivative columns (`d_{obj}/d_<param>_dir`); off when
    /// not given (N_IO_OutputMgr.C:2853-2856).
    pub sensitivity_direct: Option<bool>,
    /// Xyce `.OPTIONS SENSITIVITY ADJOINT`: whether a `.SENS` table prints the
    /// adjoint derivative columns (`_adj`); on when not given.
    pub sensitivity_adjoint: Option<bool>,
    /// Xyce `.OPTIONS SENSITIVITY OUTPUTSCALED`: whether a `.SENS` table also
    /// prints each derivative scaled by the parameter's value over 100
    /// (`_dir_scaled`, `_adj_scaled`); off when not given.
    pub sensitivity_output_scaled: Option<bool>,
    /// Xyce `.OPTIONS SENSITIVITY OUTPUTUNSCALED`: whether a `.SENS` table
    /// prints the unscaled derivatives; on when not given.
    pub sensitivity_output_unscaled: Option<bool>,
    /// Xyce `.OPTIONS TIMEINT DEBUGLEVEL`: signed 32-bit time-integrator
    /// diagnostic verbosity after Xyce-compatible numeric conversion. This
    /// is retained as metadata and does not alter transient equations or
    /// timestep policy.
    pub timeint_debug_level: Option<i32>,
    /// Xyce `.OPTIONS HBINT NUMFREQ[<n>]=...` harmonic orders.
    /// Each order produces a bilateral `2*N+1` collocation grid.
    pub hb_num_frequencies: Vec<usize>,
    /// Xyce `.OPTIONS HBINT SAVEICDATA`: retain the authored request to write
    /// the harmonic-balance initial-condition data set.
    pub hb_save_ic_data: Option<bool>,
    /// Xyce `.OPTIONS HBINT TAHB=0|1|2` initial-state strategy.
    ///
    /// `None` is intentionally distinct from Xyce's package default. It lets
    /// RSpice preserve its existing HB API behavior while failing closed when
    /// a deck explicitly requests an unsupported Xyce initialization mode.
    pub hb_time_domain_mode: Option<XyceHbTimeDomainMode>,
    /// Xyce `.OPTIONS NONLIN-HB MAXSTEP` maximum HB Newton-step count.
    /// This option is analysis-local and must not change DC or transient
    /// nonlinear iteration budgets.
    pub nonlin_hb_maxstep: Option<usize>,
    /// Xyce `.OPTIONS LINSOL-HB PREC_TYPE`: typed harmonic-balance linear
    /// solver preconditioner selection.
    pub linsol_hb_preconditioner: Option<XyceHbPreconditioner>,
    /// Explicit Xyce nonlinear continuation policy.
    pub nonlinear_continuation: Option<NonlinearContinuationMode>,
    /// Xyce `.OPTIONS LOCA CONPARAM`: the parameters a natural-parameter
    /// continuation steps, in order. `GSTEPPING` names Xyce's nodal GMIN
    /// homotopy rather than a device parameter.
    pub loca_continuation_parameters: Vec<String>,
    /// `.OPTIONS GMINSTEPPING`: allow the GMIN homotopy rung when the direct
    /// Newton solve fails.
    ///
    /// The four rungs below are individually switchable because the solver
    /// tries them as an ordered ladder and each one costs a full nested solve.
    /// `NONLIN CONTINUATION` cannot express this: it names one algorithm to
    /// run instead of the ladder, not which rungs the ladder may use.
    pub gmin_stepping: Option<bool>,
    /// `.OPTIONS SOURCESTEPPING`: allow the source-ramp homotopy rung.
    pub source_stepping: Option<bool>,
    /// `.OPTIONS PSEUDOTRANSIENT`: allow the pseudo-transient homotopy rung.
    pub pseudo_transient: Option<bool>,
    /// `.OPTIONS ARCLENGTH`: allow arc-length continuation, the rung that can
    /// follow a fold in the solution curve the other three cannot pass.
    pub arc_length: Option<bool>,
    /// `.OPTIONS DAMPING`: how a Newton update is shortened before it is
    /// applied.
    pub damping_strategy: Option<DampingStrategy>,
    /// `.OPTIONS BYPASS`: reuse a latent device's previous linearization
    /// instead of re-evaluating its compact model. ngspice reads the bare key
    /// as "on" and defaults it off; so does RSpice.
    pub bypass: Option<bool>,
    /// `.OPTIONS BYPASSRELTOL`: relative branch-voltage bound the bypass
    /// predicate uses in place of the run's `RELTOL`.
    pub bypass_reltol: Option<Value>,
    /// `.OPTIONS BYPASSABSTOL`: absolute branch-voltage floor the bypass
    /// predicate uses in place of the run's `VNTOL`.
    pub bypass_abstol: Option<Value>,
    /// Relative tolerance for convergence (default: 1e-3)
    pub reltol: Option<Value>,
    /// Absolute current tolerance (default: 1e-12 A)
    pub abstol: Option<Value>,
    /// Absolute voltage tolerance (default: 1e-6 V)
    pub vntol: Option<Value>,
    /// Absolute current tolerance for residual checks (default: 1e-12 A)
    pub iabstol: Option<Value>,
    /// Relative residual tolerance for equation convergence checks (default: RELTOL)
    pub residual_reltol: Option<Value>,
    /// Minimum conductance (default: 1e-12 S)
    pub gmin: Option<Value>,
    /// Ngspice `.OPTIONS RSHUNT`: resistance of a shunt resistor placed from
    /// every circuit node to ground.
    ///
    /// This is ngspice's sanctioned way to keep a deck whose topology leaves
    /// a node without a DC path to ground solvable. Because the shunt is a
    /// real element the user chose and sized, it also satisfies the DC
    /// operating point's topology check, which otherwise refuses such a deck
    /// rather than reporting a bias the conditioning shunt invented.
    pub rshunt: Option<Value>,
    /// HSPICE `.OPTIONS GSHUNT`: a conductance from every circuit node to
    /// ground in the operating point and the transient. QSPICE leaves it out
    /// of the small-signal analyses, and so does RSpice.
    pub gshunt: Option<Value>,
    /// Ngspice `.OPTIONS CSHUNT`: capacitance of a capacitor placed from every
    /// circuit node to ground.
    ///
    /// The companion to `RSHUNT` for switching circuits: ngspice realizes it
    /// as one real capacitor per voltage node (`inppas4.c`), which damps the
    /// fast digital edges that otherwise cost a deck its timestep. Being real
    /// elements, they change the waveform the deck produces — a deck that
    /// asks for `CSHUNT` and does not get it is simulating a different
    /// circuit, not merely a less-damped one.
    pub cshunt: Option<Value>,
    /// Integration method: "TRAP", "GEAR", "TRAPGEAR"
    pub method: Option<String>,
    /// Ngspice modified-trapezoidal damping coefficient.
    ///
    /// `0.5` is the ordinary trapezoidal rule and `0.0` reduces the order-two
    /// corrector to backward Euler. Values between them provide controlled
    /// numerical damping while retaining ngspice's trapezoidal history form.
    pub xmu: Option<Value>,
    /// Transient error tolerance factor (default: 7.0)
    pub trtol: Option<Value>,
    /// Xyce `.OPTIONS TIMEINT RELTOL` for transient LTE weighting.
    pub timeint_reltol: Option<Value>,
    /// Xyce `.OPTIONS TIMEINT ABSTOL` for transient LTE weighting.
    pub timeint_abstol: Option<Value>,
    /// Xyce `.OPTIONS TIMEINT DELMAX` transient timestep ceiling.
    pub timeint_delmax: Option<Value>,
    /// `.OPTIONS TIMEINT MINTIMESTEP` transient timestep floor, the companion
    /// of `DELMAX`. Below it the step controller stops subdividing and the
    /// step is taken or the run fails, so it bounds how long a hard interval
    /// may be ground over before the solver gives up.
    pub timeint_min_timestep: Option<Value>,
    /// `.OPTIONS MAXTIMESTEP`: the run's own transient step ceiling, the
    /// deck spelling of the `simulation.max_timestep` configuration key.
    ///
    /// It is unscoped because it is not the time integrator's bound: Xyce's
    /// `TIMEINT` package already spells that `DELMAX`, and two keys in one
    /// package both meaning "largest step" would leave a reader guessing
    /// which one a deck line set. The two clamp the step independently and
    /// the tighter of them wins, so a deck may state either or both.
    pub max_timestep: Option<Value>,
    /// Xyce `.OPTIONS TIMEINT USEDEVICEMAX` device-provided timestep policy.
    /// Xyce enables this policy by default.
    pub timeint_use_device_max_timestep: Option<bool>,
    /// Xyce `.OPTIONS NONLIN-TRAN RELTOL` for transient Newton update weights.
    pub nonlin_transient_reltol: Option<Value>,
    /// Xyce `.OPTIONS NONLIN-TRAN ABSTOL` for transient Newton update weights.
    pub nonlin_transient_abstol: Option<Value>,
    /// Xyce `.OPTIONS NONLIN-TRAN DELTAXTOL` normalized update threshold.
    pub nonlin_transient_deltaxtol: Option<Value>,
    /// Xyce `.OPTIONS NONLIN-TRAN RHSTOL` raw nonlinear-residual threshold.
    pub nonlin_transient_rhstol: Option<Value>,
    /// Xyce `.OPTIONS NONLIN-TRAN MAXSTEP` nonlinear iteration budget.
    pub nonlin_transient_maxstep: Option<usize>,
    /// Xyce `.OPTIONS NONLIN-TRAN ENFORCEDEVICECONV` device-local
    /// convergence policy.
    pub nonlin_transient_enforce_device_convergence: Option<bool>,
    /// Xyce `.OPTIONS NONLIN-TRAN NOX` transient nonlinear solver selection.
    /// `None` preserves Xyce's default DampedNewton solver; `Some(true)`
    /// explicitly selects the NOX status-test path.
    pub nonlin_transient_nox: Option<bool>,
    /// Xyce transient LTE error-weight reference policy (`NEWLTE=0..3`).
    pub transient_lte_reference: Option<TransientLteReference>,
    /// Xyce breakpoint-step LTE policy (`NEWBPSTEPPING=0|1`).
    ///
    /// When disabled, the first integration step after a breakpoint is
    /// accepted based on Newton convergence without testing its local
    /// truncation error. Xyce enables the newer policy by default.
    pub transient_new_bp_stepping: Option<bool>,
    /// Transient source/code-model ramping time in seconds (default: disabled)
    pub ramptime: Option<Value>,
    /// ngspice's `maxevtiter` (spicelib/analysis/cktsopt.c:214): the passes
    /// one XSPICE event settle may take with outputs still changing before
    /// it is refused. Unset, it is the circuit's event outputs and one more
    /// (xspice/evt/evtinit.c:359).
    pub max_event_passes: Option<u32>,
    /// LTspice's `.TRAN ... STARTUP`: the time over which every independent
    /// source whose value is DC alone rises linearly from zero at the
    /// transient's operating point to its value. A source with a waveform
    /// follows it from the start, as without.
    pub transient_startup_ramp: Option<Value>,
    /// LTspice's `.TRAN ... STEADY` and `NODISCARD`, and the options that
    /// tune them.
    pub steady_state: SteadyStateOptions,
    /// `.OPTIONS EFFINPUT` and `EFFLOAD`: the efficiency report's input and load.
    pub efficiency: EfficiencyOptions,
    /// Ngspice XSPICE digital delay policy:
    /// 0 = default transport, 1 = default inertial,
    /// 2 = force transport, 3 = force inertial.
    pub digital_delay_type: Option<i64>,
    /// ngspice's `xtrtol`: the TRTOL of a circuit that places an `A` device,
    /// used where TRTOL is above 1 (spicelib/analysis/cktdojob.c:81). A deck
    /// that places none does not keep it.
    pub xtrtol: Option<Value>,
    /// `.OPTIONS HDLSEED=<u32>`: the HDL design-global `$random` seed and the
    /// root of every process's `$urandom` stream.
    pub hdl_seed: Option<u32>,
    /// `.OPTIONS HDL_PLUSARGS='+A=1 +B'`: plusargs after the command line's.
    pub hdl_plusargs: Option<Vec<String>>,
    /// `.OPTIONS HDL_RUNDIR="dir"`: where relative HDL file paths resolve.
    pub hdl_rundir: Option<String>,
    /// `.OPTIONS HDL_DELAY_SELECT=MIN|TYP|MAX`.
    pub hdl_delay_select: Option<crate::config::HdlDelaySelect>,
    /// `.OPTIONS HDL_PATH_DELAYS=YES|NO`.
    pub hdl_path_delays: Option<bool>,
    /// `.OPTIONS HDL_TIMING_CHECKS=YES|NO`.
    pub hdl_timing_checks: Option<bool>,
    /// `.OPTIONS HDL_LIBMAP="lib.map"`.
    pub hdl_libmap: Option<String>,
    /// Ngspice `esave` event-output policy for XSPICE digital traces.
    /// `None` keeps the default of recording every event net; `.save`
    /// selects analog outputs only and never limits event nets.
    pub xspice_event_trace_save: Option<EventSaveSelection>,
    /// `.TOLERANCE` cards: parameters a Monte Carlo draws from each one's own
    /// stated spread. Every other analysis reads them at their nominal value.
    pub part_tolerances: Vec<PartTolerance>,
    /// `.OPTIONS DISTRIBUTION`: the upper-case name of the law a `DEV` or
    /// `LOT` spread follows that names none. `None` is PSpice's `UNIFORM`.
    pub tolerance_distribution: Option<String>,
    /// `.DISTRIBUTION` cards: the laws a `DEV` or `LOT` spread may name.
    pub tolerance_distributions: Vec<super::ToleranceDistribution>,
    /// Maximum Newton-Raphson iterations (default: 150)
    pub itl1: Option<usize>,
    /// DC transfer curve iterations (default: 50)
    pub itl2: Option<usize>,
    /// Transient analysis iterations (default: 10)
    pub itl4: Option<usize>,
    /// Source stepping max iterations (default: 500)
    pub itl6: Option<usize>,
    /// Charge tolerance for capacitors (default: 1e-14 C)
    pub chgtol: Option<Value>,
    /// RSpice EVENTFLUXTOL: physical-event flux-linkage tolerance in
    /// weber-turns (default: 1e-24), independent of CHGTOL and timestep LTE.
    pub eventfluxtol: Option<Value>,
    /// Pivot tolerance for matrix operations (default: 1e-13)
    pub pivtol: Option<Value>,
    /// Relative sparse threshold-pivoting tolerance (default: 1e-3).
    pub pivrel: Option<Value>,
    /// `.OPTIONS SOLVER`: the real matrix factorization backend, named with
    /// the same three words the `RSPICE_SOLVER` environment variable takes.
    /// `None` leaves the choice to the dialect and the measured fill profile.
    pub matrix_solver: Option<RealSolverBackend>,
    /// Temperature in Celsius (default: 27)
    pub temp: Option<Value>,
    /// Nominal temperature in Celsius (default: 27)
    pub tnom: Option<Value>,
    /// Element geometry scale factor (`.options scale`, default 1).
    ///
    /// Multiplies drawn device dimensions before they become areas and
    /// perimeters, so it enters squared wherever an area is derived.
    pub scale: Option<Value>,
    /// Seed for the statistical expression functions
    /// (`gauss`/`agauss`/`unif`/`aunif`/2-arg `limit`). Applied netlist-wide
    /// before parameter evaluation regardless of where the `.options` line
    /// appears; Monte-Carlo drivers derive per-run streams from it.
    pub seed: Option<u64>,
    /// Accept MOS model levels with no native implementation (e.g. BSIM3
    /// LEVEL=8/49, BSIM4 LEVEL=14/54) and run them on the simplified
    /// short-channel approximation instead of rejecting the deck. The
    /// approximation ignores nearly the entire BSIM parameter set, so this
    /// is opt-in; results will not match the named model.
    pub allow_simplified_mos: Option<bool>,
    /// RSpice `.options connectrules=NAME`: select one case-sensitive named
    /// Verilog-AMS connection configuration from the active source closures.
    /// Without a selection, exactly one declared configuration is implicit;
    /// multiple alternatives require an explicit choice.
    pub connect_rules: Option<String>,
    /// RSpice `.options connectrules_source=ALIAS`: restrict connection-rule
    /// selection to the source imported with this explicit `.VERILOGA` alias.
    /// Aliases are case-insensitive SPICE names; rule identifiers remain
    /// case-sensitive. The alias survives remapping to a sealed source key.
    pub connect_rules_source: Option<String>,
    /// RSpice `.options wreal_resolution=single|sum|avg|min|max`: how a
    /// plain `wreal` net combines several drivers. Unset is
    /// [`WrealResolution::Single`], the LRM's one driver.
    pub wreal_resolution: Option<WrealResolution>,
    /// How ambiguous structural wires acquire a discipline before bridge insertion.
    pub discipline_resolution: Option<rspice_veriloga_runtime::DisciplineResolution>,
    /// Equation used by external Verilog-A `limexp` sites.
    pub limexp: Option<rspice_veriloga_runtime::LimexpMode>,
    /// Ngspice-compatible XSPICE automatic analog/digital bridge insertion.
    /// Enabled by default; set `.options auto_bridge=0` to disable.
    pub auto_bridge: Option<bool>,
    /// Ngspice-compatible `.options auto_bridge=2` generated bridge diagnostics.
    pub auto_bridge_show_generated: Option<bool>,
    /// Ngspice-compatible `pre_set no_auto_bridge_family` control variable.
    /// Enabled by default; set to false to skip family-specific bridge lookup.
    pub auto_bridge_family: Option<bool>,
    /// Ngspice-compatible XSPICE custom automatic bridge templates promoted
    /// from `.control` `pre_set auto_bridge_* = (...)` variables.
    pub auto_bridge_templates: Vec<XspiceAutoBridgeTemplate>,
    /// Ngspice-compatible custom parameter names used to derive generated
    /// auto-bridge threshold/output levels, keyed by XSPICE node type.
    pub auto_bridge_param_names: Vec<XspiceAutoBridgeParamName>,
    /// Xyce `.options topology supernode=...`: collapse nodes connected by
    /// explicit zero/near-zero resistors before device construction.
    pub topology_supernode: Option<bool>,
    /// Xyce `.options device zeroresistancetol=...`: resistance threshold
    /// used by topology supernode reduction.
    pub device_zero_resistance_tol: Option<Value>,
    /// Xyce `.options device minres=...`: default parasitic resistance for
    /// model parameters declared with the device `MIN_RES` default policy.
    /// The value applies only when the model card omits that parameter.
    pub device_min_resistance: Option<Value>,
    /// Xyce `.options device mincap=...`: default junction capacitance for
    /// model parameters declared with the device `MIN_CAP` default policy.
    /// The value applies only when the model card omits that parameter.
    pub device_min_capacitance: Option<Value>,
    /// Positive PN-junction exponential continuation current (A).
    pub device_pnjmaxi: Option<Value>,
    /// Xyce `.options device b3soigminscaling=...`: when enabled, BSIMSOI3
    /// receives `GMIN * 1e-6` in its terminal GMIN branches. Xyce enables this
    /// by default and decks may set it to zero to request the full GMIN.
    pub b3soi_gmin_scaling: Option<bool>,
    /// Xyce `.OPTIONS DEVICE VOLTLIM`: enable the global nonlinear-device
    /// voltage-limiting policy. Xyce enables this by default; an explicit
    /// zero disables device-local junction initialization and limiting.
    pub device_voltage_limiting: Option<bool>,
    /// Xyce `.OPTIONS DEVICE DEBUGLEVEL`: signed device-package diagnostic
    /// verbosity. Negative values conventionally suppress diagnostic output.
    /// This metadata does not alter compact-model equations or solver policy.
    pub device_debug_level: Option<i64>,
    /// Xyce `.OPTIONS DEVICE SEPARATELOAD`: permit the loader to cache the
    /// linear portion of device contributions separately from nonlinear
    /// contributions. RSpice's full-assembly path remains mathematically
    /// equivalent to the disabled Xyce path.
    pub device_separate_load: Option<bool>,
    /// PSpice `.OPTIONS DIGIOLVL`: the interface subcircuit level, 1 to 4, a
    /// U-device whose `IO_LEVEL` is 0 or unset takes from its I/O model.
    /// Unset is PSpice's default, 1.
    pub digital_io_level: Option<u8>,
    /// PSpice `.OPTIONS DIGMNTYMX`: the delays a U device whose `MNTYMXDLY`
    /// is 0 or unset takes. Unset is PSpice's default, typical. Never
    /// [`PspiceDelaySelect::Circuit`].
    pub digital_delay_select: Option<PspiceDelaySelect>,
    /// PSpice `.OPTIONS DIGINITSTATE`: how every flip-flop and latch among
    /// the U devices starts. `Some(false)` is 0, cleared; `Some(true)` is 1,
    /// preset; any other value is PSpice's default, X, and so is unset.
    pub digital_start: Option<bool>,
    /// Xyce `.OPTIONS DEVICE DIGINITSTATE`: how a `DIG` flip-flop or latch
    /// sets its outputs at the operating point, unless its own IC1/IC2 do.
    /// 0 clears (Q low, QBAR high), 1 sets, 2 drives both rails (the X
    /// state), and 3, the default, takes the truth table's value. An
    /// authored value outside 0-3 is warned and stored as 3.
    pub digital_init_state: Option<u8>,
    /// Xyce `.OPTIONS LINSOL TR_PARTITION`: requested transform partitioning.
    /// Serial Xyce 7.10 forces this value to zero, but retaining the authored
    /// option keeps parsing lossless and prevents it from becoming a probe or
    /// an unknown-option diagnostic.
    pub linsol_tr_partition: Option<bool>,
    /// Xyce `.options device trytocompact=...`: compact redundant LTRA
    /// accepted-history points. Xyce also forces linear LTRA interpolation
    /// while this option is enabled.
    pub device_try_to_compact: Option<bool>,
    /// Time-domain device noise requested by a `.TRAN` card's `NOISEFMAX=`
    /// keyword family.
    ///
    /// Authored on the transient card and stored here because what it selects
    /// is one noise realization for the deck: the stream a device's injected
    /// current is drawn from is seeded from `NOISESEED` or, absent that, from
    /// this same options block's `SEED`, and every transient in the deck plays
    /// that one realization. Two `.TRAN` cards that author the family
    /// differently are refused while parsing, so storing it once cannot lose a
    /// distinction the deck drew.
    pub transient_noise: Option<TransientNoiseConfig>,
}

impl SimulationOptions {
    /// Fresh external sources follow the same default as `compile-va`.
    /// Sealed sources retain the equation that was compiled into them.
    pub fn external_limexp(&self) -> rspice_veriloga_runtime::LimexpMode {
        self.limexp
            .unwrap_or(rspice_veriloga_runtime::LimexpMode::EXTERNAL_DEFAULT)
    }

    /// Effective Xyce continuous-measurement file-routing policy.
    pub fn measure_use_cont_files(&self) -> bool {
        self.measure_use_cont_files.unwrap_or(true)
    }

    /// Effective Xyce legacy TRIG/TARG compatibility policy.
    #[doc(hidden)]
    pub fn measure_use_lttm(&self) -> bool {
        self.measure_use_lttm.unwrap_or(false)
    }

    /// Merge another options set, preferring values from `other`.
    #[cfg(test)]
    pub(crate) fn merge(&mut self, other: &SimulationOptions) {
        if other.replace_ground.is_some() {
            self.replace_ground = other.replace_ground;
        }
        if other.remove_unused.is_some() {
            self.remove_unused = other.remove_unused.clone();
        }
        if other.add_resistors.is_some() {
            self.add_resistors = other.add_resistors.clone();
        }
        if other.measure_fail_output.is_some() {
            self.measure_fail_output = other.measure_fail_output;
        }
        if other.measure_default_value.is_some() {
            self.measure_default_value = other.measure_default_value;
        }
        if other.measure_use_cont_files.is_some() {
            self.measure_use_cont_files = other.measure_use_cont_files;
        }
        if other.measure_use_lttm.is_some() {
            self.measure_use_lttm = other.measure_use_lttm;
        }
        if other.output_snapshots.is_some() {
            self.output_snapshots = other.output_snapshots;
        }
        if other.single_precision_saves.is_some() {
            self.single_precision_saves = other.single_precision_saves;
        }
        if other.interp.is_some() {
            self.interp = other.interp;
        }
        if other.output_print_header.is_some() {
            self.output_print_header = other.output_print_header;
        }
        if other.output_print_footer.is_some() {
            self.output_print_footer = other.output_print_footer;
        }
        if other.output_phase_radians.is_some() {
            self.output_phase_radians = other.output_phase_radians;
        }
        if let Some(other_restart) = &other.restart {
            match &mut self.restart {
                Some(restart) => restart.merge(other_restart),
                None => self.restart = Some(other_restart.clone()),
            }
        }
        if other.output_interval_schedule.is_some() {
            self.output_interval_schedule = other.output_interval_schedule.clone();
        }
        if !other.output_time_points.is_empty() {
            self.output_time_points = other.output_time_points.clone();
        }
        if !other.timeint_breakpoints.is_empty() {
            self.timeint_breakpoints = other.timeint_breakpoints.clone();
        }
        if self.timeint_error_control.is_none() && other.timeint_error_control.is_some() {
            self.timeint_error_control = other.timeint_error_control;
        }
        if self.timeint_min_steps_between_breakpoints.is_none()
            && other.timeint_min_steps_between_breakpoints.is_some()
        {
            self.timeint_min_steps_between_breakpoints =
                other.timeint_min_steps_between_breakpoints;
        }
        if self.timeint_nlmin.is_none() && other.timeint_nlmin.is_some() {
            self.timeint_nlmin = other.timeint_nlmin;
        }
        if self.timeint_nlmax.is_none() && other.timeint_nlmax.is_some() {
            self.timeint_nlmax = other.timeint_nlmax;
        }
        if self.timeint_min_order.is_none() && other.timeint_min_order.is_some() {
            self.timeint_min_order = other.timeint_min_order;
        }
        if self.timeint_max_order.is_none() && other.timeint_max_order.is_some() {
            self.timeint_max_order = other.timeint_max_order;
        }
        if self.timeint_timesteps_reversal.is_none() && other.timeint_timesteps_reversal.is_some() {
            self.timeint_timesteps_reversal = other.timeint_timesteps_reversal;
        }
        if self.timeint_nl_near_convergence.is_none() {
            self.timeint_nl_near_convergence = other.timeint_nl_near_convergence;
        }
        if self.timeint_nl_small_update.is_none() {
            self.timeint_nl_small_update = other.timeint_nl_small_update;
        }
        if other.timeint_debug_level.is_some() {
            self.timeint_debug_level = other.timeint_debug_level;
        }
        if other.reltol.is_some() {
            self.reltol = other.reltol;
        }
        if other.abstol.is_some() {
            self.abstol = other.abstol;
        }
        if other.vntol.is_some() {
            self.vntol = other.vntol;
        }
        if other.iabstol.is_some() {
            self.iabstol = other.iabstol;
        }
        if other.residual_reltol.is_some() {
            self.residual_reltol = other.residual_reltol;
        }
        if other.gmin.is_some() {
            self.gmin = other.gmin;
        }
        if other.rshunt.is_some() {
            self.rshunt = other.rshunt;
        }
        if other.gshunt.is_some() {
            self.gshunt = other.gshunt;
        }
        if other.method.is_some() {
            self.method = other.method.clone();
        }
        if other.xmu.is_some() {
            self.xmu = other.xmu;
        }
        if other.trtol.is_some() {
            self.trtol = other.trtol;
        }
        if other.timeint_reltol.is_some() {
            self.timeint_reltol = other.timeint_reltol;
        }
        if other.timeint_abstol.is_some() {
            self.timeint_abstol = other.timeint_abstol;
        }
        if other.timeint_delmax.is_some() {
            self.timeint_delmax = other.timeint_delmax;
        }
        if other.timeint_use_device_max_timestep.is_some() {
            self.timeint_use_device_max_timestep = other.timeint_use_device_max_timestep;
        }
        if other.nonlin_transient_reltol.is_some() {
            self.nonlin_transient_reltol = other.nonlin_transient_reltol;
        }
        if other.nonlin_transient_abstol.is_some() {
            self.nonlin_transient_abstol = other.nonlin_transient_abstol;
        }
        if other.nonlin_transient_deltaxtol.is_some() {
            self.nonlin_transient_deltaxtol = other.nonlin_transient_deltaxtol;
        }
        if other.nonlin_transient_rhstol.is_some() {
            self.nonlin_transient_rhstol = other.nonlin_transient_rhstol;
        }
        if other.nonlin_transient_maxstep.is_some() {
            self.nonlin_transient_maxstep = other.nonlin_transient_maxstep;
        }
        if other.nonlin_transient_enforce_device_convergence.is_some() {
            self.nonlin_transient_enforce_device_convergence =
                other.nonlin_transient_enforce_device_convergence;
        }
        if other.nonlin_transient_nox.is_some() {
            self.nonlin_transient_nox = other.nonlin_transient_nox;
        }
        if other.transient_lte_reference.is_some() {
            self.transient_lte_reference = other.transient_lte_reference;
        }
        if other.transient_new_bp_stepping.is_some() {
            self.transient_new_bp_stepping = other.transient_new_bp_stepping;
        }
        if other.ramptime.is_some() {
            self.ramptime = other.ramptime;
        }
        if other.transient_startup_ramp.is_some() {
            self.transient_startup_ramp = other.transient_startup_ramp;
        }
        self.steady_state.merge(&other.steady_state);
        self.efficiency.merge(&other.efficiency);
        if other.digital_delay_type.is_some() {
            self.digital_delay_type = other.digital_delay_type;
        }
        if other.xtrtol.is_some() {
            self.xtrtol = other.xtrtol;
        }
        if other.hdl_seed.is_some() {
            self.hdl_seed = other.hdl_seed;
        }
        if other.hdl_plusargs.is_some() {
            self.hdl_plusargs = other.hdl_plusargs.clone();
        }
        if other.hdl_rundir.is_some() {
            self.hdl_rundir = other.hdl_rundir.clone();
        }
        if other.hdl_delay_select.is_some() {
            self.hdl_delay_select = other.hdl_delay_select;
        }
        if other.hdl_path_delays.is_some() {
            self.hdl_path_delays = other.hdl_path_delays;
        }
        if other.hdl_timing_checks.is_some() {
            self.hdl_timing_checks = other.hdl_timing_checks;
        }
        if other.hdl_libmap.is_some() {
            self.hdl_libmap = other.hdl_libmap.clone();
        }
        if other.xspice_event_trace_save.is_some() {
            self.xspice_event_trace_save = other.xspice_event_trace_save.clone();
        }
        if other.itl1.is_some() {
            self.itl1 = other.itl1;
        }
        if other.itl2.is_some() {
            self.itl2 = other.itl2;
        }
        if other.itl4.is_some() {
            self.itl4 = other.itl4;
        }
        if other.itl6.is_some() {
            self.itl6 = other.itl6;
        }
        if other.chgtol.is_some() {
            self.chgtol = other.chgtol;
        }
        if other.eventfluxtol.is_some() {
            self.eventfluxtol = other.eventfluxtol;
        }
        if other.pivtol.is_some() {
            self.pivtol = other.pivtol;
        }
        if other.pivrel.is_some() {
            self.pivrel = other.pivrel;
        }
        if other.temp.is_some() {
            self.temp = other.temp;
        }
        if other.tnom.is_some() {
            self.tnom = other.tnom;
        }
        if other.seed.is_some() {
            self.seed = other.seed;
        }
        if other.allow_simplified_mos.is_some() {
            self.allow_simplified_mos = other.allow_simplified_mos;
        }
        if other.connect_rules.is_some() {
            self.connect_rules = other.connect_rules.clone();
        }
        if other.connect_rules_source.is_some() {
            self.connect_rules_source = other.connect_rules_source.clone();
        }
        if other.wreal_resolution.is_some() {
            self.wreal_resolution = other.wreal_resolution;
        }
        if other.discipline_resolution.is_some() {
            self.discipline_resolution = other.discipline_resolution;
        }
        if other.limexp.is_some() {
            self.limexp = other.limexp;
        }
        if other.auto_bridge.is_some() {
            self.auto_bridge = other.auto_bridge;
        }
        if other.auto_bridge_show_generated.is_some() {
            self.auto_bridge_show_generated = other.auto_bridge_show_generated;
        }
        if other.auto_bridge_family.is_some() {
            self.auto_bridge_family = other.auto_bridge_family;
        }
        for template in &other.auto_bridge_templates {
            self.set_auto_bridge_template(template.clone());
        }
        for param_name in &other.auto_bridge_param_names {
            self.set_auto_bridge_param_name(param_name.clone());
        }
        if other.topology_supernode.is_some() {
            self.topology_supernode = other.topology_supernode;
        }
        if other.device_zero_resistance_tol.is_some() {
            self.device_zero_resistance_tol = other.device_zero_resistance_tol;
        }
        if other.device_min_resistance.is_some() {
            self.device_min_resistance = other.device_min_resistance;
        }
        if other.device_min_capacitance.is_some() {
            self.device_min_capacitance = other.device_min_capacitance;
        }
        if other.device_pnjmaxi.is_some() {
            self.device_pnjmaxi = other.device_pnjmaxi;
        }
        if other.b3soi_gmin_scaling.is_some() {
            self.b3soi_gmin_scaling = other.b3soi_gmin_scaling;
        }
        if other.device_voltage_limiting.is_some() {
            self.device_voltage_limiting = other.device_voltage_limiting;
        }
        if other.device_debug_level.is_some() {
            self.device_debug_level = other.device_debug_level;
        }
        if other.device_separate_load.is_some() {
            self.device_separate_load = other.device_separate_load;
        }
        if other.digital_io_level.is_some() {
            self.digital_io_level = other.digital_io_level;
        }
        if other.digital_delay_select.is_some() {
            self.digital_delay_select = other.digital_delay_select;
        }
        if other.digital_start.is_some() {
            self.digital_start = other.digital_start;
        }
        if other.digital_init_state.is_some() {
            self.digital_init_state = other.digital_init_state;
        }
        if other.linsol_tr_partition.is_some() {
            self.linsol_tr_partition = other.linsol_tr_partition;
        }
        if other.device_try_to_compact.is_some() {
            self.device_try_to_compact = other.device_try_to_compact;
        }
        if other.nonlinear_continuation.is_some() {
            self.nonlinear_continuation = other.nonlinear_continuation;
        }
        if !other.loca_continuation_parameters.is_empty() {
            self.loca_continuation_parameters = other.loca_continuation_parameters.clone();
        }
        if !other.hb_num_frequencies.is_empty() {
            self.hb_num_frequencies = other.hb_num_frequencies.clone();
        }
        if other.hb_save_ic_data.is_some() {
            self.hb_save_ic_data = other.hb_save_ic_data;
        }
        if other.hb_time_domain_mode.is_some() {
            self.hb_time_domain_mode = other.hb_time_domain_mode;
        }
        if other.nonlin_hb_maxstep.is_some() {
            self.nonlin_hb_maxstep = other.nonlin_hb_maxstep;
        }
        if other.linsol_hb_preconditioner.is_some() {
            self.linsol_hb_preconditioner = other.linsol_hb_preconditioner;
        }
    }

    pub fn set_auto_bridge_template(&mut self, template: XspiceAutoBridgeTemplate) {
        self.auto_bridge_templates
            .retain(|existing| !existing.key.eq_ignore_ascii_case(&template.key));
        self.auto_bridge_templates.push(template);
    }

    pub fn set_auto_bridge_param_name(&mut self, param_name: XspiceAutoBridgeParamName) {
        self.auto_bridge_param_names.retain(|existing| {
            !existing
                .node_type
                .eq_ignore_ascii_case(&param_name.node_type)
        });
        self.auto_bridge_param_names.push(param_name);
    }

    pub fn auto_bridge_param_name(&self, node_type: &str) -> Option<&str> {
        self.auto_bridge_param_names
            .iter()
            .rev()
            .find(|param_name| param_name.node_type.eq_ignore_ascii_case(node_type))
            .map(|param_name| param_name.param_name.as_str())
    }
}

//======================================================================// Model and Subcircuit Definitions
//======================================================================
/// Model definition: .MODEL name type (params)
#[derive(Debug, Clone)]
pub struct ModelDef {
    pub name: String,
    pub model_type: String,
    pub params: Vec<(String, Value)>,
    pub expr_params: Vec<(String, String)>,
    pub string_params: Vec<(String, String)>,
    pub string_vector_params: Vec<(String, Vec<String>)>,
    pub real_vector_params: Vec<(String, Vec<Value>)>,
    pub real_vector_expr_params: Vec<(String, Vec<String>)>,
    pub integer_vector_params: Vec<(String, Vec<i64>)>,
    /// PSpice's `DEV` and `LOT` spreads, which only a Monte Carlo run draws.
    pub tolerances: Vec<super::ModelTolerance>,
}

/// How an N-port's nodes pair with its file's ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NPortTerminals {
    /// HSPICE's `S` line: N nodes, each port returning to ground, or N+1,
    /// the last node the return every port shares.
    GroundOrShared,
    /// Xyce's `YLIN` and Spectre's `nport`: 2N nodes, each port a pair.
    Pairs,
}

/// Subcircuit definition: .SUBCKT name ports [PARAMS: ...]
///
/// Represents a reusable circuit block that can be instantiated with X elements.
/// Follows standard conventions for parameter scoping and local options.
#[derive(Debug, Clone)]
pub struct SubcircuitDef {
    /// Subcircuit name
    pub name: String,
    /// Port (terminal) names in connection order
    pub ports: Vec<String>,
    /// PSpice `OPTIONAL:` ports, which follow `ports`, each with the node it
    /// takes when an instance leaves it out: `DPWR=$G_DPWR`. An instance may
    /// name some of them, in order, after its required nodes.
    pub optional_ports: Vec<(String, String)>,
    /// The cards between `.SUBCKT` and `.ENDS`, in every branch of the `.if`
    /// blocks each instance decides.
    pub body: super::SubcircuitBody,
    /// Default parameter values (can be overridden at instance)
    pub params: Vec<(String, Value)>,
    /// Default numeric parameter expressions resolved when the subcircuit is instantiated.
    pub expr_params: Vec<(String, String)>,
    /// Default string parameter values (can be overridden at instance)
    pub string_params: Vec<(String, String)>,
    /// Local simulation options scoped to this subcircuit
    /// (temp, scale, reltol, etc.)
    pub local_options: std::collections::HashMap<String, Value>,
    /// Optional parent library reference for cross-linking
    pub library_ref: Option<String>,
    /// Nested subcircuit definitions (for hierarchical parsing)
    pub nested_subcircuits: Vec<SubcircuitDef>,
}

impl SubcircuitDef {
    /// The elements of the body, in every branch of its `.if` blocks.
    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.body.elements()
    }

    #[cfg(test)]
    pub(crate) fn only_cards(&self) -> &super::BodyCards {
        self.scoped_cards()[0].1
    }

    /// The cards of the body, in every branch of its `.if` blocks, each with
    /// the name its elements' origins are filed under.
    pub(crate) fn scoped_cards(&self) -> Vec<(&str, &super::BodyCards)> {
        self.body.scoped_cards(&self.name)
    }

    pub(crate) fn scoped_cards_mut(&mut self) -> Vec<(&str, &mut super::BodyCards)> {
        self.body.scoped_cards_mut(&self.name)
    }

    /// The cards of the body whose elements' origins are filed under
    /// `filed_under`, when it has any.
    pub(crate) fn cards_filed_under_mut(
        &mut self,
        filed_under: &str,
    ) -> Option<&mut super::BodyCards> {
        self.body.cards_filed_under_mut(&self.name, filed_under)
    }

    /// Every formal port an instance binds, in order: `ports`, then the
    /// `OPTIONAL:` ports.
    pub fn formal_ports(&self) -> impl Iterator<Item = &String> {
        self.ports
            .iter()
            .chain(self.optional_ports.iter().map(|(port, _)| port))
    }

    /// Whether an instance may connect `count` nodes: every required port,
    /// and any number of the `OPTIONAL:` ports.
    pub fn accepts_node_count(&self, count: usize) -> bool {
        (self.ports.len()..=self.ports.len() + self.optional_ports.len()).contains(&count)
    }

    /// The node each formal port of an instance naming `nodes` takes, in the
    /// instance's scope: `nodes`, then the default of each `OPTIONAL:` port
    /// it leaves out, as if the instance had named it.
    pub fn instance_nodes<'n>(&self, nodes: &'n [String]) -> std::borrow::Cow<'n, [String]> {
        let Some(omitted) = (self.accepts_node_count(nodes.len()))
            .then(|| self.optional_ports.get(nodes.len() - self.ports.len()..))
            .flatten()
            .filter(|omitted| !omitted.is_empty())
        else {
            return std::borrow::Cow::Borrowed(nodes);
        };
        let mut bound = nodes.to_vec();
        bound.extend(omitted.iter().map(|(_, default)| default.clone()));
        std::borrow::Cow::Owned(bound)
    }
}

//======================================================================// Tests
//======================================================================
