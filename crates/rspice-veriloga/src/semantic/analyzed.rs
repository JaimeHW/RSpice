//! Public analyzed-output data shapes produced by the semantic analyzer.

use super::{AnalyzedDigital, SymbolTable};
use crate::ast::{Expression, ParamType, PortDirection, SourceFile, VarType};
use crate::source::Span;
use crate::types::{ParameterRange as TypedParameterRange, ValueType};
pub use rspice_veriloga_runtime::AnalogEvaluationPhase;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use std::collections::HashMap;

/// An AC stimulus uses the same transfer calculation as a unit noise
/// process. Its quadrature, unlike a noise label, changes the excitation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub enum AcQuadrature {
    Real,
    Imaginary,
}

/// Analyzed source file with resolved symbols
#[derive(Debug, Clone)]
pub struct AnalyzedFile {
    pub source: SourceFile,
    pub(crate) selected_root: Option<SmolStr>,
    pub(crate) deferred_hierarchy: bool,
    pub source_specialization: Vec<(SmolStr, crate::ScalarParameterValue)>,
    /// Physical definitions resolved while analyzing this exact source closure.
    pub disciplines: crate::disciplines::DisciplineDb,
    pub modules: HashMap<SmolStr, AnalyzedModule>,
    /// Non-fatal findings raised while analyzing this file, in source order.
    pub warnings: Vec<SemanticWarning>,
    /// The file's `connectmodule` declarations and `connectrules` blocks,
    /// validated against one another and against the discipline database.
    ///
    /// Empty for the overwhelming majority of files, which declare neither.
    /// It is built here rather than at the point of use because the checks it
    /// performs — that a `connect` statement names a declared connect module,
    /// that the module bridges one continuous and one discrete discipline,
    /// that an overriding discipline is compatible with the one it overrides —
    /// are the author's to see at compile time.
    pub connect_rules: crate::connect::ConnectRuleTable,
    /// Explicit design selection, retained for executable identity and replay.
    pub connection_configuration: Option<Box<crate::ConnectionConfiguration>>,
    /// The analysis compiled output tasks as warned no-ops; a re-analysis of
    /// the same file does the same.
    pub(crate) discard_output_tasks: bool,
    pub(crate) icarus_extensions: bool,
    pub(crate) recursive_module_limit: Option<u32>,
    pub(crate) limexp: crate::LimexpMode,
    pub(crate) terminal_charges: bool,
    pub(crate) discipline_resolution: crate::connect::ResolutionMode,
}

impl AnalyzedFile {
    /// A selected root, specialized child or configured connection keeps
    /// the semantic options in force when the original file was prepared.
    pub(crate) fn reanalysis(&self) -> super::SemanticAnalyzer {
        super::SemanticAnalyzer::new()
            .discarding_output_tasks(self.discard_output_tasks)
            .allowing_icarus_extensions(self.icarus_extensions)
            .with_recursive_module_limit(self.recursive_module_limit)
            .with_limexp(self.limexp)
    }

    pub(crate) fn terminal_charges_for(&self, module: &str) -> bool {
        self.terminal_charges || self.source.items.iter().any(|item| {
            matches!(item, crate::ast::Item::Module(declared) if declared.name == module
                && declared.attributes.iter().any(|a| a.name == "rspice_terminal_charges" && a.value.is_none()))
        })
    }
}

/// One non-fatal finding raised by semantic analysis.
///
/// An error stops compilation and travels as a [`crate::error::CompileError`].
/// A warning does not: the analyzed module is exactly what it would have been
/// without the finding, and the finding is published to the caller on the
/// runtime compile report so an editor can pin it to its line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticWarning {
    /// Stable compiler-owned diagnostic code, for example
    /// `VA-SEM-NO-EFFECT-SYSTEM-TASK`.
    pub code: &'static str,
    /// One sentence in the compiler's voice, naming the exact construct.
    pub message: String,
    /// The construct this finding is about.
    pub span: Span,
    /// Further constructs the finding names, listed after the message with
    /// the line each starts on in the author's file. Lines are resolved where
    /// the finding becomes a diagnostic, because only there is the expanded
    /// input mapped back to the files the author wrote.
    pub sites: Vec<SemanticWarningSite>,
}

/// One construct a [`SemanticWarning`] lists by name and line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticWarningSite {
    /// What the message calls the construct, such as a variable's name.
    pub name: SmolStr,
    /// Where the construct is, in the expanded compiler input.
    pub span: Span,
}

