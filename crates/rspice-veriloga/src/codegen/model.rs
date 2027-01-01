//! The compiled bytecode artifact and its instruction set.
//!
//! Defines [`CompiledModel`] — the serializable result of compilation — along
//! with [`Instruction`], the stack-machine opcodes, and the supporting stamp,
//! parameter, and noise-source descriptions.
//!
//! The whole artifact is `Serialize`/`Deserialize`, which is what lets
//! `rspice-core` cache compiled models on disk keyed by source digest instead
//! of recompiling a foundry model on every run.

use super::*;

/// Code generator
pub struct CodeGenerator {
    /// Whether emitted simulation-phase code queries the nodeset phase.
    pub(super) requires_nodeset_phase: std::cell::Cell<bool>,
    /// Collected Laplace filters
    pub(super) laplace_filters: std::cell::RefCell<Vec<StateSpaceFilter>>,
    /// Stable logical Laplace site to state-space filter slot.
    pub(super) laplace_sites:
        std::cell::RefCell<std::collections::HashMap<crate::ir::LaplaceSiteId, usize>>,
    /// Collected lookup tables used by $table_model expressions.
    pub(super) lookup_tables: std::cell::RefCell<Vec<LookupTable>>,
    /// Source site of each entry of `lookup_tables`.
    pub(super) lookup_table_sites: std::cell::RefCell<Vec<(u32, u32, u32)>>,
    /// Stateful slot allocator for `$limit`.
    pub(super) limit_state_count: std::cell::Cell<usize>,
    /// State slots of the named limiters whose bodies are being emitted,
    /// innermost last. A body's implicit previous-iterate read addresses the
    /// record of the call it belongs to, and limiters nest.
    pub(super) named_limiter_slots: std::cell::RefCell<Vec<usize>>,
    /// Stateful slot allocator for `absdelay`.
    pub(super) delay_buffer_count: std::cell::Cell<usize>,
    /// Stable logical absdelay site to transactional delay-buffer slot.
    pub(super) absdelay_sites:
        std::cell::RefCell<std::collections::HashMap<crate::ir::AbsDelaySiteId, usize>>,
    /// Per-slot transition timing controls in bytecode emission order.
    pub(super) transition_tolerances: std::cell::RefCell<Vec<Option<f64>>>,
    /// Stable logical transition site to transactional filter slot.
    pub(super) transition_sites:
        std::cell::RefCell<std::collections::HashMap<crate::ir::TransitionSiteId, usize>>,
    /// Stateful slot allocator for `slew`.
    pub(super) slew_filter_count: std::cell::Cell<usize>,
    /// Stable logical slew site to transactional filter slot.
    pub(super) slew_sites:
        std::cell::RefCell<std::collections::HashMap<crate::ir::SlewSiteId, usize>>,
    /// Stateful slot allocator for `cross`.
    pub(super) cross_detector_count: std::cell::Cell<usize>,
    /// One entry per emitted timer, indexed by its bytecode state slot.
    pub(super) timer_explicit_tolerances: std::cell::RefCell<Vec<bool>>,
    /// Collected z-domain filters (`zi_*`).
    pub(super) zi_filters: std::cell::RefCell<Vec<crate::zfilter::ZiFilter>>,
    pub(super) zi_filter_definitions: std::cell::RefCell<Vec<CompiledZiFilterDefinition>>,
    pub(super) zi_sites: std::cell::RefCell<std::collections::HashMap<crate::ir::ZiSiteId, usize>>,
}

/// One absolute tolerance on ddt output or the integrand of idt / idtmod.
/// The program reads only instance parameters and runs once during setup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntegrationTolerance {
    pub slot: usize,
    pub operator: crate::canonical_ir::CanonicalStateOperator,
    pub program: BytecodeProgram,
}

/// Compiled device model ready for simulation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledModel {
    /// Model name
    pub name: SmolStr,
    /// Stable digest of the preprocessed source text used to produce this
    /// model. Canonical-native compilation requires this to match the
    /// canonical IR artifact so bytecode-era lowering cannot be paired with
    /// unrelated MIR/HIR.
    #[serde(default)]
    pub source_digest: SmolStr,
    /// The selected `limexp` equation. Artifacts predating the option use
    /// the legacy tangent above 80.
    #[serde(default)]
    pub limexp: crate::LimexpMode,
    /// Simulation-phase code queries `analysis("nodeset")`. Initializers alone
    /// do not request a nodeset solve. Required in serialized artifacts so an
    /// older cache cannot silently disable model-defined nodesets.
    pub requires_nodeset_phase: bool,
    /// An authored derivative readback may depend on the DC gain of
    /// a delay or filter, even after symbolic differentiation removes it.
    pub has_ddx: bool,
    /// A dynamic operator can feed a readback whose derivative is requested.
    pub has_dynamic_ddx: bool,
    /// Number of terminals
    pub num_terminals: usize,
    /// Terminal names
    pub terminal_names: Vec<SmolStr>,
    /// Parameter definitions
    pub parameters: Vec<CompiledParameter>,
    /// Number of variables
    pub num_variables: usize,
    /// Variable names (index-aligned with the runtime variable storage);
    /// used for operating-point reporting and debugging
    pub variable_names: Vec<SmolStr>,
    /// Sorted, duplicate-free procedural slots requiring accepted state.
    /// Runtime instances isolate initialization, event writes and retained
    /// ordinary inputs from speculative Newton assignments.
    #[serde(default)]
    pub event_state_variables: Vec<usize>,
    /// Whether each timer site supplied time_tol. The bytecode operands
    /// alone cannot distinguish an omitted tolerance from explicit zero.
    pub timer_explicit_tolerances: Option<std::sync::Arc<Vec<bool>>>,
    /// Explicit tolerance sites, ordered by integration slot.
    pub integration_tolerances: Vec<IntegrationTolerance>,
    /// Sorted retained source-variable slots, a subset of event_state_variables.
    pub evaluation_input_variables: Vec<usize>,
    /// Sorted derivative slots of retained procedural inputs. Each starts at
    /// zero at numerical entry, before assignments publish current derivatives.
    /// Required so old serialized artifacts cannot omit the lifetime contract.
    pub evaluation_input_derivatives: Vec<usize>,
    /// Sorted AD descendants of event-owned values. Reset at numerical entry,
    /// but retain the current candidate's derivatives during observation.
    pub event_state_derivatives: Vec<usize>,
    /// Sorted event-state slots holding the retained kind of each switch branch.
    /// A change from the accepted kind implies an order-zero discontinuity.
    pub switch_branch_variables: Vec<usize>,
    /// Pure localparam slots needed before pre-simulation assignments.
    #[serde(default)]
    pub initialization_prologue_variables: Vec<usize>,
    /// Evaluation steps (assignments and runtime loops), executed in order
    /// before the contributions
    pub assignment_steps: Vec<AssignmentStep>,
    /// Assignment replay augmented with noise-process derivative shadows.
    ///
    /// # Empty means "the ordinary pass"
    ///
    /// An empty list delegates to [`Self::assignment_steps`]. A separate
    /// replay keeps the noise derivatives and their reaching definitions,
    /// in source order. It may omit ordinary scalar writes that no injection
    /// gain reads, but retains every state site for slot pairing. Older
    /// artifacts containing full passes still replay through the same mask.
    #[serde(default)]
    pub noise_assignment_steps: Vec<AssignmentStep>,
    /// The source file and line of each analog task call, by site, for the
    /// host's report of an output line or a `$finish`. Empty when the compile
    /// had no source text to locate a call in.
    #[serde(default)]
    pub analog_task_origins: Vec<crate::analog_tasks::AnalogTaskOrigin>,
    /// Each value-returning system-function call, by the site its
    /// [`Instruction::SystemCall`]s name. Its file and line are filled in
    /// where the task calls are located.
    #[serde(default)]
    pub analog_system_calls:
        Vec<crate::analog_tasks::AnalogSystemCall<crate::canonical_ir::SourceSpanRef>>,
    /// Where each contribution was written, by stamp-program index, as
    /// `file:line: text`, for a run-time diagnostic that has to name one.
    /// Empty when the compile had no source text to locate them in.
    #[serde(default)]
    pub contribution_sources: Vec<SmolStr>,
    /// Where each analog operator with state was written, by the record it
    /// owns, for a refusal that has to name one. Empty when the compile had
    /// no source text to locate them in.
    #[serde(default)]
    pub analog_operator_origins: Vec<AnalogOperatorOrigin>,
    /// The `ddt` records, by slot, harmonic balance carries as unknowns of
    /// their own because the residual is not `F(x) + dQ(x)/dt` with them in
    /// it; `None` when no choice of records leaves it so.
    #[serde(default)]
    pub periodic_derivative_slots: Option<Vec<u32>>,
    /// The nested `ddt` records; `None` where the module's body did not say.
    pub nested_derivatives: Option<Vec<NestedDerivative>>,
    /// Optional local acceleration for the one-step solver. Recompute after loading.
    #[serde(skip)]
    pub one_step_proof: Option<crate::canonical_ir::OneStepProof>,
    /// Where the module takes rates to and from; empty where its body did not
    /// say.
    pub rate_flow: RateFlow,
    /// The analog operators with state the module's noise depends on, by
    /// record. Required of a stored artifact: read as empty, a missing list
    /// would say the noise depends on none.
    pub noise_operators: Vec<NoiseOperatorSite>,
    /// Whether the power or the gain of the module's noise can change while
    /// every node of the circuit stands still. Required of a stored artifact,
    /// as [`Self::noise_operators`] is.
    pub noise_moves_at_fixed_bias: bool,
    /// The contributions that integrate their own charge, and the rows the
    /// truncation estimate sums them on; `None` where every `ddt` site keeps
    /// its own history.
    #[serde(default)]
    pub row_charges: Option<crate::row_charge::RowChargePlan>,
    /// Compiled stamp programs for each contribution
    pub stamp_programs: Vec<StampProgram>,
    /// Lookup tables for $table_model (x_data, y_data pairs)
    pub lookup_tables: Vec<LookupTable>,
    /// Number of internal nodes (if any)
    pub internal_nodes: usize,
    /// Sorted internal-node indices occupied by private mathematical states.
    /// Hosts must exclude these from electrical shunts and voltage clamps.
    pub internal_state_nodes: Vec<usize>,
    /// Physical node limits in local node order, with the terminals first.
    #[serde(default)]
    pub node_tolerances: Vec<(usize, rspice_veriloga_runtime::NatureTolerances)>,
    /// Branch-current unknowns required by potential contributions; the
    /// engine must allocate one extra system unknown per entry
    pub branch_sources: Vec<CompiledBranchSource>,
    /// The private switch branches whose potential arm is a short.
    pub shorting_switches: Vec<CompiledShortingSwitch>,
    /// Per-slot transition corner tolerance in seconds. Explicit zero requires
    /// exact corners. An empty vector means every site uses the default.
    #[serde(default)]
    pub transition_tolerances: Vec<Option<f64>>,
    /// Coupled Laplace output tolerance by internal state node, in node order.
    #[serde(default)]
    pub coupled_laplace_tolerances: Vec<(usize, f64)>,
    /// Laplace state-space filters
    pub laplace_filters: Vec<StateSpaceFilter>,
    /// Z-domain (sampled-data) filters
    pub zi_filters: Vec<crate::zfilter::ZiFilter>,
    /// Per-site definition programs retained in the compiled artifact for
    /// validation and backend planning. Executable value/derivative programs
    /// also carry flattened operands so each site can freeze lazily at its
    /// first correctly ordered evaluation.
    #[serde(default)]
    pub zi_filter_definitions: Vec<CompiledZiFilterDefinition>,
    /// Grouped process schema. Zero identifies pre-grouped serialized
    /// artifacts; current compilers write version 1 even when a process has
    /// no live circuit injections, removing empty-vector ambiguity.
    #[serde(default)]
    pub noise_process_schema: u32,
    /// Small-signal noise sources extracted from contributions
    pub noise_sources: Vec<CompiledNoiseSource>,
    /// Where the reaching-definition snapshot copies belong, and which read of
    /// which equation each snapshot answers.
    ///
    /// `assignment_steps` already holds the copies in place and the stamp
    /// programs already read them, so every route that executes this artifact
    /// as it stands ignores this. The canonical route replays the module's
    /// statements from the canonical HIR instead, and a spliced copy has no
    /// statement of its own; see [`crate::ir::ReachingSnapshotPlan`].
    ///
    /// Empty for a module that reads no reassigned variable — which is all but
    /// five of the shipped estate — so its serialized artifact is the one the
    /// pre-repair compiler wrote.
    #[serde(default)]
    pub reaching_snapshots: crate::ir::ReachingSnapshotPlan,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CompiledZiPolynomial {
    Coefficients(Vec<BytecodeProgram>),
    Roots(Vec<(BytecodeProgram, BytecodeProgram)>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledZiFilterDefinition {
    pub numerator: CompiledZiPolynomial,
    pub denominator: CompiledZiPolynomial,
    pub period: BytecodeProgram,
    pub first_transition: BytecodeProgram,
}

pub use crate::zfilter::{ZiPolynomialLayout, ZiRuntimeLayout};

#[cfg(test)]
mod zi_runtime_layout_tests {
    use super::{ZiPolynomialLayout, ZiRuntimeLayout};

    #[test]
    fn shared_operand_budget_accepts_boundary_and_rejects_one_over() {
        let at_limit = ZiRuntimeLayout {
            filter_id: 0,
            numerator: ZiPolynomialLayout::Coefficients { len: 1019 },
            denominator: ZiPolynomialLayout::Coefficients { len: 1 },
            direct_assignment: false,
        };
        assert_eq!(
            at_limit.validate_operand_budget().unwrap(),
            crate::zfilter::MAX_ZI_RUNTIME_OPERANDS
        );
        assert!(at_limit.native_descriptor().is_some());

        let over_limit = ZiRuntimeLayout {
            numerator: ZiPolynomialLayout::Coefficients { len: 1020 },
            ..at_limit
        };
        let error = over_limit.validate_operand_budget().unwrap_err();
        assert!(error.to_string().contains("platform-uniform maximum 1024"));
        assert!(over_limit.native_descriptor().is_none());
        assert!(over_limit.freeze_filter(&[]).is_err());
    }

    #[test]
    fn mixed_roots_and_coefficients_use_scalar_slots_and_overflow_fails_closed() {
        let mixed = ZiRuntimeLayout {
            filter_id: 0,
            numerator: ZiPolynomialLayout::Roots { len: 509 },
            denominator: ZiPolynomialLayout::Coefficients { len: 2 },
            direct_assignment: false,
        };
        assert_eq!(mixed.validate_operand_budget().unwrap(), 1024);

        let overflow = ZiRuntimeLayout {
            numerator: ZiPolynomialLayout::Roots { len: usize::MAX },
            ..mixed
        };
        assert!(overflow.checked_operand_count().is_none());
        assert!(overflow.validate_operand_budget().is_err());
        assert!(overflow.native_descriptor().is_none());

        let packed_over_limit = (1020_usize << 32) | (1_usize << 47);
        assert!(ZiRuntimeLayout::from_native_descriptor(packed_over_limit).is_none());
    }
}

/// Compiled noise source: PSD evaluated at the operating point, injected
/// at the originating contribution's branch during noise analysis
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledNoiseSource {
    /// Dense syntactic process identity (labels do not define correlation).
    #[serde(default)]
    pub process_id: usize,
    /// Only synthetic AC unit processes have a quadrature. Physical noise
    /// processes can carry any user-supplied label.
    pub ac_quadrature: Option<crate::semantic::AcQuadrature>,
    /// Positive injection node
    pub pos: StampIndex,
    /// Negative injection node
    pub neg: StampIndex,
    /// Current contribution (true) injects across the nodes; a potential
    /// contribution injects at its branch-equation row as a series EMF
    pub is_current: bool,
    /// Branch ordinal for potential contributions
    pub branch_ordinal: Option<usize>,
    /// Originating stamp program (activation gates with it)
    pub program_idx: usize,
    /// Power spectral density at the operating point (A²/Hz for current
    /// contributions, V²/Hz for potential contributions). For table
    /// sources this is the amplitude-squared scale on the interpolated
    /// value.
    pub psd_program: BytecodeProgram,
    /// Flicker frequency exponent program (None = white)
    pub exponent_program: Option<BytecodeProgram>,
    /// Frequency-interpolated PSD table: sorted (f, p) points and whether
    /// interpolation runs in log-log coordinates
    pub table: Option<(Vec<(f64, f64)>, bool)>,
    /// Source label from the noise function's name argument
    pub name: Option<SmolStr>,
    /// Every coherent circuit injection produced by this process.
    #[serde(default)]
    pub injections: Vec<CompiledNoiseInjection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledNoiseInjection {
    pub pos: StampIndex,
    pub neg: StampIndex,
    pub is_current: bool,
    pub branch_ordinal: Option<usize>,
    pub program_idx: usize,
    /// Sign with which the originating equation value enters the solver RHS.
    /// Direct current KCL and indirect constraints use -1; direct potential
    /// equations use +1. This is observable when one correlated process mixes
    /// contribution forms.
    #[serde(default = "default_noise_rhs_sign")]
    pub rhs_sign: f64,
    /// Complex transfer gain evaluated by the shared frequency-domain VM.
    pub gain_program: BytecodeProgram,
}

fn default_noise_rhs_sign() -> f64 {
    1.0
}

/// Lookup table for $table_model interpolation
///
/// Provides commercial-grade interpolation with:
/// - Binary search for O(log n) lookup performance
/// - The control string's interpolation degree and per-end extrapolation
/// - Proper handling of edge cases (empty, single point, duplicate x)
/// - Optional derivative computation for Jacobian calculation
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LookupTable {
    /// X (input) values - must be sorted in ascending order
    pub x_data: Vec<f64>,
    /// Y (output) values - same length as x_data
    pub y_data: Vec<f64>,
    /// Optional table name for debugging
    pub name: Option<SmolStr>,
    /// Interpolation degree and extrapolation the control string selected.
    #[serde(default)]
    pub control: TableControl,
    /// Per-knot spline data: the knot slopes of a quadratic spline, or the
    /// knot second derivatives of a cubic one. Empty for the other degrees.
    #[serde(default)]
    pub knots: Vec<f64>,
    /// Multi-input calls use nested isolines. Single-input calls stay flat.
    #[serde(default)]
    pub(crate) grid: Option<std::sync::Arc<grid::TableGrid>>,
}

/// How `$table_model` interpolates between its data points (Verilog-AMS LRM
/// 2.4 section 9.21, the leading character of a control-string field).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TableInterpolation {
    /// `D`: the value of the closest data point.
    Discrete,
    /// `1`: piecewise linear (the default).
    #[default]
    Linear,
    /// `2`: C1 quadratic spline with knots at the data points.
    Quadratic,
    /// `3`: cubic spline, zero slope at clamped ends and natural otherwise.
    Cubic,
}

/// Polynomial derivative applied to a tangent at the original lookup input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TableDerivative {
    First,
    Second,
    Third,
}

impl TableDerivative {
    pub(crate) fn next(self, interpolation: TableInterpolation) -> Option<Self> {
        match (self, interpolation) {
            (Self::First, TableInterpolation::Quadratic | TableInterpolation::Cubic) => {
                Some(Self::Second)
            }
            (Self::Second, TableInterpolation::Cubic) => Some(Self::Third),
            _ => None,
        }
    }
}

/// What `$table_model` does with an input outside the data (the `C`/`L`/`E`
/// characters of a control-string field).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TableExtrapolation {
    /// `C`: hold the end value.
    Clamp,
    /// `L`: continue along the interpolant's slope at the end (the default).
    #[default]
    Linear,
    /// `E`: an out-of-range input is a runtime error.
    Error,
}