impl AnalyzedModule {
    pub(crate) fn default_for(&self, name: &str) -> Option<&SmolStr> {
        self.qualified_disciplines
            .as_deref()
            .and_then(|m| m.get(name))
            .or(self.default_discipline.as_ref())
    }
    /// Executable and canonical layouts share a dense port prefix followed
    /// by internal nodes. Only explicit constraints require storage.
    pub(crate) fn local_node_tolerances(
        &self,
    ) -> Vec<(usize, rspice_veriloga_runtime::NatureTolerances)> {
        if self.connected_tolerances.is_empty() {
            return Vec::new();
        }
        self.ports
            .iter()
            .map(|p| &p.name)
            .chain(self.internal_nodes.iter().map(|n| &n.name))
            .enumerate()
            .filter_map(|(index, name)| {
                self.connected_tolerances
                    .get(name)
                    .map(|&limits| (index, limits))
            })
            .collect()
    }
}

/// Analyzed module with resolved types
#[derive(Debug, Clone)]
pub struct AnalyzedModule {
    /// Source-located findings produced only after selecting a concrete hierarchy.
    pub elaboration_warnings: Vec<SemanticWarning>,
    /// Authored names by source span of the ddt equations realizing origin poles.
    pub(crate) coupled_laplace_sites: std::collections::BTreeMap<(u32, u32, u32), SmolStr>,
    pub(crate) physical_nodes: super::node_vectors::PhysicalNodes,
    /// Automatic connect bodies were materialized from this source's rules.
    pub hierarchical_connections: bool,
    pub name: SmolStr,
    pub default_transition: f64,
    /// The `` `default_discipline `` in effect where this module was declared
    /// (Verilog-AMS LRM 2.4 section 10.2), which is the default Annex F.2.1
    /// step 4b applies to a discrete net of this module that resolution leaves
    /// with no discipline of its own.
    ///
    /// `None` is both "no directive was written" and section 10.2's reset
    /// form, which have the same effect.
    pub default_discipline: Option<SmolStr>,
    pub(crate) qualified_disciplines: Option<Box<HashMap<SmolStr, SmolStr>>>,
    /// Number of semantic noise processes allocated in this module. Process
    /// IDs are dense from zero and are remapped per instance during hierarchy
    /// elaboration so repeated children never alias one another.
    pub noise_process_count: u32,
    /// Synthetic AC processes by identity. Every other process is noise.
    pub ac_stimuli: std::collections::BTreeMap<u32, AcQuadrature>,
    /// A child can override an unavailable file parameter. Report a failure
    /// only if this version of the module enters the executable hierarchy.
    pub(crate) noise_file_error: Option<Box<(String, Span)>>,
    /// Files captured under the same source profile as the call sites.
    pub(crate) table_resources: Option<std::sync::Arc<crate::noise_spectrum::Resources>>,
    /// The branch a noise process's contribution is written on, as
    /// `[pos, neg]` with ground spelled `0`, for each process whose
    /// contribution flow-probe lowering moved off that branch or reversed it.
    /// A noise source is named after the branch as the model writes it.
    pub noise_branches: std::collections::BTreeMap<u32, [SmolStr; 2]>,
    /// One entry per scalar terminal, in binding order: a vector port has
    /// already expanded into its lanes here.
    pub ports: Vec<AnalyzedPort>,
    /// The module header's ports as declared, each naming its lanes in
    /// [`Self::ports`].
    pub formal_ports: Vec<AnalyzedFormalPort>,
    pub parameters: Vec<AnalyzedParameter>,
    /// Typed, bounded expansion of local constants in child override expressions.
    pub(crate) parameter_locals: std::sync::Arc<super::parameter_defaults::LocalDefaults>,
    /// Parameter aliases (aliasparam): alternate instance-facing names
    /// resolving to entries of `parameters`
    pub param_aliases: Vec<AnalyzedParamAlias>,
    pub variables: Vec<AnalyzedVariable>,
    /// Sorted, duplicate-free procedural slots requiring accepted/candidate
    /// storage for initialization, event writes or retained evaluation inputs.
    /// Locals defined before every read do not require this storage.
    pub event_state_variables: Vec<usize>,
    /// Each value-returning system-function call the statements make, by the
    /// site their materialized calls name.
    pub analog_system_calls: Vec<crate::analog_tasks::AnalogSystemCall<Span>>,
    /// The variables of each module placed inside this one: by the module's
    /// path (`.stage.amp`), its declared names and this module's names for
    /// them.
    pub placed_variables: crate::canonical_ir::PlacedVariables,
    /// Sorted event-state slots holding the retained kind of each switch branch.
    /// A change from the accepted kind implies an order-zero discontinuity.
    pub switch_branch_variables: Vec<usize>,
    /// The switch branches whose current only their own equation reads, in
    /// the order their private currents were allocated.
    pub private_switches: Vec<PrivateSwitch>,
    pub branches: Vec<AnalyzedBranch>,
    pub contributions: Vec<AnalyzedContribution>,
    /// Ordered evaluation statements (assignments and runtime loops),
    /// executed before the contributions on every device evaluation
    pub statements: Vec<AnalyzedStatement>,
    /// Indices into [`Self::statements`] of the module *prologue*: the
    /// pure localparam definitions needed before each execution phase.
    ///
    /// These are the statements [`Self::body`] has no counterpart for at all.
    /// The analog block's own steps are recorded twice — once here with the
    /// enclosing guard folded in, once in `body` with the control flow intact —
    /// but a prologue statement runs *before* the `analog` keyword, so the
    /// region tree has no position to hold it. A consumer that reads only
    /// `body` therefore has no definition of a prologue variable, and a read of
    /// one falls through to Verilog-AMS zero initialisation. This list is what
    /// such a consumer evaluates first; see
    /// [`crate::canonical_ir::HirModel::prologue_statements`].
    ///
    /// Recorded rather than inferred, for the same reason
    /// [`AnalyzedAssignment::site`] is: the analyzer is the only level that
    /// knows which phase emitted a statement. It is a prefix of `statements` as
    /// one module is analyzed, and stops being one as soon as hierarchy
    /// elaboration appends an instance's statements after the parent's, which
    /// is why it is a list of indices and not a count.
    pub prologue_statements: Vec<usize>,
    /// The same analog block with its control flow intact.
    ///
    /// [`Self::statements`] is the historical form: conditionals dissolved into
    /// `guard ? value : previous` so the list is flat. That representation
    /// cannot be recovered from, which is what the backend rebuild
    /// (`design/VERILOGA_BACKEND_PLAN.md`) is about, so the analyzer now also
    /// records the shape it saw.
    ///
    /// Both are produced by one walk and describe the same module. The flat
    /// list is what every current consumer reads and is unchanged; this is what
    /// the CFG level consumes. The flat list goes away with the last of those
    /// consumers.
    pub body: Vec<AnalyzedRegion>,
    /// How many [`AnalogSiteId`]s this module has minted.
    ///
    /// Every id in the module is below it, which is what lets hierarchy
    /// elaboration rebase a child's sites onto the flattened parent the same
    /// way it rebases variable indices.
    pub analog_site_count: u32,
    pub internal_nodes: Vec<AnalyzedInternalNode>,
    /// Per-net minima, including the contributions of flattened child ports.
    pub(crate) connected_tolerances: HashMap<SmolStr, rspice_veriloga_runtime::NatureTolerances>,
    /// Names of nets declared `ground` (they map to the global reference)
    pub ground_nodes: Vec<SmolStr>,
    /// SPICE leaves of the elaborated hierarchy, one per occurrence; see
    /// [`crate::canonical_ir::HirModel::external_leaves`].
    pub external_leaves: Vec<crate::canonical_ir::HirExternalLeaf>,
    /// Discrete ports the elaborated hierarchy links on circuit nodes; see
    /// [`crate::canonical_ir::HirModel::hoisted_ports`].
    pub hoisted_ports: Vec<crate::canonical_ir::HirHoistedPort>,
    /// Local nets bound to deck nodes in `analog initial`, each the hidden
    /// terminal that trails [`Self::ports`]; see
    /// [`crate::canonical_ir::HirNodeAlias`].
    pub node_aliases: Vec<crate::canonical_ir::HirNodeAlias>,
    /// Array variables: name -> contiguous element storage layout
    pub arrays: HashMap<SmolStr, AnalyzedArray>,
    pub symbol_table: SymbolTable,
    /// Resolved discrete-domain (IEEE 1364) content.
    ///
    /// Empty for every continuous-domain model. When it is not, the module has
    /// passed parse and semantic analysis and is refused at every executable
    /// backend boundary, by name — see
    /// [`crate::semantic::AnalyzedDigital::first_construct`].
    pub digital: AnalyzedDigital,
    /// Numeric discrete inputs: (value slot, validity slot), both transactional.
    pub discrete_inputs: Vec<(usize, usize)>,
    /// Every analog read of a discrete signal: the signal and where the read
    /// is written, in source order, for a refusal of a read that found `x` or
    /// `z` to name the line.
    pub discrete_reads: Vec<(SmolStr, Span)>,
    /// Source signal of relocated numeric storage; root slots default to their name.
    pub discrete_bindings: HashMap<usize, SmolStr>,
    /// Explicit packed selection behind a numeric input; whole-value inputs omit it.
    pub discrete_selections: Vec<AnalyzedDiscreteSelection>,
    /// Digital events analog event controls wait on (`@(posedge d)` or
    /// `@(d)` on a discrete signal). Each value slot is also a discrete input,
    /// bound to the event's signal through [`Self::discrete_bindings`].
    pub discrete_edges: Vec<AnalyzedDiscreteEdge>,
    /// Analog-owned numeric output ports: (analog variable slot, discrete
    /// signal). The variable is the port's one driver; the mixed host
    /// publishes its value into the signal in the coupled trial that set it.
    pub analog_drivers: Vec<(usize, SmolStr)>,
    /// Discrete input value slots read inside analog event bodies, which see
    /// the value the coupled trial's digital activity settled; every other
    /// discrete input reads its left limit during a transient trial.
    pub discrete_event_reads: Vec<usize>,
    /// (event-read slot, triggering digital flag slots). Independent analog
    /// controls read the settled bank and have no entry here.
    pub discrete_event_captures: Vec<(usize, Vec<usize>)>,
}

/// One digital event an analog event control waits on: an edge, or a change
/// of the signal's value.
#[derive(Debug, Clone)]
pub struct AnalyzedDiscreteEdge {
    /// The integer flag the mixed host raises for the trial that saw the event.
    pub value: usize,
    pub signal: SmolStr,
    pub edge: crate::canonical_ir::digital::AnalogDigitalEvent,
}

#[derive(Debug, Clone)]
pub struct AnalyzedDiscreteSelection {
    /// Chunk contains value bits and a known-bit mask instead of a numeric group.
    pub encoded: bool,
    /// Sample the unsigned ceiling logarithm of the whole signal.
    pub clog2: bool,
    pub value: usize,
    pub signal: SmolStr,
    /// Least-significant selected position in digital storage (may be outside it).
    pub lsb: i64,
    pub width: u32,
}

/// Identity of one analog-block site that *both* lowerings of the module
/// describe.
///
/// The analyzer emits every guarded step twice: once into [`AnalyzedModule::body`]
/// as the author wrote it, and once into [`AnalyzedModule::statements`] /
/// [`AnalyzedModule::contributions`] with the enclosing guard folded in. The two
/// copies are literally clones of one expression at the moment the guard is
/// applied, so the analyzer is the only level that can state their
/// correspondence without reconstructing it — and it states it by stamping one
/// id on both copies as they are built.
///
/// Canonical lowering turns that into
/// [`crate::canonical_ir::HirExecutedCorrespondence`], which is what lets a
/// CFG-sourced backend name the state record an operator owns: the CFG carries
/// body-copy expression ids, and the runtime's state arrays are numbered in the
/// executed copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AnalogSiteId(pub u32);