/// The parsed control string of one `$table_model` dimension.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TableControl {
    pub interpolation: TableInterpolation,
    /// Below the first data point.
    pub below: TableExtrapolation,
    /// Above the last data point.
    pub above: TableExtrapolation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledParameter {
    #[serde(default)]
    pub instance_string: Option<Box<crate::types::InstanceString>>,
    pub name: SmolStr,
    /// Exposed through the selected module's instance-facing ABI. Hidden
    /// hierarchy slots still participate in default and range evaluation.
    #[serde(default = "default_true")]
    pub is_public: bool,
    /// Alternate instance-facing names (aliasparam); setting an alias
    /// writes this parameter
    pub aliases: Vec<SmolStr>,
    /// `parameter real x = inf;` names the Verilog-AMS infinity, which JSON has
    /// no spelling for, so this encodes through [`crate::json_float`].
    #[serde(with = "crate::json_float")]
    pub default: f64,
    /// Program computing the default from other parameters (evaluated in
    /// declaration order for parameters the instance did not set)
    pub default_program: Option<BytecodeProgram>,
    /// Whether the declared parameter type is `integer`.
    #[serde(default)]
    pub is_integer: bool,
    /// Read-only array cells are initialized by declaration programs. This
    /// parameter slot carries identity/given metadata, never a scalar value.
    #[serde(default)]
    pub is_array: bool,
    /// Numeric value captured by an elaboration dependency.
    #[serde(default, with = "crate::json_float::option")]
    pub elaboration_value: Option<f64>,
    #[serde(default)]
    pub elaboration_given: Option<bool>,
    /// Declared literal range bounds. `from (0:inf)` does *not* put an infinity
    /// here — the parser reads `inf` in a bound as the absence of a bound — but
    /// a bound literal too large for a `f64` parses to one, so both encode
    /// through [`crate::json_float`]. Written as `null` an infinite bound would
    /// read back as `None`, deleting the declared bound instead of refusing it.
    #[serde(with = "crate::json_float::option")]
    pub min: Option<f64>,
    #[serde(with = "crate::json_float::option")]
    pub max: Option<f64>,
    /// Runtime parameter index supplying the lower bound.
    #[serde(default)]
    pub min_parameter: Option<usize>,
    /// Runtime parameter index supplying the upper bound.
    #[serde(default)]
    pub max_parameter: Option<usize>,
    /// Program computing a parameter-dependent lower bound.
    #[serde(default)]
    pub min_program: Option<BytecodeProgram>,
    /// Program computing a parameter-dependent upper bound.
    #[serde(default)]
    pub max_program: Option<BytecodeProgram>,
    /// Whether equality with the lower bound is forbidden.
    #[serde(default)]
    pub min_exclusive: bool,
    /// Whether equality with the upper bound is forbidden.
    #[serde(default)]
    pub max_exclusive: bool,
    /// Explicitly excluded values. The same fold that fills `min` and `max`,
    /// and without a bound's `inf`-is-an-absence rule — `exclude inf` is the
    /// ordinary constant and folds to an infinity — so this encodes through
    /// [`crate::json_float`] too.
    #[serde(default, with = "crate::json_float::vec")]
    pub exclude: Vec<f64>,
    /// Runtime parameter indices whose values are explicitly excluded.
    #[serde(default)]
    pub exclude_parameters: Vec<usize>,
    /// Programs computing parameter-dependent excluded values.
    #[serde(default)]
    pub exclude_programs: Vec<BytecodeProgram>,
    /// Complete interval set, with programs for instance-dependent endpoints.
    #[serde(default)]
    pub intervals: Vec<crate::types::NumericInterval<BytecodeProgram>>,
}

const fn default_true() -> bool {
    true
}

/// A `ddt` whose charge holds the value of other `ddt`s of its module, by the
/// slots their records own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NestedDerivative {
    /// The outer `ddt`.
    pub slot: u32,
    /// The `ddt`s whose values its charge holds, at any depth.
    pub rates: Vec<u32>,
}

/// What a quantity of a module is formed from by arithmetic alone, as far as
/// the next `ddt`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FormedFrom {
    /// The nodes whose potentials it holds.
    pub nodes: Vec<StampIndex>,
    /// The slots of the `ddt`s whose values it holds.
    pub rates: Vec<u32>,
}

/// Where a module takes rates to and from: it may differentiate what a node
/// brings it, and set a node to a rate.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RateFlow {
    /// The operand of each `ddt`, by the slot of its record.
    pub operands: Vec<(u32, FormedFrom)>,
    /// What each direct potential contribution sets its branch to, by stamp
    /// program.
    pub voltages: Vec<(usize, FormedFrom)>,
}

/// One analog operator with state a module's noise depends on, and how.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoiseOperatorSite {
    /// The canonical name of the operator that owns the record (`ddt`, `idt`,
    /// `idtmod`, `laplace`, `absdelay`, ...).
    pub operator: SmolStr,
    /// The record's slot within its state family, as the operator's
    /// instructions address it.
    pub slot: u32,
    /// Its output decides whether a process is active, its power, its
    /// exponent or its table.
    pub power: bool,
    /// Its output is read by the gain of a process into an equation.
    pub gain: bool,
    /// A process reaches an equation through it, as part of its input.
    pub routing: bool,
    /// Its output reaches an equation of the module. Clear where only the
    /// power of the noise reads it.
    pub equations: bool,
}

impl NoiseOperatorSite {
    /// The site a periodic solver supplies the output of, for an operator it
    /// can carry.
    pub fn periodic_site(&self) -> Option<crate::vm::PeriodicOperatorSite> {
        use crate::vm::PeriodicOperatorKind as Kind;
        let kind = match self.operator.as_str() {
            "ddt" => Kind::Derivative,
            "idt" => Kind::Integral,
            "idtmod" => Kind::WrappedIntegral,
            "laplace" => Kind::Laplace,
            "absdelay" => Kind::Delay,
            _ => return None,
        };
        Some(crate::vm::PeriodicOperatorSite {
            kind,
            slot: self.slot as usize,
        })
    }
}

/// Where one analog operator with state was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalogOperatorOrigin {
    /// The operator as the module wrote it, lowercase and without a `$`:
    /// `idt`, `laplace_nd`, `last_crossing`, ...
    pub operator: SmolStr,
    /// The canonical name of the state family that owns its record (`idt`,
    /// `laplace`, `absdelay`, `cross`, ...).
    pub family: SmolStr,
    /// The record's slot within that family, as the operator's instructions
    /// address it.
    pub slot: u32,
    /// The file's name, without its directory, and the one-based line,
    /// when the compile had the source text to locate the call in.
    pub location: Option<(SmolStr, u32)>,
}

impl AnalogOperatorOrigin {
    /// `file:line`, when the compile located the call.
    pub fn location(&self) -> Option<String> {
        self.location
            .as_ref()
            .map(|(file, line)| format!("{file}:{line}"))
    }
}

/// Stamp program for a contribution
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StampProgram {
    /// Which row/col this stamps to
    pub stamp_locations: Vec<StampLocation>,
    /// The bytecode program to evaluate the value
    pub value_program: BytecodeProgram,
    /// Limiter displacement propagated through the residual. Subtract only
    /// when forming the Newton companion RHS; physical values stay unchanged.
    pub limiter_correction: Option<BytecodeProgram>,
    /// Jacobian programs (one per derivative)
    pub jacobian_programs: Vec<JacobianEntry>,
    /// Reactive Jacobian programs: dQ/dx of the contribution's ddt()
    /// operand. AC analysis stamps these as jw * dQ/dx (capacitances for
    /// current contributions, inductances for potential contributions).
    pub reactive_jacobians: Vec<JacobianEntry>,
    /// For potential contributions: the branch-current unknown this
    /// equation defines. None for current contributions.
    pub branch_ordinal: Option<usize>,
    /// Indirect contribution: the value program computes a constraint
    /// residual stamped current-style onto the branch row (the device
    /// accumulates its companion RHS like a KCL row, not a source row)
    pub indirect: bool,
    /// Instance-static activation condition (parameter-only). When it
    /// evaluates to zero the program is skipped entirely - for potential
    /// contributions this leaves the branch open instead of shorting it.
    pub static_condition: Option<BytecodeProgram>,
}

/// Assignment program for a variable
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssignmentProgram {
    pub occurrence_source: Option<crate::analog_occurrences::AnalogOccurrenceSource>,
    /// Index of variable being assigned
    pub var_index: usize,
    /// The bytecode program to compute the value
    pub program: BytecodeProgram,
}