impl std::fmt::Display for AnalogSiteId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "AnalogSiteId({})", self.0)
    }
}

/// How the executed copy of a site wraps the copy the author wrote.
///
/// The analyzer applies exactly one of these shapes when it folds a guard, so
/// naming the shape is enough for canonical lowering to walk from the executed
/// root back down to the expression the structured body holds. Recording it is
/// not an optimisation over inspecting the lowered tree: an *unguarded* `a ? b
/// : c` assignment and a *guarded* one are the same shape, and only the
/// analyzer knows which it built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalogSiteGuard {
    /// No guard was active: the executed copy is the authored expression.
    None,
    /// `guard ? authored : fallback` — the authored copy is the then-arm.
    Select,
    /// `guard && authored` — the authored copy is the right operand.
    Conjunction,
}

/// One step of the analog block, with control flow intact.
///
/// The expressions here are *unguarded*: an assignment inside an `if` carries
/// what the source wrote, not `cond ? written : previous`. Reconstructing
/// "previous" is precisely the bounded-search problem this representation
/// exists to delete, and it is only recoverable while the walk still knows
/// which branch it is in.
#[derive(Debug, Clone)]
pub enum AnalyzedRegion {
    Assignment(AnalyzedAssignment),
    Contribution(AnalyzedContribution),
    Conditional {
        condition: Expression,
        /// The site of the `__guardN` snapshot assignment holding this
        /// condition's executed copy, when one was materialised.
        ///
        /// `None` when [`super::SemanticAnalyzer::snapshot_guard`] passed the
        /// condition through — which it does exactly for an identifier or a
        /// numeric literal, neither of which can own a state record. So an
        /// unpaired condition is not a hole in the correspondence: it is a leaf.
        condition_site: Option<AnalogSiteId>,
        then_body: Vec<AnalyzedRegion>,
        else_body: Vec<AnalyzedRegion>,
        span: Span,
    },
    /// Loop whose trip count is not known until run time.
    ///
    /// Compile-time-bounded loops are unrolled before they reach here, as they
    /// are for the flat list.
    Loop {
        condition: Expression,
        /// The flat [`AnalyzedLoop`] this region was recorded beside.
        site: AnalogSiteId,
        body: Vec<AnalyzedRegion>,
        span: Span,
    },
    Task(crate::analog_tasks::AnalogTaskCall<Expression, Span>),
    /// A pre-simulation region, kept separate from Newton evaluation.
    Initialization {
        phase: AnalogEvaluationPhase,
        body: Vec<AnalyzedRegion>,
        span: Span,
    },
}

/// An analyzed array variable: elements occupy contiguous slots in the
/// variable storage starting at `base`
#[derive(Debug, Clone)]
pub struct AnalyzedArray {
    /// Source axes, including one-dimensional direction, for array values.
    pub declared_dimensions: Vec<(i64, i64)>,
    /// Authored multidimensional axes; empty for an existing one-dimensional layout.
    pub dimensions: Vec<(i64, i64)>,
    /// First element's index in the variables list
    pub base: usize,
    /// Declared lower bound (`x[lo:hi]` indexes from `lo`)
    pub lower: i64,
    /// Number of elements
    pub len: usize,
}

/// An ordered evaluation step of the analog block
#[derive(Debug, Clone)]
pub enum AnalyzedStatement {
    /// Variable assignment
    Assignment(AnalyzedAssignment),
    /// Loop whose bounds are only known at runtime (e.g. parameter
    /// dependent). The condition is re-evaluated before every iteration.
    Loop(AnalyzedLoop),
    Task(crate::analog_tasks::AnalogTaskCall<Expression, Span>),
    Initialization {
        phase: AnalogEvaluationPhase,
        site: AnalogSiteId,
        body: Vec<AnalyzedStatement>,
        span: Span,
    },
}

/// Runtime-bounded loop over assignment statements
#[derive(Debug, Clone)]
pub struct AnalyzedLoop {
    /// Loop continues while this evaluates nonzero (any enclosing guard
    /// is folded in, so a guarded loop runs zero iterations when inactive)
    pub condition: Expression,
    /// Identity shared with the [`AnalyzedRegion::Loop`] recorded for the same
    /// source loop, and the shape by which `condition` wraps that region's.
    pub site: AnalogSiteId,
    pub condition_guard: AnalogSiteGuard,
    /// Loop body (assignments and nested loops)
    pub body: Vec<AnalyzedStatement>,
    /// Source span
    pub span: Span,
}

/// Analyzed port
#[derive(Debug, Clone)]
pub struct AnalyzedPort {
    pub name: SmolStr,
    pub direction: PortDirection,
    pub discipline: SmolStr,
    pub nature_potential: Option<SmolStr>,
    pub nature_flow: Option<SmolStr>,
    /// The net the converter on this port takes its supply from, as its
    /// `supplySensitivity` attribute names it.
    pub supply_sensitivity: Option<SmolStr>,
    /// The net its `groundSensitivity` attribute names.
    pub ground_sensitivity: Option<SmolStr>,
    /// Declared `input` and driven inside its own module, so IEEE 1364-2005
    /// section 12.3.8 coerced it to `inout`; `direction` says `Inout`. A
    /// boundary that would convert it refuses it by this flag.
    pub coerced_from_input: bool,
    /// Declared an `output` net that a continuous assignment inside its
    /// module reads and nothing inside drives. IEEE 1364-2005 section 12.3.8
    /// lets such a port be coerced to `inout`, and Icarus Verilog does where
    /// it connects a net: a connection of another width joins the low bits
    /// both have rather than taking a copy of the port.
    pub floating_output: bool,
}