/// One evaluation step: a variable assignment or a runtime-bounded loop
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AssignmentStep {
    /// Compute a value and store it in a variable
    Assign(AssignmentProgram),
    /// Compute an element index and a value, then store the value in
    /// element `index - lower` of the contiguous variable run at `base`.
    /// Out-of-range indexes are a runtime error (never a silent skip).
    AssignIndexed {
        /// Source aggregate assignment and declaration-order member.
        occurrence_source: Option<crate::analog_occurrences::AnalogOccurrenceSource>,
        /// First element's variable slot
        base: usize,
        /// Number of elements
        len: usize,
        /// Declared lower bound
        lower: i64,
        /// Element index program
        index: BytecodeProgram,
        /// Value program
        value: BytecodeProgram,
    },
    /// Execute the body steps while the condition program evaluates
    /// nonzero (re-checked before every iteration)
    Loop {
        condition: BytecodeProgram,
        body: Vec<AssignmentStep>,
    },
    Task(crate::analog_tasks::AnalogTaskCall<BytecodeProgram, crate::canonical_ir::SourceSpanRef>),
    Initialization {
        phase: rspice_veriloga_runtime::AnalogEvaluationPhase,
        body: Vec<AssignmentStep>,
    },
}

/// Location to stamp in matrix
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StampLocation {
    pub row: StampIndex,
    pub col: StampIndex,
    pub sign: f64,
}

/// Index for stamping (terminal, internal node, branch unknown, or ground)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StampIndex {
    Terminal(usize),
    Internal(usize),
    /// Branch-current unknown introduced by a potential contribution
    Branch(usize),
    Ground,
}

/// Differentiation column axis of a Jacobian entry
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum ColumnAxis {
    /// Unified node index (terminals first, then internal nodes)
    Node(usize),
    /// Branch-current unknown ordinal
    Branch(usize),
}

/// A branch-current unknown of a potential contribution
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledBranchSource {
    /// Scoped declaration identity; unnamed sources use their endpoint pair.
    pub declared_name: Option<SmolStr>,
    /// Positive node of the source branch
    pub pos: StampIndex,
    /// Negative node of the source branch
    pub neg: StampIndex,
    /// Constrained by an indirect contribution: the branch row holds the
    /// constraint equation, so the structural V(p)-V(n) row entries are
    /// not stamped (the KCL column couplings remain)
    pub indirect: bool,
    /// Evaluated once after parameter defaults and overrides are resolved.
    pub equation_abstol: Option<BytecodeProgram>,
}

/// A switch branch whose current only its own equation reads, and whose
/// every potential write is the literal zero.
///
/// In its potential arm the branch shorts `pos` to `neg`. When an instance
/// binds both to one circuit node, that row and the current's KCL column are
/// empty: the short carries no current anyone can observe, so the host holds
/// the current at zero, as a host that merges the two nodes drops it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledShortingSwitch {
    /// The variable slot holding the branch's source kind, 1 in the
    /// potential arm.
    pub kind: usize,
    /// The branch's current unknown, an internal state node.
    pub state: StampIndex,
    pub pos: StampIndex,
    pub neg: StampIndex,
}

/// Jacobian entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JacobianEntry {
    pub row: StampIndex,
    pub col: StampIndex,
    /// Differentiation axis of this column (node voltage or branch
    /// current). Used to compute the companion RHS term G*x.
    pub col_axis: ColumnAxis,
    /// Sign applied to the derivative value when stamping
    pub sign: f64,
    pub program: BytecodeProgram,
}

/// Bytecode program for expression evaluation
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BytecodeProgram {
    pub instructions: Vec<Instruction>,
}

/// Contiguous variable bank selected by a runtime index.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct VariableRead {
    pub base: usize,
    pub len: usize,
    pub lower: i64,
}

/// Discrete bank with a parallel validity flag for every cell.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DiscreteVariableRead {
    pub base: usize,
    pub validity_base: usize,
    pub len: usize,
    pub lower: i64,
}

/// Encoded packed bits with independent word and bit selectors.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PackedVariableRead {
    pub base: usize,
    pub validity_base: usize,
    pub len: usize,
    pub layout: rspice_veriloga_runtime::array_index::PackedArrayLayout,
}