/// One port of the module header, before vector expansion.
///
/// `inout [7:0] d` is one formal port whose lanes are `d[7]` through `d[0]`
/// in [`AnalyzedModule::ports`]. Every lane carries the port's direction and
/// discipline, so those are read from the lanes rather than repeated here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedFormalPort {
    pub name: SmolStr,
    /// Domain of the port's discipline.
    pub domain: crate::disciplines::Domain,
    /// Declared `[msb:lsb]`, exactly as written; `None` for a scalar.
    pub bounds: Option<super::VectorBounds>,
    /// Indices into [`AnalyzedModule::ports`], most significant first. A
    /// discrete vector is one lane: its bits travel as one digital signal.
    pub lanes: Vec<usize>,
}

/// Analyzed parameter
#[derive(Debug, Clone)]
pub struct AnalyzedParameter {
    pub instance_string: Option<Box<crate::types::InstanceString>>,
    /// Supplied in the elaborated source; retained for exact parameters.
    pub is_given: bool,
    pub name: SmolStr,
    /// Whether this parameter belongs to the selected module's public ABI.
    /// Parameters of flattened child instances remain runtime slots so their
    /// defaults and ranges retain exact semantics, but are not externally
    /// settable or reported as top-level model parameters.
    pub is_public: bool,
    /// Whether the source declares shared model-card or per-device storage.
    pub scope: ParameterScope,
    /// Xyce/CMC dual-scope convention: an instance parameter may take a
    /// model-card fallback while retaining independent instance-given state.
    pub also_model: bool,
    pub param_type: ParamType,
    pub value_type: ValueType,
    pub elaboration_value: Option<f64>,
    pub elaboration_given: Option<bool>,
    pub packed_bounds: Option<super::VectorBounds>,
    /// Ordered declaration dimensions. Bounds remain symbolic because an
    /// instance may override an earlier scalar parameter that shapes this
    /// array. No compile-time flat storage base is implied here.
    pub dimensions: Vec<AnalyzedParameterDimension>,
    /// Constant default value, when the default expression folds to a constant
    pub default: Option<f64>,
    /// Full default expression (may reference previously declared parameters)
    pub default_expr: Option<Expression>,
    pub range: Option<TypedParameterRange>,
    /// The `units` (or `unit`) attribute on the declaration.
    pub units: Option<SmolStr>,
    /// The `desc` (or `info`) attribute on the declaration.
    pub description: Option<SmolStr>,
}

/// One parameter-array declaration dimension, preserving the source's left to
/// right bound order exactly (including descending ranges).
#[derive(Debug, Clone)]
pub struct AnalyzedParameterDimension {
    pub left: Expression,
    pub right: Expression,
    pub span: Span,
}

/// Storage and preprocessing scope requested by a Verilog-A parameter.
///
/// CMC compact models mark geometry and per-device switches with
/// `(* type="instance" *)`. Unmarked parameters are model-card parameters,
/// matching the convention used by the published CMC model corpus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParameterScope {
    #[default]
    Model,
    Instance,
}

impl ParameterScope {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Instance => "instance",
        }
    }
}

/// Analyzed parameter alias (aliasparam): an alternate instance-facing
/// name for an existing parameter. Setting the alias on an instance
/// writes the target; the alias itself is not a parameter and the module
/// body may not reference it.
#[derive(Debug, Clone)]
pub struct AnalyzedParamAlias {
    /// Alias name
    pub alias: SmolStr,
    /// Index of the target in the parameters list
    pub target: usize,
}

/// Analyzed variable
#[derive(Debug, Clone)]
pub struct AnalyzedVariable {
    pub name: SmolStr,
    pub var_type: VarType,
    pub value_type: ValueType,
    pub is_state: bool,
    /// A procedural entry read can precede the current evaluation's writes.
    pub retains_input: bool,
    /// Written by an analog event body or the discrete-domain scheduler.
    /// Distinct from declaration/analog initialization and ordinary retention.
    pub is_event_controlled: bool,
    /// What the module reports this variable as at an operating point, when
    /// its declaration describes it as an output.
    pub output: Option<crate::canonical_ir::HirOutputVariable>,
}