/// VM instructions. Box large selector and filter layouts to keep the
/// stride of every arithmetic operation small. The boxed operands retain
/// the names and field order of existing serialized programs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Instruction {
    /// Push constant. `$bound_step` resets its hidden task variable to `+inf`
    /// on every evaluation, and `inf` is a Verilog-AMS constant a body may push
    /// directly, so this encodes through [`crate::json_float`].
    PushConst(#[serde(with = "crate::json_float")] f64),
    /// Push parameter value
    PushParam(usize),
    /// Push 1.0 if the parameter was explicitly set on the instance
    PushParamGiven(usize),
    /// Push the value of a branch-current unknown (potential contribution)
    PushBranchCurrent(usize),
    /// Push voltage V(i, j)
    PushVoltage(usize, usize),
    /// Push current I(i, j)
    PushCurrent(usize, usize),
    /// Push internal node voltage (for internal nodes not in port list)
    PushInternalVoltage(usize),
    /// Push variable value
    PushVariable(usize),
    /// Pop an element index, then push the value of element
    /// `index - lower` from the contiguous variable run at `base`.
    /// Out-of-range indexes are a runtime error.
    PushVariableDyn(Box<VariableRead>),
    /// Evaluate one selected numeric discrete cell and its availability together.
    PushDiscreteVariableDyn(Box<DiscreteVariableRead>),
    /// Pop bit then word selectors, read one encoded chunk and decode one bit.
    PushPackedVariableDyn(Box<PackedVariableRead>),
    /// Push temperature
    PushTemperature,
    /// Push thermal voltage
    PushVt,
    /// Push k/q, the factor `$vt(T)` multiplies its temperature by
    PushVtPerKelvin,
    /// Push time
    PushTime,
    /// Push the instance multiplicity ($mfactor)
    PushMfactor,
    /// Required simulator-owned value.
    PushSimParamValue(rspice_veriloga_runtime::SimulationParameter),
    /// Query availability, as zero or one.
    PushSimParamPresent(rspice_veriloga_runtime::SimulationParameter),
    /// Push whether an external terminal is connected on this instance.
    PushPortConnected(usize),
    /// Z-domain filter: lazily freeze its leading definition operands, then
    /// pop transition time and input and push sampled output.
    ZiState(Box<ZiRuntimeLayout>),
    /// Read-only exact Jacobian view of a Zi site. It never writes the site's
    /// sample candidate or accepted state.
    ZiStateDerivative(Box<ZiRuntimeLayout>),
    /// Binary operations
    Add,
    Sub,
    Mul,
    Div,
    Pow,
    /// Modulus (fmod semantics on reals, LRM 4.2.3)
    Mod,
    /// Signed-32-bit bitwise/logical-shift operations. Runtime conversion
    /// rounds to nearest with half cases away from zero.
    Shl,
    Shr,
    BitAnd,
    BitOr,
    BitXor,
    /// Unary operations
    Neg,
    /// Functions
    Abs,
    Sqrt,
    Exp,
    Log,
    Log10,
    Sin,
    Cos,
    Tan,
    Sinh,
    Cosh,
    Tanh,
    Min,
    Max,
    /// Limited exponential (for convergence)
    Limexp,
    /// CMC-style limited exponential with low-side clamp.
    LimitedExp,
    /// Inverse trigonometric functions
    Asin,
    Acos,
    Atan,
    Asinh,
    Acosh,
    Atanh,
    Atan2, // 2-argument arctangent(y, x)
    Hypot, // Euclidean norm without raw-square overflow/underflow
    /// `2 * terms + 1` stack operands: product pairs and the final divisor.
    SumProductsDiv(usize),
    /// Tangent product whose operands must remain independent in AC.
    TangentProduct(crate::small_signal::Product),
    /// Rounding functions
    Floor,
    Ceil,
    /// Power function (2-argument)
    FnPow,
    /// Comparison operations (return 1.0 for true, 0.0 for false)
    Gt, // Greater than
    Lt, // Less than
    Ge, // Greater than or equal
    Le, // Less than or equal
    Eq, // Equal
    Ne, // Not equal
    /// Logical operations
    And, // Logical and
    Or, // Logical or
    Not, // Logical not
    /// State-based time derivative: `ddt(expr)` using the solver's active
    /// companion rule; records the current candidate into state.
    /// Stack: `[expr] -> [d(expr)/dt]`
    DdtState(usize),
    /// Derivative of the current DDT candidate using this site's history.
    /// Stack: `[candidate, input_derivative] -> [derivative]`
    DdtDerivativeState(usize),
    /// State-based integration: `idt(expr, ic)` using the solver's active
    /// companion rule; returns `ic` at DC.
    /// Stack: `[expr, ic] -> [integral]`
    IdtState(usize),
    /// Wrapped integration: idtmod(expr, ic, modulus, offset)
    /// The integral folds into [offset, offset + modulus)
    /// Stack: `[expr, ic, modulus, offset] -> [wrapped integral]`
    IdtModState(usize),
    /// Derivative of the current integral candidate using this site's history.
    /// Stack: `[candidate, input_derivative, ic_derivative] -> [derivative]`
    IdtDerivativeState(usize),
    /// Derivative on the current circular-integrator branch.
    /// Stack: `[candidate, modulus, offset, input_derivative, ic_derivative,
    /// modulus_derivative] -> [derivative]`
    IdtModDerivativeState(usize),
    /// Companion Jacobian factor for idt: top-of-stack * dt (0 at DC)
    IdtJacobian,
    /// $limit function: bounds value change per iteration for convergence
    /// Uses state index to track previous value
    LimitState(usize),
    /// Lookup table interpolation: uses table_id to reference stored table
    /// Pops input value from stack, pushes interpolated result
    TableLookup(usize),
    /// Absolute delay: absdelay(expr, delay_time)
    /// Uses a circular buffer indexed by delay_id
    /// Stack: `[expr, delay_time] -> [delayed_value]`
    AbsDelayState(usize),
    /// Transition filter: piecewise-linear smoothing
    /// Stack: `[expr, delay, rise_time, fall_time] -> [filtered_value]`
    TransitionState(usize),
    /// Slew rate limiter
    /// Stack: `[expr, max_pos_slew, max_neg_slew] -> [limited_value]`
    SlewState(usize),
    /// Cross (threshold crossing detection)
    /// Stack: `[expr, direction, time_tol, expr_tol, enable] -> [0 or 1]`
    CrossState(usize),
    /// Last zero-crossing time with linear interpolation.
    /// Stack: `[expr, direction] -> [time or -1]`
    LastCrossingState(usize),
    /// White noise source (returns 0 in time domain, contributes to noise analysis)
    /// Stack: `[power] -> [0]`
    WhiteNoise,
    /// Flicker noise source (1/f noise)
    /// Stack: `[power, exponent] -> [0]`
    FlickerNoise,
    /// Analysis check: returns 1 if analysis matches, else 0
    /// Parameter: analysis type ID (0=dc, 1=ac, 2=tran, etc.)
    Analysis(u8),
    /// Above event: initial-positive and rising zero-crossing detection
    /// Stack: `[expr, time_tol, expr_tol, enable] -> [0 or 1]`
    AboveState(usize),
    /// Timer event: one-shot or periodic time-based trigger
    /// Stack: `[start_time, period, time_tol, enable] -> [0 or 1]`
    TimerState(usize),
    /// Laplace filter in state-space form using the solver's active companion
    /// rule during transient analysis.
    /// Stack: `[input] -> [filtered]`
    LaplaceState(usize),
    /// Conditional: if top is nonzero, use second, else third
    IfElse,
    /// Read-only exact Jacobian action of a Laplace site.
    /// Stack: `[input derivative] -> [filtered derivative]`
    ///
    /// Appended to preserve the serialized discriminants of all preceding
    /// bytecode instructions.
    LaplaceStateDerivative(usize),
    /// Read-only exact Jacobian action of one `slew` candidate.
    /// Stack: `[input, d_input, pos_rate, d_pos_rate, neg_rate, d_neg_rate]`
    /// -> `[d_output]`.
    ///
    /// Appended to preserve every preceding serialized discriminant.
    SlewStateDerivative(usize),
    /// Read-only exact Jacobian action of one `transition` candidate.
    /// Stack: `[input, input derivative, delay, rise time, fall time]`
    /// -> `[output derivative]`.
    ///
    /// Appended to preserve every preceding serialized discriminant.
    TransitionStateDerivative(usize),
    /// Absolute delay with an explicit maximum-delay operand.
    /// Stack: `[expr, delay_time, max_delay] -> [delayed_value]`.
    ///
    /// Appended to preserve every preceding serialized discriminant.
    AbsDelayStateMax(usize),
    /// Exact first derivative of absolute delay without maxdelay.
    /// Stack: `[expr, d_expr, delay_time, d_delay_time] -> [d_delayed_value]`.
    AbsDelayStateDerivative(usize),
    /// Exact first derivative of absolute delay with maxdelay.
    /// Stack: `[expr, d_expr, delay_time, d_delay_time, max_delay]`
    /// -> `[d_delayed_value]`.
    AbsDelayStateDerivativeMax(usize),
    /// Pop a condition; skip this many following instructions when it is zero.
    JumpIfFalse(usize),
    /// Skip this many following instructions. Only [`Self::JumpBack`] goes
    /// backward.
    Jump(usize),
    /// Type-resolved signed 32-bit arithmetic.
    IntegerArithmetic(crate::integer_runtime::IntegerArithmeticOperation),
    /// Validate the primal and derivative, retaining failures through comparisons.
    /// Stack: `[primal, derivative] -> [derivative]`.
    CheckedValue,
    /// Validate the left discrete-input validity flag and return the right numeric value.
    DiscreteValue,
    /// A named limiter's previous Newton iterate, seeded from the oriented
    /// proposal before the limiter has produced a candidate.
    /// Stack: `[oriented proposed] -> [previous]`.
    NamedLimiterPrevious(usize),
    /// Publish a named limiter's candidate as the iterate the next evaluation
    /// reads back, returning what the limiter admitted.
    /// Stack: `[oriented proposed, candidate] -> [limited]`.
    NamedLimiterStore(usize),
    /// Mixed input/timing action of an absolute-delay candidate.
    /// Stack: `[expr, input_partial, delay_time, delay_partial]` -> `[mixed]`.
    /// Appended to preserve preceding serialized discriminants.
    AbsDelayStateMixedDerivative(usize),
    /// Mixed action with an explicit maximum-delay operand after delay_partial.
    AbsDelayStateMixedDerivativeMax(usize),
    /// Stack: `[input, input_derivative] -> [table_slope * input_derivative]`.
    /// Applies the payload before dividing so a local slope need not fit f64.
    TableDerivativeApply(usize),
    /// Checked relative array coordinate; appended to preserve serialized discriminants.
    ArrayIndex {
        lower: i64,
        len: u32,
    },
    /// Call the value-returning system function at `site` of
    /// [`CompiledModel::analog_system_calls`].
    /// Stack: `[operand 0, .., operand n-1] -> [value]`.
    SystemCall {
        site: u32,
        operands: u32,
    },
    /// Output `index` of the latest call at `site`, or the target's own
    /// value when that call did not assign it.
    /// Stack: `[target] -> [value]`.
    SystemOutput {
        site: u32,
        index: u32,
    },
    /// A `ddt` whose charge the contributions it reaches integrate instead
    /// (see [`crate::row_charge`]): it adds nothing where it is written.
    /// Stack: `[expr] -> [0]`; appended to preserve serialized discriminants.
    RowIntegratedDdt,
    /// The derivative of a [`Self::RowIntegratedDdt`].
    /// Stack: `[candidate, input_derivative] -> [0]`
    RowIntegratedDdtDerivative,
    /// Pop a value into this program's local.
    /// Stack: `[value] -> []`
    StoreLocal(usize),
    /// Push this program's local, which an earlier instruction stored.
    /// Stack: `[] -> [value]`
    LoadLocal(usize),
    /// Resume this many instructions before the one after this jump: a
    /// loop's back edge. Stack: `[] -> []`
    JumpBack(usize),
    /// Same two operands and site as `TableDerivativeApply`, with an explicit
    /// polynomial derivative. Appended to keep existing bytecode discriminants.
    TableHigherDerivativeApply(usize, TableDerivative),
    /// Inputs in outer-to-inner order. Two bits per axis give the partial
    /// derivative order, with all zeros selecting the value.
    TableGrid {
        slot: usize,
        dimensions: u8,
        orders: u32,
    },
    ExpM1,
    Ln1p,
    /// Locally constant integer quotient for the derivative of real remainder.
    RemainderQuotient,
    /// Use exp(x + 709) below -709 and the cached exp(x) otherwise.
    ExpTail,
}

impl Instruction {
    pub fn push_variable_dyn(base: usize, len: usize, lower: i64) -> Self {
        Self::PushVariableDyn(Box::new(VariableRead { base, len, lower }))
    }

    /// Value bank, length, and optional paired validity bank.
    pub(crate) fn dynamic_read(&self) -> Option<(usize, usize, Option<usize>)> {
        match self {
            Self::PushVariableDyn(read) => Some((read.base, read.len, None)),
            Self::PushDiscreteVariableDyn(read) => {
                Some((read.base, read.len, Some(read.validity_base)))
            }
            Self::PushPackedVariableDyn(read) => {
                Some((read.base, read.len, Some(read.validity_base)))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
#[test]
fn bytecode_keeps_large_operands_out_of_line_and_reads_existing_models() {
    use serde_json::json;

    // A compact model can contain tens of millions of instructions.
    assert!(std::mem::size_of::<Instruction>() <= 24);
    let polynomial = json!({"Coefficients": {"len": 1}});
    let filter = json!({"filter_id": 3, "numerator": polynomial,
        "denominator": polynomial, "direct_assignment": false});
    let record = json!([
        {"PushVariableDyn": {"base": 2, "len": 3, "lower": -1}},
        {"PushDiscreteVariableDyn": {"base": 0, "validity_base": 2, "len": 2, "lower": 4}},
        {"PushPackedVariableDyn": {"base": 2, "validity_base": 4, "len": 2,
            "layout": {"word_lower": -3, "word_len": 2, "packed_msb": 7, "packed_lsb": 0}}},
        {"ZiState": filter},
        {"ZiStateDerivative": filter}
    ]);
    let ops: Vec<Instruction> = serde_json::from_value(record.clone()).unwrap();
    assert_eq!(serde_json::to_value(&ops).unwrap(), record);
    assert_eq!(ops[0].dynamic_read(), Some((2, 3, None)));
    assert_eq!(ops[1].dynamic_read(), Some((0, 2, Some(2))));
    assert_eq!(ops[2].dynamic_read(), Some((2, 2, Some(4))));
}

impl CompiledParameter {
    /// The programs that bound this parameter: its computed lower and upper
    /// bounds, its computed exclusions, then each interval's endpoints.
    pub(crate) fn constraint_programs(&self) -> impl Iterator<Item = &BytecodeProgram> {
        self.min_program
            .iter()
            .chain(&self.max_program)
            .chain(&self.exclude_programs)
            .chain(
                self.intervals
                    .iter()
                    .flat_map(|interval| interval.expressions()),
            )
    }
}

impl CompiledModel {
    /// The steps the cold pre-simulation phase `phase` runs, in order: for
    /// the declarations, the assignments that initialize a variable `analog
    /// initial` reads come first.
    pub(crate) fn initialization_steps(
        &self,
        phase: rspice_veriloga_runtime::AnalogEvaluationPhase,
    ) -> impl Iterator<Item = &AssignmentStep> {
        let declares = phase == rspice_veriloga_runtime::AnalogEvaluationPhase::Declarations;
        let prologue = self.assignment_steps.iter().filter(move |step| {
            declares
                && matches!(step, AssignmentStep::Assign(assignment)
                    if self
                        .initialization_prologue_variables
                        .contains(&assignment.var_index))
        });
        let body = self
            .assignment_steps
            .iter()
            .filter_map(move |step| match step {
                AssignmentStep::Initialization {
                    phase: selected,
                    body,
                } if *selected == phase => Some(body),
                _ => None,
            });
        prologue.chain(body.flatten())
    }

    /// Whether the module has a cold pre-simulation phase at all.
    pub(crate) fn has_initialization(&self) -> bool {
        self.assignment_steps
            .iter()
            .any(|step| matches!(step, AssignmentStep::Initialization { .. }))
    }

    /// The task call at `site`, wherever the assignment steps nest it.
    pub fn analog_task(
        &self,
        site: u32,
    ) -> Option<
        &crate::analog_tasks::AnalogTaskCall<BytecodeProgram, crate::canonical_ir::SourceSpanRef>,
    > {
        let mut pending = vec![self.assignment_steps.as_slice()];
        while let Some(steps) = pending.pop() {
            for step in steps {
                match step {
                    AssignmentStep::Task(task) if task.site == site => return Some(task),
                    AssignmentStep::Loop { body, .. }
                    | AssignmentStep::Initialization { body, .. } => pending.push(body),
                    _ => {}
                }
            }
        }
        None
    }

    /// Contribution `index` as a diagnostic names it: its index, then where
    /// it was written and what it says when the compile recorded that.
    pub fn contribution_label(&self, index: usize) -> String {
        match self.contribution_source(index) {
            Some(source) => format!("contribution {index} ({source})"),
            None => format!("contribution {index}"),
        }
    }

    /// `file:line: text` of contribution `index`, when the compile knew it.
    pub fn contribution_source(&self, index: usize) -> Option<&str> {
        self.contribution_sources
            .get(index)
            .map(SmolStr::as_str)
            .filter(|source| !source.is_empty())
    }

    /// Record where each contribution was written. `sources` is indexed like
    /// the stamp programs; a list of any other length describes some other
    /// module and is not recorded.
    pub(crate) fn locate_contributions(&mut self, sources: Vec<SmolStr>) {
        if sources.len() == self.stamp_programs.len() {
            self.contribution_sources = sources;
        }
    }

    /// Record where each analog operator with state was written.
    pub(crate) fn locate_analog_operators(&mut self, mut origins: Vec<AnalogOperatorOrigin>) {
        origins.sort_by(|left, right| {
            (left.family.as_str(), left.slot).cmp(&(right.family.as_str(), right.slot))
        });
        origins.dedup_by(|left, right| left.family == right.family && left.slot == right.slot);
        self.analog_operator_origins = origins;
    }

    /// Every located analog operator with state, by family and slot.
    pub fn analog_operator_origins(&self) -> &[AnalogOperatorOrigin] {
        &self.analog_operator_origins
    }

    /// The `ddt` records harmonic balance carries as unknowns of its own,
    /// or `None` when it cannot sample the module's residual.
    pub fn periodic_derivative_slots(&self) -> Option<&[u32]> {
        self.periodic_derivative_slots.as_deref()
    }

    /// The `ddt` records of this module whose charge holds the value of
    /// another of its `ddt`s. A rate that reaches a charge through a node or
    /// from another instance is not among them.
    pub fn nested_derivatives(&self) -> &[NestedDerivative] {
        self.nested_derivatives.as_deref().unwrap_or_default()
    }

    /// Where the operator owning slot `slot` of state family `family` (a
    /// canonical operator name: `idt`, `laplace`, `absdelay`, ...) was
    /// written, when the compile knew.
    pub fn analog_operator_origin(
        &self,
        family: &str,
        slot: usize,
    ) -> Option<&AnalogOperatorOrigin> {
        self.analog_operator_origins
            .iter()
            .find(|origin| origin.family == family && origin.slot as usize == slot)
    }

    /// Where the task call at `site` was written, when the compile knew.
    pub fn analog_task_origin(&self, site: u32) -> Option<&crate::analog_tasks::AnalogTaskOrigin> {
        self.analog_task_origins
            .iter()
            .find(|origin| origin.site == site)
    }

    /// Locate every task call through `locate`, which maps a call's span to
    /// its file and one-based line.
    pub(crate) fn locate_analog_tasks(
        &mut self,
        mut locate: impl FnMut(crate::canonical_ir::SourceSpanRef) -> Option<(SmolStr, u32)>,
    ) {
        let mut origins = Vec::new();
        let mut pending = vec![self.assignment_steps.as_slice()];
        while let Some(steps) = pending.pop() {
            for step in steps {
                match step {
                    AssignmentStep::Task(task) => {
                        if let Some((file, line)) = locate(task.span) {
                            origins.push(crate::analog_tasks::AnalogTaskOrigin {
                                site: task.site,
                                file,
                                line,
                            });
                        }
                    }
                    AssignmentStep::Loop { body, .. }
                    | AssignmentStep::Initialization { body, .. } => pending.push(body),
                    _ => {}
                }
            }
        }
        origins.sort_by_key(|origin| origin.site);
        origins.dedup_by_key(|origin| origin.site);
        self.analog_task_origins = origins;
        for call in &mut self.analog_system_calls {
            if let Some((file, line)) = locate(call.span) {
                call.site.file = file.to_string();
                call.site.line = line;
            }
        }
    }

    /// Place each task call where `original`, compiled from the same text,
    /// placed the call at the same span.
    ///
    /// A specialization compiles the expanded text its artifact retained,
    /// not the files that text was expanded from, so it cannot place a task
    /// itself; it places each where the model it specializes did, in the
    /// file and on the line the call was written, as a replay places its
    /// processes and system calls. A call `original` did not place keeps
    /// the place it has.
    pub fn locate_analog_tasks_as(&mut self, original: &Self) {
        // Operator records are numbered per site in the module's text, so a
        // specialization's record sits where the original's of the same
        // operator was written.
        for origin in &mut self.analog_operator_origins {
            if let Some(placed) = original
                .analog_operator_origin(&origin.family, origin.slot as usize)
                .filter(|placed| placed.operator == origin.operator)
            {
                origin.location = placed.location.clone();
            }
        }
        let placed: std::collections::HashMap<_, _> = original
            .analog_task_spans()
            .into_iter()
            .filter_map(|(site, span)| {
                let origin = original.analog_task_origin(site)?;
                Some(((span.source_file_id, span.start), origin.clone()))
            })
            .collect();
        let mut origins: Vec<_> = self
            .analog_task_spans()
            .into_iter()
            .filter_map(|(site, span)| {
                placed
                    .get(&(span.source_file_id, span.start))
                    .map(|origin| crate::analog_tasks::AnalogTaskOrigin {
                        site,
                        ..origin.clone()
                    })
                    .or_else(|| self.analog_task_origin(site).cloned())
            })
            .collect();
        origins.sort_by_key(|origin| origin.site);
        origins.dedup_by_key(|origin| origin.site);
        self.analog_task_origins = origins;
        for call in &mut self.analog_system_calls {
            if let Some(placed) = original.analog_system_calls.iter().find(|placed| {
                (placed.span.source_file_id, placed.span.start)
                    == (call.span.source_file_id, call.span.start)
            }) {
                call.site.file.clone_from(&placed.site.file);
                call.site.line = placed.site.line;
            }
        }
    }

    /// Every task call's site and span.
    fn analog_task_spans(&self) -> Vec<(u32, crate::canonical_ir::SourceSpanRef)> {
        let mut spans = Vec::new();
        let mut pending = vec![self.assignment_steps.as_slice()];
        while let Some(steps) = pending.pop() {
            for step in steps {
                match step {
                    AssignmentStep::Task(task) => spans.push((task.site, task.span)),
                    AssignmentStep::Loop { body, .. }
                    | AssignmentStep::Initialization { body, .. } => pending.push(body),
                    _ => {}
                }
            }
        }
        spans
    }

    /// Resolve the shared ordinary/noise assignment representation.
    pub(crate) fn noise_assignment_replay(&self) -> &[AssignmentStep] {
        if self.noise_assignment_steps.is_empty() {
            &self.assignment_steps
        } else {
            &self.noise_assignment_steps
        }
    }

    /// Resolve a public parameter or alias, preferring exact spelling before
    /// the case-insensitive spelling used by SPICE instance assignments.
    pub fn parameter_index(&self, name: &str) -> Option<usize> {
        // Verilog-A is case-sensitive but SPICE decks are not: prefer an
        // exact match (parameter, then alias), then accept a
        // case-insensitive one (industry netlists write PSP's TOXO as
        // toxo). Aliases cannot collide with parameter names, so the
        // ordering only arbitrates between case-insensitive candidates.
        let params = &self.parameters;
        params
            .iter()
            .enumerate()
            .filter(|(_, p)| p.is_public)
            .find_map(|(index, p)| (p.name == name).then_some(index))
            .or_else(|| {
                params
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p.is_public)
                    .find_map(|(index, p)| {
                        p.aliases
                            .iter()
                            .any(|a| a.as_str() == name)
                            .then_some(index)
                    })
            })
            .or_else(|| {
                params
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p.is_public)
                    .find_map(|(index, p)| p.name.eq_ignore_ascii_case(name).then_some(index))
            })
            .or_else(|| {
                params
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p.is_public)
                    .find_map(|(index, p)| {
                        p.aliases
                            .iter()
                            .any(|a| a.eq_ignore_ascii_case(name))
                            .then_some(index)
                    })
            })
    }
}