/// Analyzed internal node (not connected to external ports)
#[derive(Debug, Clone)]
pub struct AnalyzedInternalNode {
    /// Explicit tolerance of a coupled Laplace dynamic output.
    pub laplace_abstol: Option<f64>,
    /// Private mathematical state; electrical shunts must not alter its equation.
    pub is_state: bool,
    pub name: SmolStr,
    pub discipline: SmolStr,
    pub index: usize, // Index within internal nodes array
}

/// A switch branch whose current no expression reads.
///
/// Its private current `state` is an unknown only in potential mode, where
/// it carries the current that holds `pos` and `neg` apart by the written
/// potential. In flow mode the branch injects its retained current directly
/// and `state`'s equation reads nothing else, so a host that knows the mode
/// before it builds the matrix may drop `state`. When every potential write
/// is zero (`shorts`), the potential arm is a short, and the host may merge
/// the two nodes instead: the current's injections cancel on the merged node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateSwitch {
    /// The event-state slot holding the branch's source kind.
    pub kind: usize,
    pub state: SmolStr,
    pub pos: SmolStr,
    pub neg: SmolStr,
    /// Every potential the source writes on the branch is the literal zero.
    pub shorts: bool,
}

/// Analyzed branch
#[derive(Debug, Clone)]
pub struct AnalyzedBranch {
    pub name: SmolStr,
    pub pos_node: SmolStr,
    pub neg_node: SmolStr,
    pub discipline: SmolStr,
}

/// Analyzed contribution
#[derive(Debug, Clone)]
pub struct AnalyzedContribution {
    pub branch: SmolStr,
    pub declared_branch: Option<SmolStr>,
    pub is_current: bool,
    /// Indirect (implicit-equation) contribution: `expression` holds the
    /// constraint residual `lhs - rhs` that the unknown source drives to
    /// zero
    pub indirect: bool,
    /// Absolute tolerance of an indirect equation's left-hand quantity.
    /// Kept separate from its residual so parameter overrides survive lowering.
    pub equation_abstol: Option<Expression>,
    pub expression: Expression,
    /// Identity shared with the [`AnalyzedRegion::Contribution`] recorded for
    /// the same `<+`, and the shape by which this copy's `expression` wraps
    /// that region's.
    pub site: AnalogSiteId,
    pub expression_guard: AnalogSiteGuard,
    pub expr_type: ValueType,
    pub span: Span,
    /// The statements this contribution sums, in source order, when it is
    /// the one equation of several current contributions to its branch (see
    /// `semantic::branch_equations`); empty for a contribution that
    /// is one statement. `expression` is then their sum, and each member
    /// keeps the site, guard and span of the statement it was, so a lowering
    /// that reads values where they were written reads each member there.
    pub members: Vec<AnalyzedContribution>,
}

impl AnalyzedContribution {
    /// The statements this contribution is made of: its members, or itself.
    pub fn statements(&self) -> &[AnalyzedContribution] {
        if self.members.is_empty() {
            std::slice::from_ref(self)
        } else {
            &self.members
        }
    }
}

/// Analyzed variable assignment
#[derive(Debug, Clone)]
pub struct AnalyzedAssignment {
    pub occurrence_source: Option<crate::analog_occurrences::AnalogOccurrenceSource>,
    /// Variable name being assigned
    pub target: SmolStr,
    /// Index of variable in variables list (for array targets: the base
    /// element)
    pub var_index: usize,
    /// Runtime element index for array targets whose index does not fold
    /// at compile time (relative to the array's declared lower bound
    /// after evaluation)
    pub index: Option<Expression>,
    /// The expression being assigned
    pub expression: Expression,
    /// Identity shared with the [`AnalyzedRegion::Assignment`] recorded for the
    /// same source assignment, and the shape by which this copy's `expression`
    /// wraps that region's.
    ///
    /// A statement with no region counterpart — a `__guard` snapshot, a
    /// synthesized `repeat` counter — still carries a site, because it is the
    /// executed half of a pair whose other half may be a region *condition*
    /// rather than a region assignment.
    pub site: AnalogSiteId,
    pub expression_guard: AnalogSiteGuard,
    /// Type of the expression
    pub expr_type: ValueType,
    /// Source span
    pub span: Span,
    /// Name of the snapshotted, unfiltered `initial_step` guard enclosing
    /// this assignment. This provenance lets canonical lowering remove only
    /// that guard when a single-assignment initialization is proven static.
    pub unfiltered_initial_step_guard: Option<SmolStr>,
}
