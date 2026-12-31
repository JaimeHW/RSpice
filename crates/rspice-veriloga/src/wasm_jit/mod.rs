//! Standard-WebAssembly code generation for the browser Verilog-A JIT.
//!
//! A browser does not expose native executable-memory publication. RSpice
//! therefore emits a secondary, ordinary WebAssembly module and asks the
//! browser engine to validate and compile it inside the simulation worker.
//! This module owns deterministic encoding and an independent structural and
//! semantic verifier. Browser-specific compilation and instance registries
//! deliberately live outside this crate.

mod abi;
mod codegen;
#[cfg(target_arch = "wasm32")]
mod dispatch;
#[cfg(any(target_arch = "wasm32", test))]
mod executable;
mod locals;
#[cfg(any(target_arch = "wasm32", test))]
mod observation;
#[cfg(any(target_arch = "wasm32", test))]
mod run_models;
#[cfg(any(target_arch = "wasm32", test))]
mod runtime;

pub use abi::{
    WASM_JIT_EVAL_FRAME_BYTES, WASM_JIT_FRAME_MAGIC, WASM_JIT_MAX_EVAL_FRAME_BYTES,
    WASM_JIT_MAX_SLICE_OPERANDS, WASM_JIT_SLICE_OPERANDS_OFFSET, WASM_JIT_STATUS_ABI_MISMATCH,
    WASM_JIT_STATUS_OK, WASM_JIT_STATUS_RUNTIME_ERROR, WASM_JIT_STATUS_SPICE_WIDE,
    WASM_JIT_STATUS_UNKNOWN_KERNEL,
};
#[cfg(target_arch = "wasm32")]
pub(crate) use abi::{WasmJitDispatchFrame, WasmJitEvalFrame};
#[cfg(target_arch = "wasm32")]
pub(crate) use dispatch::dispatch_model_entry;
#[cfg(target_arch = "wasm32")]
pub use dispatch::install_browser_dispatcher;
#[cfg(target_arch = "wasm32")]
pub use dispatch::install_browser_kernel_installer;
#[cfg(target_arch = "wasm32")]
pub(crate) use dispatch::{
    dispatch_kernel_entry, fail_kernel_call, install_kernel_module, kernel_installer_present,
};
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) use executable::{WasmJitExecutable, WasmJitExecutableEntry};
#[cfg(target_arch = "wasm32")]
pub(crate) use observation::WasmJitObservation;
#[cfg(target_arch = "wasm32")]
pub(crate) use run_models::admit as admit_browser_model;
#[cfg(target_arch = "wasm32")]
pub(crate) use run_models::collecting as collecting_browser_models;
#[cfg(target_arch = "wasm32")]
pub use run_models::{collect_browser_models, with_browser_run_models};
#[cfg(target_arch = "wasm32")]
pub use runtime::{
    WasmJitRuntimeSession, eval_op_slice_v1, eval_op_v1, math1_v1, math2_v1, with_runtime_session,
};

use std::borrow::Cow;

use crate::canonical_ir::CanonicalIrArtifact;
use crate::codegen::CompiledModel;
use crate::jit::assignment::NativeAssignment;
use crate::jit::model_plan::{NativeAssignmentCoverage, NativeModelPlan, NativeNoiseMetadataPlan};
use crate::jit::plan_program::PlanProgramRef;
use thiserror::Error;
use wasm_encoder::{
    CodeSection, CustomSection, ExportKind, ExportSection, Function, FunctionSection,
    ImportSection, Instruction, MemoryType, Module, TypeSection, ValType,
};
use wasmparser::{Encoding, ExternalKind, Imports, Operator, Parser, Payload, TypeRef, Validator};

/// Version of the linear-memory and helper-function contract understood by
/// emitted modules and the browser worker.
/// Version 13 adds simulation-parameter helper opcodes 470 and 471.
/// Version 14 adds bounded range-protected sum-products quotient helpers.
/// Version 15 adds site-aware integral derivative helpers 480 and 481, and
/// the site-aware time-derivative helper 482 that replaced the retired ddt
/// companion Jacobian.
/// Version 16 adds immutable procedural evaluation inputs to the frame header.
/// Version 17 adds storage-independent checked array-index helper opcode 3.
/// Version 18 adds exact mixed input/timing transport-delay actions.
/// Version 19 adds a table derivative payload action.
/// Version 20 adds selected discrete-value validity helper opcode 341.
/// Version 21 adds second and third spline derivative helpers 403 and 404.
/// Version 22 adds multidimensional table slice helper 405.
/// Version 23 adds the SPICE expression functions: opcodes from
/// [`codegen::SPICE_OPCODE_BASE`] on the unary, binary and slice imports.
/// Version 24 adds framed periodic derivative slice helper opcode 485.
/// Version 25 lets helper 485 carry an `idtmod` derivative.
/// Version 26 adds unary helper opcodes 119 and 120 for expm1 and ln1p.
/// Version 27 adds binary helpers 204 for the real remainder quotient and
/// 205 for the scaled exponential tail.
/// Version 28 adds product and comparison helpers 252 and 253, and
/// distinguishes derivative results from primal readbacks in helper 340.
pub const WASM_JIT_ABI_VERSION: u32 = 28;

/// Version of the deterministic encoder. It participates in cache identity
/// independently of the ABI because code layout may change without changing
/// runtime frames.
///
/// 7 to 8 at the CFG plan flip. It had held at 7 through the whole block-model
/// lane because a postfix plan emitted a byte-identical module either way, so
/// nothing a browser had cached was stale. A CFG plan does not: the same module
/// now emits from block programs and one assignment prelude, so a worker
/// holding a 7 would answer with code this crate no longer produces.
///
/// 8 to 9 when the noise magnitudes joined that prelude. An 8 emitted every
/// `noise_psd` and `noise_exponents` entry as the shipped postfix program; a 9
/// emits each as a block program, and for all but a guarded site value that
/// block program is one load of a prelude slot an 8's module never published.
/// The functions have the same names and signatures, so nothing but the version
/// tells the two apart.
///
/// 9 to 10 when the CFG plan's assignment pass stopped being rooted on what the
/// *postfix* plan's entries read. A 9 emitted an assignment kernel keeping every
/// slot those entries used to load; a 10 emits one keeping what this plan reads
/// — the static conditions, the event-state leaves and the observable set — and
/// on `hisimhv_n5_va` that is eleven megabytes of machine code fewer on the
/// native side. Same exports, same frame, fewer assignments inside the kernel,
/// so again nothing but the version tells a stale worker's module from a
/// current one.
/// 10 to 11 when a block program's back edge started counting its trips. A 10
/// emits a `loop` a Verilog-A `while` can spin in forever; an 11 emits the same
/// `loop` with a counter, and returns [`WASM_JIT_STATUS_RUNTIME_ERROR`] on the
/// hundred-thousandth trip rather than hanging the worker. Same exports, same
/// frame, one more local per loop, so again nothing but the version tells a
/// stale worker's module from a current one.
///
/// 11 to 12 when the assignment kernel stopped publishing the externally
/// observable set. An 11 emits a kernel that computes every declared variable
/// as well as what the plan reads; a 12 emits one holding what the plan reads
/// and the two simulator-control tasks, which for most modules is nothing at
/// all. An 11 already knew how to omit `rspice_wasm_jit_assign` — the mechanism
/// landed there and no module reached it — so this is the version where the
/// export actually starts going missing, and a worker holding an 11 would both
/// compute variables a 12 does not and call an export a 12 no longer emits.
/// 12 to 13 separates physical-analysis global-event filters from
/// phase-sensitive analysis queries. Old modules must be rebuilt even though
/// their frame layout and helper signatures remain compatible.
/// 13 to 14 supplies zero-initialized analog locals on loop/conditional entry
/// edges before SSA merges, including paths with no explicit assignment.
/// 14 to 15 holds coefficients outside ddt during reactive differentiation;
/// old modules contain the spurious q * dk/dx term and must be rebuilt.
/// 15 to 16 preserves higher-order ddx and descending shadow update order.
/// 18 to 19 inserts integer parameter default conversions before their use in
/// dependent defaults and generated expressions.
/// 19 to 20 preserves signed integer arithmetic and its checked helper calls.
/// 20 to 21 preserves ddx primal validation through symbolic differentiation.
/// 21 to 22 preserves signed zero in primal arithmetic and derivative factors.
/// 22 to 23 requires sign proofs before specializing fractional powers.
/// 23 to 24 selects extrema tangents without inactive singular arithmetic.
/// 24 to 25 implements scalar hypot/atan2 AD and scales their derivative rules.
/// 25 to 26 preserves Hypot bytecode and stabilizes legacy math derivatives.
/// 26 to 27 avoids raw squares/cubes in legacy quotient derivatives.
/// 27 to 28 preserves finite legacy hypot curvature at extreme input gains.
/// 28 to 29 evaluates simulator queries and their selected fallbacks at runtime.
/// 29 to 30 protects quotient numerators against intermediate range loss in scalar and packed AD.
/// 30 to 31 publishes limiter affine residual correction entries.
/// 31 to 32 resolves flow probes through simultaneous current equations.
/// 32 to 33 preserves instance branch ownership and nested port-flow equations.
/// 33 to 34 retains distinct potential branches and consistent source directions.
/// Version 35 resolves declared grounds before allocating solver nodes.
/// Version 36 uses one canonical unknown per physical potential branch.
/// Version 37 preserves ordered source retention on switch branches.
/// Version 38 lowers circular integrators through the canonical CFG plan.
/// Version 39 preserves initial-condition and modulus derivatives of integrals.
/// Version 40 retains the initialization rule of each DDT derivative site.
/// Version 41 retires the ddt companion Jacobian opcode 441 from the emitted set.
/// Version 42 stages ddx self-updates before publishing their values and shadows.
/// Version 43 reuses scheduled state operators in conditional derivative cones.
/// Version 44 shares exact operand-only math calls in executable SSA.
/// 44 to 45 preserves derivative demand at each assignment: later value-only
/// writes no longer publish every shadow allocated for an earlier definition.
/// Version 46 emits bounded reads of immutable procedural evaluation inputs.
/// Version 47 lowers retained procedural entries separately from current assignments.
/// Version 48 publishes canonical source candidates and checks SSA array indices.
/// Version 49 separates branch-kind state from eager event observation roots.
/// Version 50 publishes switch-branch candidates from the canonical prelude.
/// Version 51 evaluates event-owned readbacks in the canonical source body.
/// Version 52 captures task arguments and ordered calls in the canonical prelude.
/// Version 53 gates task-only inlined computations before argument conversion.
/// Version 54 consumes guarded parameter-bounded derivative expansion (HIR 63).
/// Version 55 differentiates higher-order canonical postfix expressions with shared AD.
/// Version 56 reuses delay history for higher input derivatives with fixed timing.
/// Version 57 emits mixed input/timing transport-delay actions.
/// Version 58 lowers higher derivatives through a table's active affine segment.
/// Version 59 retains table interpolation across the finite binary64 range.
/// Version 60 preserves table derivative payloads through slope division.
/// Version 61 shares a value entry's locals across disjoint live ranges and
/// spills to mutable globals past the engines' locals limit.
/// Version 62 drops the loop trip counters: a loop runs until its condition
/// clears, and one that never does ends on Stop, which terminates the worker.
/// Version 63 exported a routed model's lane charges as an entry of their own.
/// Version 64 drops it: a routed model's contributions integrate their own
/// charges in its value and Jacobian entries.
/// Version 65 emits one equation per branch: the current contributions to one
/// branch under one activation sum into one.
/// Version 66 reads `$vt`'s k/q from the frame, which carries it in place of
/// a precomputed thermal voltage.
/// Version 67 adds the noise replay kernel, an entry per injection gain and
/// the grouped-noise metadata entry.
/// Version 68 emits table partials in outer-to-inner axis order.
/// Version 69 rebuilds kernels after corrections to analog control flow,
/// user functions and derivatives. The frame ABI is unchanged.
/// Version 70 rebuilds AC and noise entries with typed source routing.
/// Version 71 reevaluates split loop guards and carries derivative activity
/// through nested selections and checked indexed assignments.
/// Version 72 rebuilds constants and math imports for the portable binary64
/// kernels. The calling convention and frame layout are unchanged.
/// Version 73 lowers each carried operator derivative through slice helper
/// 485 with the column a periodic frame records it under.
/// Version 74 does the same on the CFG route, and records any carried
/// derivative left without its column.
/// Version 75 lowers an `idtmod` derivative through helper 485 too.
/// Version 76 compiles what configuring an instance runs: the parameter
/// constraints, the equation tolerances, the operators' constant operands,
/// the declaration initializers and `analog initial`.
/// Version 77 passes the column of every `ddt` derivative, so that an
/// instance records the charge its balance was solved with.
/// Version 78 compiles the grouped-noise metadata of a module whose noise
/// reads a filter or an event-controlled variable.
/// Version 79 computes what the derivatives of a CFG entry share once.
/// Version 80 passes an operator's derivative inside a noise gain the noise
/// process it is along.
/// Version 81 emits accurate expm1, ln1p and scaled derivative operations.
/// Version 82 follows the updated voltage, AD and fused output plans.
/// Version 83 emits revised derivative programs and reuses proven frame
/// lengths within a straight-line block.
/// Version 84 separates authored rates from compact terminal histories.
/// Version 85 uses pre-write guard values, corrected bounded exponential
/// derivatives and tag-aware digital comparisons.
/// Version 86 rebuilds array snapshots, guarded derivatives and angle quotients.
/// Version 87 rebuilds directional, guarded and scaled derivatives.
/// Version 88 reuses normalized Boolean operands in the shared CFG lowering.
/// Version 89 rebuilds guarded mixed partials and differential readbacks.
/// Version 90 retains weak slopes between opposing uses of one value.
/// Version 91 retains local parameter order and per-call initialization.
/// Version 92 rebuilds filter coefficient vectors and their indexed reads.
/// Version 93 separates derivative readbacks, comparisons and tangent products.
/// Version 94 preserves fixed integration guards across control flow.
/// Version 95 keeps shared bytecode values in the noise replay and gain entries.
/// Version 96 shares derivative values across dominated uses and skips
/// inactive scale tests in power derivatives.
/// Version 97 reuses repeated references to a physical analog operator
/// within one derivative program.
/// Version 98 reuses the derivatives of shared operands in nested ddx.
/// Version 99 follows mixed ddx directions and noise through assignments.
/// Version 100 keeps helper results on the operand stack and folds
/// redundant copies after local allocation.
/// Version 101 shares positive zero and discards unused local writes.
pub const WASM_JIT_EMITTER_VERSION: u32 = 101;

/// The largest module the browsers compile: the WebAssembly JavaScript API's
/// implementation limit (<https://webassembly.github.io/spec/js-api/#limits>),
/// which V8, SpiderMonkey and JavaScriptCore enforce. A larger module could not
/// run, so the compiler refuses it here rather than in the worker.
pub const WASM_JIT_MAX_MODULE_BYTES: usize = 1024 * 1024 * 1024;

/// Maximum allowed size of the architecture probe. A larger probe indicates
/// accidental dependency/code inclusion and fails before reaching a browser.
pub const WASM_JIT_PROBE_SIZE_BUDGET_BYTES: usize = 4 * 1024;

/// Import namespace reserved for the secondary module's capability surface.
pub const WASM_JIT_IMPORT_MODULE: &str = "rspice_jit";

/// The only memory capability accepted by the architecture probe.
pub const WASM_JIT_MEMORY_IMPORT: &str = "memory";

/// Both analog and digital frames use the worker's single imported linear memory.
pub(crate) const fn frame_mem(offset: u64, align: u32) -> wasm_encoder::MemArg {
    wasm_encoder::MemArg {
        offset,
        align,
        target: wasm_encoder::MemArgTarget::Memory(0),
        ordering: None,
    }
}

/// Probe entrypoint installed in the browser worker.
pub const WASM_JIT_PROBE_EXPORT: &str = "rspice_wasm_jit_probe";

pub(crate) const WASM_JIT_CONTRACT_SECTION: &str = "rspice.wasm-jit.contract";
const WASM_JIT_PROBE_OUTPUT_OFFSET: u64 = 8;

/// A verified deterministic module ready for browser compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmJitArtifact {
    bytes: Vec<u8>,
    digest: String,
    abi_version: u32,
    emitter_version: u32,
}

/// Deterministic evidence that a model passed the same canonical planning
/// pipeline consumed by the native JITs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmJitPlanSummary {
    cache_key: String,
    entry_programs: usize,
    assignment_programs: usize,
    operations: usize,
    maximum_stack_depth: usize,
    emitted_value_module_bytes: usize,
}

/// Assignment phase containing a generated scalar entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WasmJitAssignmentPhase {
    Assignment,
    PostAssignment,
    /// The declaration initializers, run before `analog initial`.
    Declarations,
    /// `analog initial`.
    Initialization,
    /// The noise replay a noise analysis runs before the injection gains.
    NoiseReplay,
}

/// Meaning of a scalar program within one recursive assignment node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WasmJitAssignmentExpression {
    DirectValue,
    IndexedIndex,
    IndexedValue,
    LoopCondition,
    TaskGuard,
    TaskArgument,
}

/// Stable semantic role of one exported scalar entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmJitValueRole {
    /// The CFG route's assignment pass: one entry that publishes every value
    /// entry's output into a prelude slot, run once between the assignment
    /// kernel and the first stamp. At most one per module, and none at all for
    /// the postfix plans production compiles.
    Prelude,
    Assignment {
        phase: WasmJitAssignmentPhase,
        /// Recursive source-order assignment indexes from the phase root.
        path: Vec<u32>,
        expression: WasmJitAssignmentExpression,
    },
    ParameterDefault {
        parameter_index: u32,
    },
    StaticCondition {
        stamp_index: u32,
    },
    StampValue {
        stamp_index: u32,
    },
    LimiterCorrection {
        stamp_index: u32,
    },
    Jacobian {
        stamp_index: u32,
        entry_index: u32,
    },
    ReactiveJacobian {
        stamp_index: u32,
        entry_index: u32,
    },
    NoisePowerSpectralDensity {
        noise_index: u32,
    },
    NoiseExponent {
        noise_index: u32,
    },
    /// One injection's gain, read after the noise replay.
    NoiseGain {
        noise_index: u32,
        injection_index: u32,
    },
    /// The grouped-noise metadata, which publishes its outputs into the
    /// variables past the module's own.
    NoiseMetadata,
    /// One program bounding a parameter: its computed lower and upper
    /// bounds, its computed exclusions, then each interval's endpoints.
    ParameterConstraint {
        parameter_index: u32,
        constraint_index: u32,
    },
    /// The absolute tolerance of an indirect equation.
    EquationAbstol {
        source_index: u32,
    },
    /// An analog operator's operand that reads only constants and parameters.
    OperatorOperand {
        operand_index: u32,
    },
}

/// The grouped-noise metadata of a module, as its browser module carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmJitNoiseMetadata {
    /// The module has no grouped noise process.
    Absent,
    /// The export publishing output `i` into variable `num_variables + i`.
    Compiled { export: String, outputs: usize },
    /// Why the metadata could not be compiled: what a noise analysis reports.
    Refused(crate::device::NoiseRefusal),
}

/// One deterministic export in a model-wide generated module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmJitValueEntry {
    export_name: String,
    role: WasmJitValueRole,
}

impl WasmJitValueEntry {
    pub fn export_name(&self) -> &str {
        &self.export_name
    }

    pub fn role(&self) -> &WasmJitValueRole {
        &self.role
    }
}

/// Verified model-wide scalar module and the exact semantic export manifest
/// needed by a browser worker to install its entry table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmJitModelArtifact {
    one_step_dae_split_safe: bool,
    periodic_frame_defect: Option<crate::jit::model_plan::PeriodicFrameDefect>,
    nonzero_jacobians: Vec<Vec<usize>>,
    jacobian_dependencies: crate::device::linear::JacobianDependencies,
    module: WasmJitArtifact,
    cache_key: String,
    entries: Vec<WasmJitValueEntry>,
    assignment_coverage: NativeAssignmentCoverage,
    /// The module assignment pass, when it has steps to run.
    assignment_export: Option<String>,
    /// The CFG route's assignment pass, when the plan carried one.
    prelude_export: Option<String>,
    /// How many prelude slots one evaluation of that pass publishes.
    prelude_slots: usize,
    post_assignment_export: Option<String>,
    /// Whole-model drivers, present when the shared contribution-ordering rule
    /// allows fusing. Absent means the worker must use the per-entry exports.
    evaluation_kernel_export: Option<String>,
    stamp_kernel_export: Option<String>,
    /// Why the noise replay or an injection gain could not be compiled,
    /// which is what a noise analysis of the module reports; the module then
    /// has no replay and no gain export.
    noise_refused: Option<String>,
    /// The noise replay, when a gain reads a variable.
    noise_replay_export: Option<String>,
    noise_metadata: WasmJitNoiseMetadata,
    /// The declaration initializers and `analog initial`, where the module
    /// has them.
    declarations_export: Option<String>,
    initialization_export: Option<String>,
}

impl WasmJitModelArtifact {
    pub fn module(&self) -> &WasmJitArtifact {
        &self.module
    }

    pub fn cache_key(&self) -> &str {
        &self.cache_key
    }

    pub fn entries(&self) -> &[WasmJitValueEntry] {
        &self.entries
    }

    /// The CFG route's assignment pass, when this artifact carries one.
    pub fn prelude_export(&self) -> Option<&str> {
        self.prelude_export.as_deref()
    }

    /// How many prelude slots one evaluation publishes.
    pub fn prelude_slots(&self) -> usize {
        self.prelude_slots
    }

    /// The module assignment pass, when this artifact carries one.
    pub fn assignment_export(&self) -> Option<&str> {
        self.assignment_export.as_deref()
    }

    pub fn post_assignment_export(&self) -> Option<&str> {
        self.post_assignment_export.as_deref()
    }

    pub fn evaluation_kernel_export(&self) -> Option<&str> {
        self.evaluation_kernel_export.as_deref()
    }

    pub fn stamp_kernel_export(&self) -> Option<&str> {
        self.stamp_kernel_export.as_deref()
    }

    /// The noise replay a noise analysis runs before the gains, when one is
    /// needed.
    pub fn noise_replay_export(&self) -> Option<&str> {
        self.noise_replay_export.as_deref()
    }

    pub fn noise_metadata(&self) -> &WasmJitNoiseMetadata {
        &self.noise_metadata
    }

    /// Why the module's noise replay or gains could not be compiled, if so.
    pub fn noise_refused(&self) -> Option<&str> {
        self.noise_refused.as_deref()
    }

    /// The declaration initializers, when the module has any.
    pub fn declarations_export(&self) -> Option<&str> {
        self.declarations_export.as_deref()
    }

    /// `analog initial`, when the module has one.
    pub fn initialization_export(&self) -> Option<&str> {
        self.initialization_export.as_deref()
    }
}

impl WasmJitPlanSummary {
    pub fn cache_key(&self) -> &str {
        &self.cache_key
    }

    pub fn entry_programs(&self) -> usize {
        self.entry_programs
    }

    pub fn assignment_programs(&self) -> usize {
        self.assignment_programs
    }

    pub fn operations(&self) -> usize {
        self.operations
    }

    pub fn maximum_stack_depth(&self) -> usize {
        self.maximum_stack_depth
    }

    pub fn emitted_value_module_bytes(&self) -> usize {
        self.emitted_value_module_bytes
    }
}

impl WasmJitArtifact {
    /// Encoded standard-WebAssembly bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// BLAKE3 identity of the complete verified module.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn abi_version(&self) -> u32 {
        self.abi_version
    }

    pub fn emitter_version(&self) -> u32 {
        self.emitter_version
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Failure at the untrusted generated-module boundary.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum WasmJitError {
    #[error("WASM JIT artifact is {actual} bytes, exceeding its {limit}-byte budget")]
    ArtifactTooLarge { actual: usize, limit: usize },
    #[error("WASM JIT binary validation failed: {0}")]
    BinaryValidation(String),
    #[error("WASM JIT contract verification failed: {0}")]
    Contract(String),
    #[error("WASM JIT encoding failed: {0}")]
    Encoding(String),
    #[error("WASM JIT canonical model planning failed: {0}")]
    Planning(String),
}

pub type WasmJitResult<T> = Result<T, WasmJitError>;

/// Build and validate the complete architecture-neutral model plan.
///
/// This is a real backend qualification boundary: all assignments, parameter
/// defaults, conditions, values, Jacobians, reactive Jacobians, and noise
/// programs are lowered through the same implementation used by x64 and
/// AArch64. Module emission consumes this plan directly.
pub fn qualify_model_plan(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> WasmJitResult<WasmJitPlanSummary> {
    let plan = crate::jit::cfg_plan_builder::build_default_model_plan(model, artifact)
        .map_err(|error| WasmJitError::Planning(error.to_string()))?;
    summarize_model_plan(model, artifact, &plan)
}

/// The most browser models a worker keeps compiled. The worker script's
/// registry holds as many (`WASM_JIT_CACHE_MAX_MODELS` in
/// `simulation-worker.js`), and every Rust-side cache of the same models holds
/// no more, so no tier keeps a model another has dropped.
pub const BROWSER_MODEL_CACHE_MODELS: usize = 64;

/// `model`'s browser module, emitted once per worker session: in the browser
/// worker it comes from the cache the run's devices compile through, so a host
/// qualifying a run and the devices that run builds share one emission. A
/// build with no browser devices compiles it here.
pub fn cached_browser_model(
    model: &std::sync::Arc<CompiledModel>,
    artifact: &CanonicalIrArtifact,
) -> Result<std::sync::Arc<WasmJitModelArtifact>, String> {
    #[cfg(all(not(feature = "native"), target_arch = "wasm32"))]
    return crate::device::cached_browser_model(model, artifact).map(|(_, module)| module);
    #[cfg(not(all(not(feature = "native"), target_arch = "wasm32")))]
    return compile_model_value_module(model, artifact)
        .map(std::sync::Arc::new)
        .map_err(|error| error.to_string());
}

/// Compile every scalar expression in a model through the shared canonical
/// plan and return one verified standard-WebAssembly module plus its semantic
/// entry manifest.
pub fn compile_model_value_module(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
) -> WasmJitResult<WasmJitModelArtifact> {
    let plan = crate::jit::cfg_plan_builder::build_default_model_plan(model, artifact)
        .map_err(|error| WasmJitError::Planning(error.to_string()))?;
    emit_model_value_module(model, artifact, &plan)
}

/// Reuse only effect-safe programs within a single stamp. Keep store
/// order and end the reuse region at any potentially effectful call.
fn share_jacobian_outputs(
    entries: &mut [(u32, codegen::JacobianValue)],
    programs: &[PlanProgramRef<'_>],
) -> WasmJitResult<u32> {
    use crate::jit::ssa::{Program, plan_shared_outputs};
    use codegen::JacobianValue;
    use std::borrow::Cow;

    if entries.len() < 2 {
        return Ok(0);
    }
    let mut row: Vec<Cow<'_, Program>> = Vec::with_capacity(entries.len());
    for &(_, value) in entries.iter() {
        let JacobianValue::Call(index) = value else {
            unreachable!()
        };
        let program = programs[index as usize];
        row.push(match program {
            PlanProgramRef::Blocks(block) => Cow::Borrowed(block.ssa()),
            PlanProgramRef::Postfix(_) => Cow::Owned(
                program
                    .lower_to_ssa()
                    .map_err(|error| WasmJitError::Encoding(error.to_string()))?,
            ),
        });
    }
    let mut shared = 0;
    let mut offset = 0;
    for region in row.split(|program| !program.permits_result_sharing()) {
        if region.len() >= 2 {
            for group in plan_shared_outputs(region) {
                if group.outputs().len() < 2 {
                    continue;
                }
                if shared >= locals::MAX_FUNCTION_LOCALS - 3 {
                    return Ok(shared);
                }
                let first = &mut entries[offset + group.representative()].1;
                let JacobianValue::Call(entry) = *first else {
                    unreachable!()
                };
                *first = JacobianValue::Save {
                    entry,
                    local: shared,
                };
                for &index in &group.outputs()[1..] {
                    entries[offset + index].1 = JacobianValue::Reuse(shared);
                }
                shared += 1;
            }
        }
        offset += region.len() + 1;
    }
    Ok(shared)
}

struct PlannedValue<'a> {
    program: PlanProgramRef<'a>,
    role: WasmJitValueRole,
}

fn u32_index(index: usize, what: &str) -> WasmJitResult<u32> {
    u32::try_from(index).map_err(|_| WasmJitError::Encoding(format!("{what} index exceeds wasm32")))
}

/// Scalar entries and the driver references to them. Qualification must
/// verify the same programs, in the same order, as module emission.
struct ModelValues<'a> {
    planned: Vec<PlannedValue<'a>>,
    assignment_kernel: Vec<codegen::WasmAssignment>,
    post_assignment_kernel: Vec<codegen::WasmAssignment>,
    prelude_entry: Option<u32>,
    stamp_value_entries: Vec<u32>,
    stamp_jacobian_entries: Vec<Vec<u32>>,
    noise_replay_kernel: Vec<codegen::WasmAssignment>,
    noise_metadata_entry: Option<(usize, usize)>,
    setup_kernels: Vec<codegen::WasmAssignmentKernel>,
}

fn plan_model_values(plan: &NativeModelPlan) -> WasmJitResult<ModelValues<'_>> {
    fn collect_assignments<'a>(
        assignments: &'a [NativeAssignment],
        phase: WasmJitAssignmentPhase,
        path: &mut Vec<u32>,
        entries: &mut Vec<PlannedValue<'a>>,
        kernel: &mut Vec<codegen::WasmAssignment>,
    ) -> WasmJitResult<()> {
        for (index, assignment) in assignments.iter().enumerate() {
            path.push(u32_index(index, "assignment")?);
            match assignment {
                NativeAssignment::Task(task) => {
                    let program = task
                        .plan_operand()
                        .ok_or_else(|| WasmJitError::Encoding("invalid analog task plan".into()))?;
                    let guard_entry = if let Some(guard) = &task.guard {
                        let entry = u32_index(entries.len(), "scalar entry")?;
                        entries.push(PlannedValue {
                            program: PlanProgramRef::Postfix(guard),
                            role: WasmJitValueRole::Assignment {
                                phase,
                                path: path.clone(),
                                expression: WasmJitAssignmentExpression::TaskGuard,
                            },
                        });
                        Some(entry)
                    } else {
                        None
                    };
                    let argument_entry = u32_index(entries.len(), "scalar entry")?;
                    entries.push(PlannedValue {
                        program: PlanProgramRef::Postfix(program),
                        role: WasmJitValueRole::Assignment {
                            phase,
                            path: path.clone(),
                            expression: WasmJitAssignmentExpression::TaskArgument,
                        },
                    });
                    kernel.push(if task.finish_operand().is_some() {
                        codegen::WasmAssignment::Finish {
                            site: task.site,
                            guard_entry,
                            argument_entry,
                        }
                    } else {
                        codegen::WasmAssignment::Output {
                            site: task.site,
                            guard_entry,
                            argument_entry,
                        }
                    });
                }
                NativeAssignment::Direct { var_index, program } => {
                    let value_entry = u32_index(entries.len(), "scalar entry")?;
                    entries.push(PlannedValue {
                        program: PlanProgramRef::Postfix(program),
                        role: WasmJitValueRole::Assignment {
                            phase,
                            path: path.clone(),
                            expression: WasmJitAssignmentExpression::DirectValue,
                        },
                    });
                    kernel.push(codegen::WasmAssignment::Direct {
                        variable_index: u32_index(*var_index, "variable")?,
                        value_entry,
                    });
                }
                NativeAssignment::Indexed {
                    base,
                    len,
                    lower,
                    index,
                    value,
                } => {
                    let index_entry = u32_index(entries.len(), "scalar entry")?;
                    entries.push(PlannedValue {
                        program: PlanProgramRef::Postfix(index),
                        role: WasmJitValueRole::Assignment {
                            phase,
                            path: path.clone(),
                            expression: WasmJitAssignmentExpression::IndexedIndex,
                        },
                    });
                    let value_entry = u32_index(entries.len(), "scalar entry")?;
                    entries.push(PlannedValue {
                        program: PlanProgramRef::Postfix(value),
                        role: WasmJitValueRole::Assignment {
                            phase,
                            path: path.clone(),
                            expression: WasmJitAssignmentExpression::IndexedValue,
                        },
                    });
                    kernel.push(codegen::WasmAssignment::Indexed {
                        base: u32_index(*base, "variable base")?,
                        len: u32_index(*len, "variable length")?,
                        lower: *lower,
                        index_entry,
                        value_entry,
                    });
                }
                NativeAssignment::Loop { condition, body } => {
                    let condition_entry = u32_index(entries.len(), "scalar entry")?;
                    entries.push(PlannedValue {
                        program: PlanProgramRef::Postfix(condition),
                        role: WasmJitValueRole::Assignment {
                            phase,
                            path: path.clone(),
                            expression: WasmJitAssignmentExpression::LoopCondition,
                        },
                    });
                    let mut loop_body = Vec::new();
                    collect_assignments(body, phase, path, entries, &mut loop_body)?;
                    kernel.push(codegen::WasmAssignment::Loop {
                        condition_entry,
                        body: loop_body,
                    });
                }
            }
            path.pop();
        }
        Ok(())
    }

    let mut planned = Vec::new();
    let mut assignment_kernel = Vec::new();
    collect_assignments(
        &plan.assignments,
        WasmJitAssignmentPhase::Assignment,
        &mut Vec::new(),
        &mut planned,
        &mut assignment_kernel,
    )?;
    let mut post_assignment_kernel = Vec::new();
    collect_assignments(
        &plan.post_assignments,
        WasmJitAssignmentPhase::PostAssignment,
        &mut Vec::new(),
        &mut planned,
        &mut post_assignment_kernel,
    )?;
    // The CFG route's assignment pass, planned right after the assignment
    // kernels it reads the variables of and before every entry that reads one
    // of its slots. `None` for a postfix plan, and then nothing below changes.
    let prelude_entry = plan
        .prelude
        .as_ref()
        .map(|prelude| {
            let index = u32_index(planned.len(), "scalar entry")?;
            planned.push(PlannedValue {
                program: prelude.program.borrow(),
                role: WasmJitValueRole::Prelude,
            });
            Ok::<_, WasmJitError>(index)
        })
        .transpose()?;
    for (parameter_index, program) in plan.parameter_defaults.iter().enumerate() {
        if let Some(program) = program {
            planned.push(PlannedValue {
                program: program.borrow(),
                role: WasmJitValueRole::ParameterDefault {
                    parameter_index: u32_index(parameter_index, "parameter")?,
                },
            });
        }
    }
    for (stamp_index, program) in plan.static_conditions.iter().enumerate() {
        if let Some(program) = program {
            planned.push(PlannedValue {
                program: program.borrow(),
                role: WasmJitValueRole::StaticCondition {
                    stamp_index: u32_index(stamp_index, "stamp")?,
                },
            });
        }
    }
    // Scalar-entry indices of the stamp work, recorded while planning so the
    // fused drivers can call the same functions the per-entry path exports.
    let mut stamp_value_entries = Vec::with_capacity(plan.stamp_values.len());
    let mut stamp_jacobian_entries = Vec::with_capacity(plan.jacobians.len());
    for (stamp_index, program) in plan.stamp_values.iter().enumerate() {
        stamp_value_entries.push(u32_index(planned.len(), "scalar entry")?);
        planned.push(PlannedValue {
            program: program.borrow(),
            role: WasmJitValueRole::StampValue {
                stamp_index: u32_index(stamp_index, "stamp")?,
            },
        });
    }
    for (stamp_index, program) in plan.limiter_corrections.iter().enumerate() {
        if let Some(program) = program {
            planned.push(PlannedValue {
                program: program.borrow(),
                role: WasmJitValueRole::LimiterCorrection {
                    stamp_index: u32_index(stamp_index, "stamp")?,
                },
            });
        }
    }
    for (stamp_index, programs) in plan.jacobians.iter().enumerate() {
        let mut entries = Vec::with_capacity(programs.len());
        for (entry_index, program) in programs.iter().enumerate() {
            entries.push(u32_index(planned.len(), "scalar entry")?);
            planned.push(PlannedValue {
                program: program.borrow(),
                role: WasmJitValueRole::Jacobian {
                    stamp_index: u32_index(stamp_index, "stamp")?,
                    entry_index: u32_index(entry_index, "Jacobian")?,
                },
            });
        }
        stamp_jacobian_entries.push(entries);
    }
    for (stamp_index, programs) in plan.reactive_jacobians.iter().enumerate() {
        for (entry_index, program) in programs.iter().enumerate() {
            planned.push(PlannedValue {
                program: program.borrow(),
                role: WasmJitValueRole::ReactiveJacobian {
                    stamp_index: u32_index(stamp_index, "stamp")?,
                    entry_index: u32_index(entry_index, "reactive Jacobian")?,
                },
            });
        }
    }
    for (noise_index, program) in plan.noise_psd.iter().enumerate() {
        planned.push(PlannedValue {
            program: program.borrow(),
            role: WasmJitValueRole::NoisePowerSpectralDensity {
                noise_index: u32_index(noise_index, "noise")?,
            },
        });
    }
    for (noise_index, program) in plan.noise_exponents.iter().enumerate() {
        if let Some(program) = program {
            planned.push(PlannedValue {
                program: program.borrow(),
                role: WasmJitValueRole::NoiseExponent {
                    noise_index: u32_index(noise_index, "noise")?,
                },
            });
        }
    }
    let mut noise_replay_kernel = Vec::new();
    collect_assignments(
        &plan.noise.replay,
        WasmJitAssignmentPhase::NoiseReplay,
        &mut Vec::new(),
        &mut planned,
        &mut noise_replay_kernel,
    )?;
    for (noise_index, programs) in plan.noise.gains.iter().enumerate() {
        for (injection_index, program) in programs.iter().enumerate() {
            planned.push(PlannedValue {
                program: program.borrow(),
                role: WasmJitValueRole::NoiseGain {
                    noise_index: u32_index(noise_index, "noise")?,
                    injection_index: u32_index(injection_index, "noise injection")?,
                },
            });
        }
    }
    let noise_metadata_entry = match &plan.noise.metadata {
        NativeNoiseMetadataPlan::Compiled { program, outputs } => {
            let index = planned.len();
            planned.push(PlannedValue {
                program: program.borrow(),
                role: WasmJitValueRole::NoiseMetadata,
            });
            Some((index, *outputs))
        }
        NativeNoiseMetadataPlan::Absent | NativeNoiseMetadataPlan::Refused(_) => None,
    };

    let mut setup_kernels = Vec::with_capacity(2);
    for (phase, export_name, steps) in [
        (
            WasmJitAssignmentPhase::Declarations,
            codegen::WASM_JIT_DECLARATIONS_EXPORT,
            &plan.setup.declarations,
        ),
        (
            WasmJitAssignmentPhase::Initialization,
            codegen::WASM_JIT_INITIALIZATION_EXPORT,
            &plan.setup.initialization,
        ),
    ] {
        let mut assignments = Vec::new();
        collect_assignments(
            steps,
            phase,
            &mut Vec::new(),
            &mut planned,
            &mut assignments,
        )?;
        if !assignments.is_empty() {
            setup_kernels.push(codegen::WasmAssignmentKernel {
                export_name,
                assignments,
            });
        }
    }
    for (parameter_index, programs) in plan.setup.constraints.iter().enumerate() {
        for (constraint_index, program) in programs.iter().enumerate() {
            planned.push(PlannedValue {
                program: program.borrow(),
                role: WasmJitValueRole::ParameterConstraint {
                    parameter_index: u32_index(parameter_index, "parameter")?,
                    constraint_index: u32_index(constraint_index, "parameter constraint")?,
                },
            });
        }
    }
    for (source_index, program) in plan.setup.equation_abstols.iter().enumerate() {
        if let Some(program) = program {
            planned.push(PlannedValue {
                program: program.borrow(),
                role: WasmJitValueRole::EquationAbstol {
                    source_index: u32_index(source_index, "branch source")?,
                },
            });
        }
    }
    for (operand_index, program) in plan.setup.operands.iter().enumerate() {
        planned.push(PlannedValue {
            program: program.borrow(),
            role: WasmJitValueRole::OperatorOperand {
                operand_index: u32_index(operand_index, "operator operand")?,
            },
        });
    }

    Ok(ModelValues {
        planned,
        assignment_kernel,
        post_assignment_kernel,
        prelude_entry,
        stamp_value_entries,
        stamp_jacobian_entries,
        noise_replay_kernel,
        noise_metadata_entry,
        setup_kernels,
    })
}

fn emit_model_value_module(
    model: &CompiledModel,
    canonical_ir: &CanonicalIrArtifact,
    plan: &NativeModelPlan,
) -> WasmJitResult<WasmJitModelArtifact> {
    let ModelValues {
        planned,
        assignment_kernel,
        post_assignment_kernel,
        prelude_entry,
        stamp_value_entries,
        stamp_jacobian_entries,
        noise_replay_kernel,
        noise_metadata_entry,
        setup_kernels,
    } = plan_model_values(plan)?;
    let programs = planned
        .iter()
        .map(|entry| entry.program)
        .collect::<Vec<_>>();
    // A module whose assignment pass has no steps emits no kernel for it, so
    // nothing exports one and no driver calls one.
    let mut kernels = Vec::with_capacity(2);
    let assignment_kernel_index = if assignment_kernel.is_empty() {
        None
    } else {
        kernels.push(codegen::WasmAssignmentKernel {
            export_name: codegen::WASM_JIT_ASSIGNMENT_EXPORT,
            assignments: assignment_kernel,
        });
        Some(u32_index(kernels.len() - 1, "assignment kernel")?)
    };
    let has_post_assignment_kernel = !post_assignment_kernel.is_empty();
    if has_post_assignment_kernel {
        kernels.push(codegen::WasmAssignmentKernel {
            export_name: codegen::WASM_JIT_POST_ASSIGNMENT_EXPORT,
            assignments: post_assignment_kernel,
        });
    }
    let has_noise_replay_kernel = !noise_replay_kernel.is_empty();
    if has_noise_replay_kernel {
        kernels.push(codegen::WasmAssignmentKernel {
            export_name: codegen::WASM_JIT_NOISE_REPLAY_EXPORT,
            assignments: noise_replay_kernel,
        });
    }
    let setup_export = |name: &str| {
        setup_kernels
            .iter()
            .any(|kernel| kernel.export_name == name)
            .then(|| name.to_owned())
    };
    let declarations_export = setup_export(codegen::WASM_JIT_DECLARATIONS_EXPORT);
    let initialization_export = setup_export(codegen::WASM_JIT_INITIALIZATION_EXPORT);
    kernels.extend(setup_kernels);
    // A driver that evaluates the whole model in one call, replacing one
    // JavaScript round trip per stamp value and per Jacobian entry. Eligibility
    // is the shared contribution-ordering rule the machine backends use, so the
    // browser never fuses a model they would not.
    let mut fused = Vec::new();
    let nonzero_jacobians = plan.nonzero_jacobians();
    let mut evaluation_kernel_export = None;
    let mut stamp_kernel_export = None;
    if plan.current_dependencies.evaluation_kernel_order_safe() {
        let fuse_jacobians = plan.current_dependencies.stamp_kernel_order_safe()
            && plan.limiter_corrections.iter().all(Option::is_none);
        let mut stamps = Vec::with_capacity(stamp_value_entries.len());
        let mut jacobian_output_base = 0_usize;
        for (stamp_index, value_entry) in stamp_value_entries.iter().copied().enumerate() {
            let row = stamp_jacobian_entries
                .get(stamp_index)
                .map_or(&[][..], Vec::as_slice);
            let mut jacobian_entries = nonzero_jacobians
                .get(stamp_index)
                .into_iter()
                .flatten()
                .map(|&entry| {
                    Ok((
                        u32_index(jacobian_output_base + entry, "Jacobian output")?,
                        codegen::JacobianValue::Call(row[entry]),
                    ))
                })
                .collect::<WasmJitResult<Vec<_>>>()?;
            let shared_locals = if fuse_jacobians {
                share_jacobian_outputs(&mut jacobian_entries, &programs)?
            } else {
                0
            };
            jacobian_output_base += row.len();
            let current_pair = plan
                .published_current_pairs
                .get(stamp_index)
                .copied()
                .flatten()
                .map(|(forward, reverse)| {
                    Ok::<_, WasmJitError>((
                        u32_index(forward, "current pair")?,
                        u32_index(reverse, "current pair")?,
                    ))
                })
                .transpose()?;
            stamps.push(codegen::WasmKernelStamp {
                value_entry,
                current_pair,
                jacobian_entries,
                shared_locals,
            });
        }

        evaluation_kernel_export = Some(codegen::WASM_JIT_EVALUATION_KERNEL_EXPORT.to_owned());
        fused.push(codegen::WasmFusedKernel {
            export_name: codegen::WASM_JIT_EVALUATION_KERNEL_EXPORT,
            assignment_kernel: assignment_kernel_index,
            prelude_entry,
            stamps: stamps.clone(),
            with_jacobians: false,
        });
        if fuse_jacobians {
            stamp_kernel_export = Some(codegen::WASM_JIT_STAMP_KERNEL_EXPORT.to_owned());
            fused.push(codegen::WasmFusedKernel {
                export_name: codegen::WASM_JIT_STAMP_KERNEL_EXPORT,
                assignment_kernel: assignment_kernel_index,
                prelude_entry,
                stamps,
                with_jacobians: true,
            });
        }
    }

    let bytes = codegen::emit_verified_model_module(&programs, &kernels, &fused)?;
    let entries: Vec<WasmJitValueEntry> = planned
        .into_iter()
        .enumerate()
        .map(|(index, entry)| WasmJitValueEntry {
            export_name: format!("rspice_wasm_jit_value_{index:08x}"),
            role: entry.role,
        })
        .collect();
    let prelude_export_name = prelude_entry
        .map(|entry| {
            usize::try_from(entry)
                .ok()
                .and_then(|entry| entries.get(entry))
                .map(|entry: &WasmJitValueEntry| entry.export_name().to_owned())
                .ok_or_else(|| {
                    WasmJitError::Encoding("prelude entry has no published export".into())
                })
        })
        .transpose()?;
    let noise_metadata = match (&plan.noise.metadata, noise_metadata_entry) {
        (_, Some((index, outputs))) => WasmJitNoiseMetadata::Compiled {
            export: entries
                .get(index)
                .map(|entry| entry.export_name().to_owned())
                .ok_or_else(|| {
                    WasmJitError::Encoding("noise metadata entry has no published export".into())
                })?,
            outputs,
        },
        (NativeNoiseMetadataPlan::Refused(refusal), None) => {
            WasmJitNoiseMetadata::Refused(refusal.clone())
        }
        (_, None) => WasmJitNoiseMetadata::Absent,
    };
    let cache_key = model_cache_key(model, canonical_ir);
    Ok(WasmJitModelArtifact {
        one_step_dae_split_safe: plan.one_step_dae_split_safe,
        periodic_frame_defect: plan.periodic_frame_defect,
        nonzero_jacobians,
        jacobian_dependencies: crate::device::linear::JacobianDependencies::for_jit(plan),
        module: WasmJitArtifact {
            digest: blake3::hash(&bytes).to_hex().to_string(),
            bytes,
            abi_version: WASM_JIT_ABI_VERSION,
            emitter_version: WASM_JIT_EMITTER_VERSION,
        },
        cache_key,
        entries,
        assignment_coverage: plan.assignment_coverage,
        assignment_export: assignment_kernel_index
            .map(|_| codegen::WASM_JIT_ASSIGNMENT_EXPORT.to_owned()),
        prelude_export: prelude_export_name,
        prelude_slots: plan.prelude_slot_count(),
        post_assignment_export: has_post_assignment_kernel
            .then(|| codegen::WASM_JIT_POST_ASSIGNMENT_EXPORT.to_owned()),
        evaluation_kernel_export,
        stamp_kernel_export,
        noise_refused: plan.noise.refused.clone(),
        noise_replay_export: has_noise_replay_kernel
            .then(|| codegen::WASM_JIT_NOISE_REPLAY_EXPORT.to_owned()),
        noise_metadata,
        declarations_export,
        initialization_export,
    })
}

fn model_cache_key(model: &CompiledModel, artifact: &CanonicalIrArtifact) -> String {
    let mut identity = blake3::Hasher::new();
    identity.update(b"rspice-wasm-jit-model\0");
    identity.update(&WASM_JIT_ABI_VERSION.to_le_bytes());
    identity.update(&WASM_JIT_EMITTER_VERSION.to_le_bytes());
    identity.update(artifact.metadata.source_digest.as_bytes());
    identity.update(artifact.hir_digest.as_bytes());
    identity.update(artifact.mir_digest.as_bytes());
    // Canonical MIR leaves the numeric order of derivative shadows and
    // other runtime slots to the compiled model. Mirror the device cache.
    identity.update(
        crate::device::compiled_model_layout_identity(model)
            .0
            .as_bytes(),
    );
    identity.finalize().to_hex().to_string()
}

fn summarize_model_plan(
    model: &CompiledModel,
    artifact: &CanonicalIrArtifact,
    plan: &NativeModelPlan,
) -> WasmJitResult<WasmJitPlanSummary> {
    let planned = plan_model_values(plan)?.planned;
    let mut assignment_programs = 0;
    let mut operations = 0_usize;
    let mut maximum_stack_depth = 0;
    let mut emitted_programs = Vec::with_capacity(planned.len());
    for PlannedValue { program, role } in planned {
        if matches!(role, WasmJitValueRole::Assignment { .. }) {
            assignment_programs += 1;
        }
        operations = operations
            .checked_add(program.operation_count())
            .ok_or_else(|| contract_error("model operation count overflow"))?;
        maximum_stack_depth = maximum_stack_depth.max(program.max_stack_depth());
        emitted_programs.push(program);
    }
    let entry_programs = emitted_programs.len() - assignment_programs;
    let emitted_value_module_bytes =
        codegen::emit_verified_value_program_set(&emitted_programs)?.len();

    Ok(WasmJitPlanSummary {
        cache_key: model_cache_key(model, artifact),
        entry_programs,
        assignment_programs,
        operations,
        maximum_stack_depth,
        emitted_value_module_bytes,
    })
}

/// Emit and independently verify the secondary-module architecture probe.
///
/// The probe imports the already-instantiated RSpice linear memory. Given the
/// offset of a two-f64 frame, it loads the first value, doubles it, stores the
/// result in the second value, and returns status zero. This establishes the
/// exact shared-memory and async browser-compilation path used by later model
/// kernels without pretending that a JavaScript-only mock is a JIT backend.
/// One verified module of compiled SPICE expressions, the n-th exported as
/// `rspice_wasm_jit_value_{n:08x}`.
pub(crate) fn emit_spice_module(
    programs: &[&crate::jit::plan_program::BlockProgram],
) -> WasmJitResult<Vec<u8>> {
    let programs = programs
        .iter()
        .map(|program| crate::jit::plan_program::PlanProgramRef::Blocks(program))
        .collect::<Vec<_>>();
    codegen::emit_verified_value_program_set(&programs)
}

pub fn emit_architecture_probe() -> WasmJitResult<WasmJitArtifact> {
    let bytes = encode_architecture_probe();
    verify_architecture_probe(&bytes)?;
    Ok(WasmJitArtifact {
        digest: blake3::hash(&bytes).to_hex().to_string(),
        bytes,
        abi_version: WASM_JIT_ABI_VERSION,
        emitter_version: WASM_JIT_EMITTER_VERSION,
    })
}

fn encode_architecture_probe() -> Vec<u8> {
    let mut module = Module::new();

    let mut types = TypeSection::new();
    types.ty().function([ValType::I32], [ValType::I32]);
    module.section(&types);

    let mut imports = ImportSection::new();
    imports.import(
        WASM_JIT_IMPORT_MODULE,
        WASM_JIT_MEMORY_IMPORT,
        MemoryType {
            minimum: 0,
            maximum: None,
            memory64: false,
            shared: false,
            page_size_log2: None,
        },
    );
    module.section(&imports);

    let mut functions = FunctionSection::new();
    functions.function(0);
    module.section(&functions);

    let mut exports = ExportSection::new();
    exports.export(WASM_JIT_PROBE_EXPORT, ExportKind::Func, 0);
    module.section(&exports);

    let mut contract = Vec::with_capacity(8);
    contract.extend_from_slice(&WASM_JIT_ABI_VERSION.to_le_bytes());
    contract.extend_from_slice(&WASM_JIT_EMITTER_VERSION.to_le_bytes());
    module.section(&CustomSection {
        name: Cow::Borrowed(WASM_JIT_CONTRACT_SECTION),
        data: Cow::Owned(contract),
    });

    let mut probe = Function::new([]);
    probe.instruction(&Instruction::LocalGet(0));
    probe.instruction(&Instruction::LocalGet(0));
    probe.instruction(&Instruction::F64Load(codegen::f64_mem(0)));
    probe.instruction(&Instruction::F64Const(2.0.into()));
    probe.instruction(&Instruction::F64Mul);
    probe.instruction(&Instruction::F64Store(codegen::f64_mem(
        WASM_JIT_PROBE_OUTPUT_OFFSET,
    )));
    probe.instruction(&Instruction::I32Const(WASM_JIT_STATUS_OK));
    probe.instruction(&Instruction::End);

    let mut code = CodeSection::new();
    code.function(&probe);
    module.section(&code);
    module.finish()
}

/// Independently validate and translation-check an architecture probe.
pub fn verify_architecture_probe(bytes: &[u8]) -> WasmJitResult<()> {
    if bytes.len() > WASM_JIT_PROBE_SIZE_BUDGET_BYTES {
        return Err(WasmJitError::ArtifactTooLarge {
            actual: bytes.len(),
            limit: WASM_JIT_PROBE_SIZE_BUDGET_BYTES,
        });
    }
    Validator::new()
        .validate_all(bytes)
        .map_err(|error| WasmJitError::BinaryValidation(error.to_string()))?;

    let mut saw_version = false;
    let mut saw_type = false;
    let mut saw_import = false;
    let mut saw_function = false;
    let mut saw_export = false;
    let mut saw_contract = false;
    let mut saw_code_start = false;
    let mut code_bodies = 0_u32;

    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.map_err(|error| WasmJitError::BinaryValidation(error.to_string()))?;
        match payload {
            Payload::Version { encoding, .. } => {
                require(!saw_version, "duplicate module header")?;
                require(
                    encoding == Encoding::Module,
                    "component encoding is forbidden",
                )?;
                saw_version = true;
            }
            Payload::TypeSection(reader) => {
                require(!saw_type, "duplicate type section")?;
                require(reader.count() == 1, "probe must define exactly one type")?;
                let types = reader
                    .into_iter_err_on_gc_types()
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| WasmJitError::Contract(error.to_string()))?;
                let ty = &types[0];
                require(
                    ty.params() == [wasmparser::ValType::I32],
                    "probe parameter must be i32",
                )?;
                require(
                    ty.results() == [wasmparser::ValType::I32],
                    "probe result must be i32",
                )?;
                saw_type = true;
            }
            Payload::ImportSection(reader) => {
                require(!saw_import, "duplicate import section")?;
                require(
                    reader.count() == 1,
                    "probe must import exactly one capability",
                )?;
                let group = reader
                    .into_iter()
                    .next()
                    .transpose()
                    .map_err(|error| WasmJitError::Contract(error.to_string()))?
                    .ok_or_else(|| contract_error("probe memory import is missing"))?;
                let Imports::Single(_, import) = group else {
                    return Err(contract_error("compact imports are forbidden"));
                };
                require(
                    import.module == WASM_JIT_IMPORT_MODULE,
                    "unexpected import namespace",
                )?;
                require(
                    import.name == WASM_JIT_MEMORY_IMPORT,
                    "unexpected imported capability",
                )?;
                let TypeRef::Memory(memory) = import.ty else {
                    return Err(contract_error("probe capability must be a memory"));
                };
                require(!memory.memory64, "memory64 is forbidden")?;
                require(
                    !memory.shared,
                    "shared memory is not part of the scalar probe",
                )?;
                require(
                    memory.initial == 0,
                    "probe import minimum must be zero pages",
                )?;
                require(
                    memory.maximum.is_none(),
                    "probe import maximum must be unconstrained",
                )?;
                require(
                    memory.page_size_log2.is_none(),
                    "custom page sizes are forbidden",
                )?;
                saw_import = true;
            }
            Payload::FunctionSection(reader) => {
                require(!saw_function, "duplicate function section")?;
                require(
                    reader.count() == 1,
                    "probe must define exactly one function",
                )?;
                let type_index = reader
                    .into_iter()
                    .next()
                    .transpose()
                    .map_err(|error| WasmJitError::Contract(error.to_string()))?
                    .ok_or_else(|| contract_error("probe function is missing"))?;
                require(type_index == 0, "probe function must use type zero")?;
                saw_function = true;
            }
            Payload::ExportSection(reader) => {
                require(!saw_export, "duplicate export section")?;
                require(
                    reader.count() == 1,
                    "probe must export exactly one entrypoint",
                )?;
                let export = reader
                    .into_iter()
                    .next()
                    .transpose()
                    .map_err(|error| WasmJitError::Contract(error.to_string()))?
                    .ok_or_else(|| contract_error("probe export is missing"))?;
                require(
                    export.name == WASM_JIT_PROBE_EXPORT,
                    "unexpected probe export name",
                )?;
                require(
                    export.kind == ExternalKind::Func,
                    "probe export must be a function",
                )?;
                require(export.index == 0, "probe must export function zero")?;
                saw_export = true;
            }
            Payload::CustomSection(section) => {
                require(!saw_contract, "duplicate contract section")?;
                require(
                    section.name() == WASM_JIT_CONTRACT_SECTION,
                    "unknown custom section",
                )?;
                let mut expected = Vec::with_capacity(8);
                expected.extend_from_slice(&WASM_JIT_ABI_VERSION.to_le_bytes());
                expected.extend_from_slice(&WASM_JIT_EMITTER_VERSION.to_le_bytes());
                require(
                    section.data() == expected,
                    "contract version payload mismatch",
                )?;
                saw_contract = true;
            }
            Payload::CodeSectionStart { count, size, .. } => {
                require(!saw_code_start, "duplicate code section")?;
                require(count == 1, "probe code section must contain one body")?;
                require(
                    usize::try_from(size).unwrap_or(usize::MAX) <= WASM_JIT_PROBE_SIZE_BUDGET_BYTES,
                    "probe code section exceeds its budget",
                )?;
                saw_code_start = true;
            }
            Payload::CodeSectionEntry(body) => {
                code_bodies = code_bodies
                    .checked_add(1)
                    .ok_or_else(|| contract_error("probe code-body count overflow"))?;
                require(code_bodies == 1, "probe contains extra code bodies")?;
                require(
                    body.get_locals_reader().map_err(binary_error)?.get_count() == 0,
                    "probe locals are forbidden",
                )?;
                verify_probe_body(body.get_operators_reader().map_err(binary_error)?)?;
            }
            Payload::End(_) => {}
            _ => return Err(contract_error("probe contains a forbidden section")),
        }
    }

    for (present, name) in [
        (saw_version, "module header"),
        (saw_type, "type section"),
        (saw_import, "import section"),
        (saw_function, "function section"),
        (saw_export, "export section"),
        (saw_contract, "contract section"),
        (saw_code_start && code_bodies == 1, "code section"),
    ] {
        require(present, &format!("probe is missing its {name}"))?;
    }
    Ok(())
}

fn verify_probe_body(mut operators: wasmparser::OperatorsReader<'_>) -> WasmJitResult<()> {
    let aligned_f64 = |arg: wasmparser::MemArg, offset| {
        arg.target == wasmparser::MemArgTarget::Memory(0)
            && arg.ordering.is_none()
            && arg.offset == offset
            && arg.align == 3
    };
    match operators.read().map_err(binary_error)? {
        Operator::LocalGet { local_index: 0 } => {}
        _ => return Err(contract_error("probe output address is not frame base")),
    }
    match operators.read().map_err(binary_error)? {
        Operator::LocalGet { local_index: 0 } => {}
        _ => return Err(contract_error("probe input address is not frame base")),
    }
    match operators.read().map_err(binary_error)? {
        Operator::F64Load { memarg } if aligned_f64(memarg, 0) => {}
        _ => {
            return Err(contract_error(
                "probe input load is not the approved aligned access",
            ));
        }
    }
    match operators.read().map_err(binary_error)? {
        Operator::F64Const { value } if value.bits() == 2.0_f64.to_bits() => {}
        _ => {
            return Err(contract_error(
                "probe multiplier is not the exact f64 constant 2.0",
            ));
        }
    }
    match operators.read().map_err(binary_error)? {
        Operator::F64Mul => {}
        _ => return Err(contract_error("probe arithmetic is not f64 multiplication")),
    }
    match operators.read().map_err(binary_error)? {
        Operator::F64Store { memarg } if aligned_f64(memarg, WASM_JIT_PROBE_OUTPUT_OFFSET) => {}
        _ => {
            return Err(contract_error(
                "probe output store is not the approved aligned access",
            ));
        }
    }
    match operators.read().map_err(binary_error)? {
        Operator::I32Const {
            value: WASM_JIT_STATUS_OK,
        } => {}
        _ => return Err(contract_error("probe does not return the success status")),
    }
    match operators.read().map_err(binary_error)? {
        Operator::End => {}
        _ => {
            return Err(contract_error(
                "probe body does not end after the status result",
            ));
        }
    }
    require(operators.eof(), "probe body has trailing instructions")
}

fn require(condition: bool, detail: &str) -> WasmJitResult<()> {
    if condition {
        Ok(())
    } else {
        Err(contract_error(detail))
    }
}

fn contract_error(detail: impl Into<String>) -> WasmJitError {
    WasmJitError::Contract(detail.into())
}

fn binary_error(error: wasmparser::BinaryReaderError) -> WasmJitError {
    WasmJitError::BinaryValidation(error.to_string())
}

#[cfg(test)]
#[path = "../../tests/support/derivative_cases.rs"]
mod derivative_cases;

#[cfg(test)]
#[path = "../../tests/support/nonlinear_branch.rs"]
mod nonlinear_branch;

#[cfg(test)]
#[path = "../../tests/support/portable_vectors.rs"]
mod portable_vectors;

#[cfg(test)]
mod tests {
    use super::{
        WASM_JIT_ABI_VERSION, WASM_JIT_EMITTER_VERSION, WASM_JIT_PROBE_SIZE_BUDGET_BYTES,
        WasmJitExecutable, WasmJitExecutableEntry, WasmJitValueRole, compile_model_value_module,
        emit_architecture_probe, qualify_model_plan, verify_architecture_probe,
    };
    use crate::{CompilerOptions, VerilogACompiler};

    #[test]
    fn architecture_probe_is_small_deterministic_and_verified() {
        let first = emit_architecture_probe().expect("emit verified WASM JIT probe");
        let second = emit_architecture_probe().expect("re-emit verified WASM JIT probe");
        assert_eq!(first, second);
        assert_eq!(first.abi_version(), WASM_JIT_ABI_VERSION);
        assert_eq!(first.emitter_version(), WASM_JIT_EMITTER_VERSION);
        assert_eq!(first.digest().len(), 64);
        assert!(first.bytes().len() <= WASM_JIT_PROBE_SIZE_BUDGET_BYTES);
    }

    #[test]
    fn verifier_rejects_an_older_emitter_with_the_same_frame_abi() {
        let artifact = emit_architecture_probe().unwrap();
        let mut old = artifact.bytes().to_vec();
        let offset = wasmparser::Parser::new(0)
            .parse_all(&old)
            .find_map(|payload| match payload.unwrap() {
                wasmparser::Payload::CustomSection(section)
                    if section.name() == super::WASM_JIT_CONTRACT_SECTION =>
                {
                    Some(usize::try_from(section.data_offset()).unwrap() + 4)
                }
                _ => None,
            })
            .expect("versioned contract section");
        old[offset..offset + 4].copy_from_slice(&(WASM_JIT_EMITTER_VERSION - 1).to_le_bytes());
        let error = verify_architecture_probe(&old).expect_err("stale emitter");
        assert!(
            error
                .to_string()
                .contains("contract version payload mismatch")
        );
    }

    #[test]
    fn verifier_rejects_tampering() {
        let artifact = emit_architecture_probe().expect("emit verified WASM JIT probe");
        let mut tampered = artifact.bytes().to_vec();
        let multiplier = 2.0_f64.to_le_bytes();
        let at = tampered
            .windows(multiplier.len())
            .position(|bytes| bytes == multiplier)
            .expect("encoded multiplier");
        tampered[at] ^= 1;
        assert!(verify_architecture_probe(&tampered).is_err());
    }

    #[test]
    fn verifier_rejects_oversized_artifacts_before_parsing() {
        let bytes = vec![0_u8; WASM_JIT_PROBE_SIZE_BUDGET_BYTES + 1];
        assert!(verify_architecture_probe(&bytes).is_err());
    }

    #[derive(Debug, PartialEq)]
    enum IntegrationHelper {
        Scalar(i32),
        Framed { operator: i32, operands: i32 },
    }

    /// Read back actual capability calls. Each fixture has one integration
    /// site (slot zero). Both imports start with the frame, opcode, slot,
    /// operator and reserved word. Only the slice import takes a count.
    fn integration_helpers(bytes: &[u8]) -> Vec<IntegrationHelper> {
        use super::codegen::{HELPER_FUNCTION_INDEX, SLICE_HELPER_FUNCTION_INDEX};
        use wasmparser::Operator::{Call, I32Const, I64Const, LocalGet};
        use wasmparser::{Parser, Payload};

        let mut calls = Vec::new();
        for payload in Parser::new(0).parse_all(bytes) {
            let Payload::CodeSectionEntry(body) = payload.expect("parse the emitted module") else {
                continue;
            };
            let steps = body
                .get_operators_reader()
                .unwrap()
                .into_iter()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            for index in 0..steps.len() {
                let [
                    LocalGet { local_index: 0 },
                    I32Const { value: opcode },
                    I32Const { value: 0 },
                    I32Const { value: operator },
                    I64Const { value: 0 },
                    args @ ..,
                ] = &steps[index..]
                else {
                    continue;
                };
                match args {
                    [
                        I32Const { value: operands },
                        Call {
                            function_index: SLICE_HELPER_FUNCTION_INDEX,
                        },
                        ..,
                    ] if *opcode == 485 => calls.push(IntegrationHelper::Framed {
                        operator: *operator,
                        operands: *operands,
                    }),
                    [
                        _,
                        _,
                        _,
                        _,
                        _,
                        Call {
                            function_index: HELPER_FUNCTION_INDEX,
                        },
                        ..,
                    ] if *operator == 0 => calls.push(IntegrationHelper::Scalar(*opcode)),
                    _ => {}
                }
            }
        }
        calls
    }

    /// An integral's derivative carries its column for periodic analysis, and
    /// a charge's so that the instance can record it. The ABI 24 slice of a
    /// two-argument integral holds the primal, input and initial condition
    /// tangents, then the column. ABI 25 adds the wrapped integral with a
    /// modulus, offset and modulus tangent. A time derivative's slice holds
    /// its primal and input tangents, then the column.
    #[test]
    fn integration_tangents_reach_the_site_aware_helpers() {
        use IntegrationHelper::{Framed, Scalar};
        for (module_name, integral, primal, tangent) in [
            (
                "wasm_idt_tangent",
                "idt(V(p, n), V(c, n) * V(c, n))",
                442,
                Framed {
                    operator: 1,
                    operands: 4,
                },
            ),
            (
                "wasm_idtmod_tangent",
                "idtmod(V(p, n), 0.25, 1.0, 0.0)",
                444,
                Framed {
                    operator: 7,
                    operands: 7,
                },
            ),
            (
                "wasm_ddt_tangent",
                "ddt(V(p, n))",
                440,
                Framed {
                    operator: 0,
                    operands: 3,
                },
            ),
        ] {
            let source = format!(
                r#"
`include "disciplines.vams"
module {module_name}(p, n, c);
  inout p, n, c;
  electrical p, n, c;
  analog I(p, n) <+ {integral};
endmodule
"#
            );
            let report = VerilogACompiler::new(CompilerOptions::default())
                .compile_runtime(&source, Some(module_name))
                .expect("compile an integration tangent");
            let module = compile_model_value_module(&report.model, &report.canonical_ir)
                .expect("compile an integration tangent module");
            let emitted = integration_helpers(module.module().bytes());
            assert!(
                emitted.contains(&Scalar(primal)),
                "{module_name}: {emitted:?}"
            );
            assert!(
                emitted.contains(&tangent),
                "{module_name}: expected {tangent:?}, got {emitted:?}"
            );
        }
    }

    /// A module whose assignment pass has no steps emits no kernel for it, and
    /// no driver calls one.
    ///
    /// The fixture is deliberately the smallest thing that reaches the
    /// backend: no procedural variable to assign, so no static condition to
    /// evaluate, no event state to commit and no simulator-control task
    /// variable to publish. The exports say the shape directly — an absent
    /// `assignment_export` is a module with no kernel to call — and the
    /// module still validates, which is what says the drivers agree.
    #[test]
    fn a_module_with_no_assignments_emits_no_assignment_kernel() {
        let source = r#"
`include "disciplines.vams"
module wasm_no_assignments(p, n);
  inout p, n;
  electrical p, n;
  parameter real resistance = 2.0 from (0:inf);
  analog I(p, n) <+ V(p, n) / resistance;
endmodule
"#;
        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, Some("wasm_no_assignments"))
            .expect("compile assignment-free WASM JIT inputs");
        assert!(
            report.model.assignment_steps.is_empty(),
            "the fixture must have nothing to assign"
        );

        let module = compile_model_value_module(&report.model, &report.canonical_ir)
            .expect("compile assignment-free model module");
        assert_eq!(
            module.assignment_export(),
            None,
            "an assignment pass with no steps must not be exported"
        );
        assert_eq!(module.post_assignment_export(), None);
        assert!(
            module.evaluation_kernel_export().is_some(),
            "the driver this pin is about has to be present to be checked"
        );
        assert!(
            !module
                .entries()
                .iter()
                .any(|entry| matches!(entry.role(), WasmJitValueRole::Assignment { .. })),
            "no assignment entry can exist for a pass with no steps"
        );

        // The control: one thing to assign and the kernel is back, so this is a
        // statement about the pass and not about the emitter giving up. It has
        // to be `$bound_step` rather than a procedural variable, because an
        // entry that read a procedural variable would read a prelude slot and
        // leave the pass empty here too.
        let with_assignment = r#"
`include "disciplines.vams"
module wasm_one_assignment(p, n);
  inout p, n;
  electrical p, n;
  parameter real resistance = 2.0 from (0:inf);
  analog begin
    $bound_step(1.0e-6);
    I(p, n) <+ V(p, n) / resistance;
  end
endmodule
"#;
        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(with_assignment, Some("wasm_one_assignment"))
            .expect("compile single-assignment WASM JIT inputs");
        let module = compile_model_value_module(&report.model, &report.canonical_ir)
            .expect("compile single-assignment model module");
        assert_eq!(module.assignment_export(), Some("rspice_wasm_jit_assign"));
    }

    #[test]
    fn worker_keys_separate_reordered_runtime_slots_even_with_identical_mir() {
        let source = "module slots(p,n); inout p,n; electrical p,n; real v;
                      analog begin v=V(p,n); I(p,n)<+v*v; end endmodule";
        let report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        let mut changed = report.model.clone();
        let slots = changed
            .variable_names
            .iter()
            .enumerate()
            .filter_map(|(slot, name)| name.contains('@').then_some(slot))
            .collect::<Vec<_>>();
        assert!(slots.len() >= 2);
        changed.variable_names.swap(slots[0], slots[1]);
        let original = compile_model_value_module(&report.model, &report.canonical_ir).unwrap();
        let reordered = super::model_cache_key(&changed, &report.canonical_ir);
        let again = compile_model_value_module(&report.model, &report.canonical_ir).unwrap();
        assert_ne!(original.cache_key(), reordered);
        assert_eq!(original.cache_key(), again.cache_key());
        assert_eq!(original.module().digest(), again.module().digest());
    }

    #[test]
    fn complete_resistor_model_uses_shared_canonical_plan() {
        // `$bound_step` is what gives this module an assignment pass to check.
        // The stepper reads it back out of the variable array and no entry ever
        // reads it, so it is one of the two names a plan roots its pass on; a
        // procedural variable would be published through a prelude slot instead
        // and leave the pass with nothing in it.
        let source = r#"
`include "disciplines.vams"
module wasm_resistor(p, n);
  inout p, n;
  electrical p, n;
  parameter real resistance = 2.0 from (0:inf);
  analog begin
    $bound_step(1.0e-6);
    I(p, n) <+ V(p, n) / resistance;
  end
endmodule
"#;
        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, Some("wasm_resistor"))
            .expect("compile coherent WASM JIT inputs");
        let first = qualify_model_plan(&report.model, &report.canonical_ir)
            .expect("qualify complete model plan");
        let second = qualify_model_plan(&report.model, &report.canonical_ir)
            .expect("re-qualify deterministic model plan");

        assert_eq!(first, second);
        assert_eq!(first.cache_key().len(), 64);
        assert!(first.entry_programs() >= 2);
        assert!(first.assignment_programs() >= 1);
        assert!(first.operations() >= first.entry_programs());
        assert!(first.maximum_stack_depth() >= 1);
        assert!(first.emitted_value_module_bytes() > 0);

        let module = compile_model_value_module(&report.model, &report.canonical_ir)
            .expect("compile model-wide scalar module");
        assert_eq!(module.cache_key(), first.cache_key());
        assert!(module.module().bytes().len() > first.emitted_value_module_bytes());
        assert_eq!(module.module().digest().len(), 64);
        assert_eq!(module.assignment_export(), Some("rspice_wasm_jit_assign"));
        assert!(module.entries().iter().enumerate().all(|(index, entry)| {
            entry.export_name() == format!("rspice_wasm_jit_value_{index:08x}")
        }));
        assert!(
            module
                .entries()
                .iter()
                .any(|entry| matches!(entry.role(), WasmJitValueRole::Assignment { .. }))
        );
        assert!(
            module
                .entries()
                .iter()
                .any(|entry| matches!(entry.role(), WasmJitValueRole::StampValue { .. }))
        );

        let executable = WasmJitExecutable::from_artifact(&report.model, &module)
            .expect("authenticate dense solver entry table");
        assert_eq!(
            executable
                .export(WasmJitExecutableEntry::ParameterDefault(0))
                .is_some(),
            report.model.parameters[0].default_program.is_some()
        );
        assert!(
            executable
                .export(WasmJitExecutableEntry::StampValue(0))
                .is_some()
        );
        assert!(
            executable
                .export(WasmJitExecutableEntry::Jacobian { stamp: 0, entry: 0 })
                .is_some()
        );
        assert_eq!(
            executable.export(WasmJitExecutableEntry::StaticCondition(0)),
            None
        );
        assert_eq!(
            executable.export(WasmJitExecutableEntry::StampValue(1)),
            None
        );
        assert_eq!(
            executable.export(WasmJitExecutableEntry::ReactiveJacobian { stamp: 0, entry: 0 }),
            None
        );
        assert_eq!(executable.export(WasmJitExecutableEntry::NoisePsd(0)), None);
        assert_eq!(
            executable.export(WasmJitExecutableEntry::NoiseExponent(0)),
            None
        );
    }

    /// A model whose contributions have visibly different shapes: one
    /// transcendental, one clamped, and one bilinear in two voltages. A driver
    /// that permuted stamps or Jacobian output slots would then publish
    /// obviously wrong numbers rather than plausible ones.
    const FUSED_KERNEL_SOURCE: &str = r#"
`include "disciplines.vams"
module wasm_kernel_pair(p, n, c);
  inout p, n, c;
  electrical p, n, c;
  parameter real conductance = 3.0;
  real shaped;
  analog begin
    shaped = exp(V(p, n)) + conductance;
    I(p, n) <+ shaped * conductance;
    I(c, n) <+ max(V(c, n), 1.0e-30) * conductance;
    I(p, c) <+ V(p, n) * V(c, n) * conductance;
  end
endmodule
"#;

    /// A model whose second contribution overflows to infinity at the
    /// harness's operating point: `V(p, n)` is ln 4, so the exponential's
    /// argument runs far past the largest one `exp` can represent.
    const FUSED_KERNEL_OVERFLOW_SOURCE: &str = r#"
`include "disciplines.vams"
module wasm_kernel_overflow(p, n, c);
  inout p, n, c;
  electrical p, n, c;
  analog begin
    I(p, n) <+ V(p, n);
    I(c, n) <+ exp(V(p, n) * 1000.0);
  end
endmodule
"#;

    /// A three-terminal model instantiated in an independent wasm engine, with
    /// a frame and its arrays laid out in linear memory.
    ///
    /// Every fused-driver test runs against the same frame the per-entry
    /// exports do, so the layout is written once here rather than per test.
    struct FusedKernelHarness {
        artifact: super::WasmJitModelArtifact,
        executable: WasmJitExecutable,
        store: wasmi::Store<super::runtime::WasmJitRuntimeSession>,
        memory: wasmi::Memory,
        linker: wasmi::Linker<super::runtime::WasmJitRuntimeSession>,
        instance: wasmi::Instance,
        frame: Vec<u8>,
        /// Jacobian entry count per stamp, in model order.
        stamp_jacobians: Vec<usize>,
        parameters: usize,
        event_state_variables: Vec<usize>,
    }

    impl FusedKernelHarness {
        const PARAMETERS: u32 = 8704;
        const VOLTAGES: u32 = 8832;
        const VARIABLES: u32 = 8960;
        const PROGRAM_ACTIVE: u32 = 16384;
        const SEQUENTIAL_CURRENTS: u32 = 16512;
        const PAIR_CURRENTS: u32 = 16640;
        const JACOBIANS: u32 = 16896;
        const EVALUATION_INPUTS: u32 = 18432;
        /// Where the assignment prelude publishes.
        ///
        /// Past every other region, because it is the only one whose length is
        /// a property of the *plan* rather than of the model: a browser worker
        /// reads `WasmJitModelArtifact::prelude_slots` and allocates from it,
        /// and this harness has to do the same or the module stores through the
        /// frame at offset zero.
        const PRELUDE_SLOTS: u32 = 24576;

        fn new() -> Self {
            Self::for_source(FUSED_KERNEL_SOURCE, "wasm_kernel_pair")
        }

        fn for_source(source: &str, module_name: &str) -> Self {
            Self::for_source_with_plan(source, module_name, false)
        }

        fn for_source_with_plan(source: &str, module_name: &str, postfix: bool) -> Self {
            Self::for_source_with_options(source, module_name, postfix, CompilerOptions::default())
        }

        fn for_source_with_options(
            source: &str,
            module_name: &str,
            postfix: bool,
            options: CompilerOptions,
        ) -> Self {
            let report = VerilogACompiler::new(options)
                .compile_runtime(source, Some(module_name))
                .expect("compile fused-kernel model");
            Self::for_report(&report, postfix)
        }

        fn for_report(report: &crate::RuntimeCompileReport, postfix: bool) -> Self {
            use std::mem::size_of;

            use wasmi::{Engine, Linker, Memory, MemoryType, Module, Store};

            use super::abi::{
                FRAME_ABI_VERSION_OFFSET, FRAME_BYTE_LEN_OFFSET, FRAME_CURRENTS_LEN_OFFSET,
                FRAME_CURRENTS_PTR_OFFSET, FRAME_EVALUATION_STATE_INPUTS_LEN_OFFSET,
                FRAME_EVALUATION_STATE_INPUTS_PTR_OFFSET, FRAME_JACOBIANS_LEN_OFFSET,
                FRAME_JACOBIANS_PTR_OFFSET, FRAME_MAGIC_OFFSET, FRAME_PARAMETERS_LEN_OFFSET,
                FRAME_PARAMETERS_PTR_OFFSET, FRAME_PRELUDE_SLOTS_LEN_OFFSET,
                FRAME_PRELUDE_SLOTS_PTR_OFFSET, FRAME_PRIOR_CURRENTS_LEN_OFFSET,
                FRAME_PRIOR_CURRENTS_PTR_OFFSET, FRAME_PROGRAM_ACTIVE_LEN_OFFSET,
                FRAME_PROGRAM_ACTIVE_PTR_OFFSET, FRAME_TERMINAL_VOLTAGES_LEN_OFFSET,
                FRAME_TERMINAL_VOLTAGES_PTR_OFFSET, FRAME_VARIABLES_LEN_OFFSET,
                FRAME_VARIABLES_PTR_OFFSET, WASM_JIT_MAX_EVAL_FRAME_BYTES,
            };
            use super::{
                WASM_JIT_ABI_VERSION, WASM_JIT_FRAME_MAGIC, WASM_JIT_IMPORT_MODULE,
                WASM_JIT_MEMORY_IMPORT,
            };

            let artifact = if postfix {
                let plan = crate::jit::plan_builder::build_model_plan_with_canonical_ir(
                    &report.model,
                    &report.canonical_ir,
                )
                .expect("build postfix plan");
                super::emit_model_value_module(&report.model, &report.canonical_ir, &plan)
            } else {
                compile_model_value_module(&report.model, &report.canonical_ir)
            }
            .expect("compile fused-kernel module");
            let executable = WasmJitExecutable::from_artifact(&report.model, &artifact)
                .expect("authenticate fused-kernel entry table");
            let stamp_jacobians = report
                .model
                .stamp_programs
                .iter()
                .map(|stamp| stamp.jacobian_programs.len())
                .collect::<Vec<_>>();
            let stamp_count = stamp_jacobians.len();
            let jacobian_count = stamp_jacobians.iter().sum::<usize>();
            let parameters = report.model.parameters.len();

            let engine = Engine::default();
            let module = Module::new(&engine, artifact.module().bytes())
                .expect("compile fused-kernel module in independent engine");
            let state_layout = crate::canonical_ir::state::CanonicalStateLayout::from_hir(
                &report.canonical_ir.hir,
            );
            // A routed model's contributions integrate their own charges in
            // records after the layout's (see `crate::row_charge`), which a
            // device sizes from the programs that address them.
            let integration = report.model.row_charges.as_ref().map_or(0, |plan| {
                (0..plan.lane_count())
                    .map(|lane| plan.lane_slot(lane) + 1)
                    .max()
                    .unwrap_or(0)
            });
            let mut context = crate::vm::VmContext::with_states(
                report.model.num_terminals,
                state_layout
                    .family_len(crate::canonical_ir::state::CanonicalStateFamily::Integration)
                    .max(integration),
            );
            context.cross_detectors.resize_with(
                state_layout
                    .family_len(crate::canonical_ir::state::CanonicalStateFamily::CrossDetector),
                Default::default,
            );
            context.timer_firings.configure(
                state_layout.family_len(crate::canonical_ir::CanonicalStateFamily::TimerEvent),
            );
            context.laplace_filters = report.model.laplace_filters.clone();
            context.zi_filters = report.model.zi_filters.clone();
            context.lookup_tables = report.model.lookup_tables.clone().into();
            context.transition_filters.resize_with(
                state_layout
                    .family_len(crate::canonical_ir::state::CanonicalStateFamily::TransitionFilter),
                Default::default,
            );
            context.slew_filters.resize_with(
                state_layout
                    .family_len(crate::canonical_ir::state::CanonicalStateFamily::SlewFilter),
                Default::default,
            );
            context.delay_buffers.resize_with(
                state_layout
                    .family_len(crate::canonical_ir::state::CanonicalStateFamily::DelayBuffer),
                Default::default,
            );
            context.variables.resize(report.model.num_variables, 0.0);
            context
                .configure_event_state_variables(&report.model.event_state_variables)
                .unwrap();
            context.configure_system_calls(&report.model.analog_system_calls, "");
            let slots =
                crate::analog_occurrences::counter_slots(&report.model, &report.canonical_ir)
                    .unwrap();
            if !slots.is_empty() {
                context.analog_occurrences = Some(Box::new(
                    crate::analog_occurrences::AnalogOccurrenceJournal::new(&slots),
                ));
            }
            context
                .configure_evaluation_inputs(
                    &report.model.evaluation_input_variables,
                    &report.model.evaluation_input_derivatives,
                    &report.model.event_state_derivatives,
                )
                .unwrap();
            let mut store =
                Store::new(&engine, super::runtime::WasmJitRuntimeSession::new(context));
            let memory = Memory::new(&mut store, MemoryType::new(1, None))
                .expect("allocate imported primary memory");
            let mut linker = Linker::new(&engine);
            linker
                .define(WASM_JIT_IMPORT_MODULE, WASM_JIT_MEMORY_IMPORT, memory)
                .expect("define memory import");
            let variable_count = report.model.num_variables;
            assert!(
                Self::VARIABLES as usize + variable_count * 8 <= Self::PROGRAM_ACTIVE as usize,
                "fixture variable storage overlaps the activation region"
            );
            linker
                .func_wrap(
                    WASM_JIT_IMPORT_MODULE,
                    super::codegen::WASM_JIT_EVAL_HELPER_IMPORT,
                    move |mut caller: wasmi::Caller<'_, super::runtime::WasmJitRuntimeSession>,
                          frame_offset: i32,
                          opcode: i32,
                          aux0: i32,
                          aux1: i32,
                          aux2: i64,
                          operand0: f64,
                          operand1: f64,
                          operand2: f64,
                          operand3: f64,
                          operand4: f64|
                          -> f64 {
                        let variables = if super::runtime::helper_reads_variables(opcode) {
                            memory.data(&caller)[Self::VARIABLES as usize
                                ..Self::VARIABLES as usize + variable_count * 8]
                                .chunks_exact(8)
                                .map(|bytes| f64::from_le_bytes(bytes.try_into().unwrap()))
                                .collect::<Vec<_>>()
                        } else {
                            Vec::new()
                        };
                        super::runtime::evaluate_helper_with_session(
                            opcode,
                            aux0,
                            aux1,
                            aux2,
                            [operand0, operand1, operand2, operand3, operand4],
                            &variables,
                            Some(caller.data_mut()),
                        )
                        .unwrap_or_else(|_| {
                            // Match the primary Wasm runtime's helper failure contract.
                            memory
                                .write(
                                    &mut caller,
                                    frame_offset as usize
                                        + super::abi::FRAME_ERROR_STATUS_OFFSET as usize,
                                    &super::WASM_JIT_STATUS_RUNTIME_ERROR.to_le_bytes(),
                                )
                                .expect("write helper failure status");
                            0.0
                        })
                    },
                )
                .expect("define helper import");
            super::codegen::define_test_math_imports_with_session(&mut linker, memory, |session| {
                Some(session)
            });
            let instance = linker
                .instantiate_and_start(&mut store, &module)
                .expect("instantiate fused-kernel module");

            let pair_len = (report.model.num_terminals + 1) * (report.model.num_terminals + 1);
            let mut frame = vec![0_u8; WASM_JIT_MAX_EVAL_FRAME_BYTES as usize];
            {
                let mut write = |offset: u64, value: u32| {
                    let offset = offset as usize;
                    frame[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
                };
                write(FRAME_MAGIC_OFFSET, WASM_JIT_FRAME_MAGIC);
                write(FRAME_ABI_VERSION_OFFSET, WASM_JIT_ABI_VERSION);
                write(FRAME_BYTE_LEN_OFFSET, WASM_JIT_MAX_EVAL_FRAME_BYTES);
                write(FRAME_PARAMETERS_PTR_OFFSET, Self::PARAMETERS);
                write(FRAME_PARAMETERS_LEN_OFFSET, parameters as u32);
                write(FRAME_TERMINAL_VOLTAGES_PTR_OFFSET, Self::VOLTAGES);
                write(
                    FRAME_TERMINAL_VOLTAGES_LEN_OFFSET,
                    report.model.num_terminals as u32,
                );
                write(
                    FRAME_EVALUATION_STATE_INPUTS_PTR_OFFSET,
                    Self::EVALUATION_INPUTS,
                );
                write(
                    FRAME_EVALUATION_STATE_INPUTS_LEN_OFFSET,
                    report.model.event_state_variables.len() as u32,
                );
                assert!(
                    Self::EVALUATION_INPUTS as usize + report.model.event_state_variables.len() * 8
                        <= Self::PRELUDE_SLOTS as usize
                );
                write(FRAME_VARIABLES_PTR_OFFSET, Self::VARIABLES);
                write(
                    FRAME_VARIABLES_LEN_OFFSET,
                    report.model.num_variables as u32,
                );
                write(FRAME_PROGRAM_ACTIVE_PTR_OFFSET, Self::PROGRAM_ACTIVE);
                write(FRAME_PROGRAM_ACTIVE_LEN_OFFSET, stamp_count as u32);
                write(FRAME_PRIOR_CURRENTS_PTR_OFFSET, Self::SEQUENTIAL_CURRENTS);
                write(FRAME_PRIOR_CURRENTS_LEN_OFFSET, stamp_count as u32);
                write(FRAME_CURRENTS_PTR_OFFSET, Self::PAIR_CURRENTS);
                write(FRAME_CURRENTS_LEN_OFFSET, pair_len as u32);
                write(FRAME_JACOBIANS_PTR_OFFSET, Self::JACOBIANS);
                write(FRAME_JACOBIANS_LEN_OFFSET, jacobian_count as u32);
                let prelude_slots = artifact.prelude_slots();
                assert!(
                    Self::PRELUDE_SLOTS as usize + prelude_slots * size_of::<f64>() <= 64 * 1024,
                    "this model publishes {prelude_slots} prelude slots, past the harness's \
                     one page of linear memory"
                );
                write(FRAME_PRELUDE_SLOTS_PTR_OFFSET, Self::PRELUDE_SLOTS);
                write(FRAME_PRELUDE_SLOTS_LEN_OFFSET, prelude_slots as u32);
            }

            Self {
                artifact,
                executable,
                store,
                memory,
                linker,
                instance,
                frame,
                stamp_jacobians,
                parameters,
                event_state_variables: report.model.event_state_variables.clone(),
            }
        }

        /// Publish the prelude.
        ///
        /// The browser worker runs this once between the assignment pass and
        /// the first value export, and a fused kernel runs it for itself — so a
        /// test that calls a value export directly has to, or the export reads
        /// the zero its slot was seeded with. A plan without a prelude exports
        /// none and this does nothing.
        fn call_prelude(&mut self) {
            let Some(export) = self.artifact.prelude_export().map(str::to_owned) else {
                return;
            };
            assert_eq!(
                self.call(&export),
                0,
                "the prelude publishes without trapping"
            );
        }

        /// The assignment pass if the module has one, exactly as the driver
        /// calls it. A CFG plan roots the pass on what its entries read, and
        /// entries that read prelude slots root nothing, so a module can have
        /// no pass at all and still be whole.
        fn call_assignments(&mut self) {
            let inputs = self
                .store
                .data()
                .context()
                .evaluation_state_inputs()
                .to_vec();
            for (slot, value) in inputs.into_iter().enumerate() {
                self.write_f64(Self::EVALUATION_INPUTS as usize + slot * 8, value);
            }
            let Some(export) = self.artifact.assignment_export().map(str::to_owned) else {
                return;
            };
            assert_eq!(
                self.call(&export),
                0,
                "the assignment pass publishes without trapping"
            );
        }

        fn stamp_count(&self) -> usize {
            self.stamp_jacobians.len()
        }

        fn jacobian_count(&self) -> usize {
            self.stamp_jacobians.iter().sum()
        }

        /// First flat Jacobian slot belonging to `stamp`, the same running base
        /// the device uses to read the array back.
        fn jacobian_base(&self, stamp: usize) -> usize {
            self.stamp_jacobians[..stamp].iter().sum()
        }

        /// Restore the frame, the inputs, and every output array.
        fn reset(&mut self) {
            use std::mem::size_of;

            let stamp_count = self.stamp_count();
            let jacobian_count = self.jacobian_count();
            self.memory
                .write(&mut self.store, 0, &self.frame)
                .expect("write frame");
            for index in 0..self.parameters {
                self.write_f64(Self::PARAMETERS as usize + index * size_of::<f64>(), 3.0);
            }
            for (index, value) in [4.0_f64.ln(), 0.0, 0.75].into_iter().enumerate() {
                self.write_f64(Self::VOLTAGES as usize + index * size_of::<f64>(), value);
            }
            self.memory
                .write(
                    &mut self.store,
                    Self::PROGRAM_ACTIVE as usize,
                    &vec![1_u8; stamp_count],
                )
                .expect("write activation");
            self.memory
                .write(
                    &mut self.store,
                    Self::SEQUENTIAL_CURRENTS as usize,
                    &vec![0_u8; stamp_count * size_of::<f64>()],
                )
                .expect("clear contributions");
            self.memory
                .write(
                    &mut self.store,
                    Self::JACOBIANS as usize,
                    &vec![0_u8; jacobian_count * size_of::<f64>()],
                )
                .expect("clear Jacobians");
        }

        fn deactivate_every_stamp(&mut self) {
            let stamp_count = self.stamp_count();
            self.memory
                .write(
                    &mut self.store,
                    Self::PROGRAM_ACTIVE as usize,
                    &vec![0_u8; stamp_count],
                )
                .expect("deactivate every stamp");
        }

        /// Overwrite one frame field in linear memory, after [`Self::reset`]
        /// has written the frame there.
        fn poke_frame_u32(&mut self, offset: u64, value: u32) {
            self.memory
                .write(&mut self.store, offset as usize, &value.to_le_bytes())
                .expect("write frame field");
        }

        fn write_f64(&mut self, offset: usize, value: f64) {
            self.memory
                .write(&mut self.store, offset, &value.to_le_bytes())
                .expect("write f64");
        }

        fn read_i32(&self, offset: usize) -> i32 {
            let raw = self
                .memory
                .data(&self.store)
                .get(offset..offset + std::mem::size_of::<i32>())
                .expect("read i32");
            i32::from_le_bytes(raw.try_into().unwrap())
        }

        fn read_f64(&self, offset: usize) -> f64 {
            let raw = self
                .memory
                .data(&self.store)
                .get(offset..offset + std::mem::size_of::<f64>())
                .expect("read f64");
            f64::from_le_bytes(raw.try_into().unwrap())
        }

        /// Call an export with frame offset zero, returning its status.
        fn call(&mut self, export: &str) -> i32 {
            let entry = self
                .instance
                .get_typed_func::<i32, i32>(&self.store, export)
                .expect("resolve export");
            entry.call(&mut self.store, 0).expect("call export")
        }

        /// Install the module publishing the named variables, over this
        /// harness's memory and helpers, in the model module's place.
        fn install_observation(&mut self, observation: &super::observation::WasmJitObservation) {
            let module = wasmi::Module::new(self.store.engine(), observation.module())
                .expect("compile observation module in independent engine");
            self.instance = self
                .linker
                .instantiate_and_start(&mut self.store, &module)
                .expect("instantiate observation module");
        }

        fn stamp_value_export(&self, stamp: usize) -> String {
            self.executable
                .export(WasmJitExecutableEntry::StampValue(stamp))
                .expect("stamp value export")
                .to_owned()
        }

        fn jacobian_export(&self, stamp: usize, entry: usize) -> String {
            self.executable
                .export(WasmJitExecutableEntry::Jacobian { stamp, entry })
                .expect("Jacobian export")
                .to_owned()
        }
    }

    #[test]
    fn generated_assignment_records_one_occurrence_per_timer_trial() {
        let source = "module wakes(p); inout p; electrical p; real sample; integer seen;
                      initial seen=0; always @(sample) seen=seen+1;
                      analog begin @(timer(1.0)) sample=0.5; I(p)<+V(p); end endmodule";
        let options = || CompilerOptions {
            enable_ams: true,
            ..Default::default()
        };
        let report = VerilogACompiler::new(options())
            .compile_runtime(source, None)
            .unwrap();
        let slots =
            crate::analog_occurrences::counter_slots(&report.model, &report.canonical_ir).unwrap();
        assert_eq!(slots.len(), 1);
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_options(source, "wakes", postfix, options());
            let kernel = harness
                .artifact
                .evaluation_kernel_export()
                .unwrap()
                .to_owned();
            for attempt in 0..2 {
                // The first pass solves the incoming state and records
                // timer eligibility. Only its deferred replay publishes.
                for deferred in [false, true] {
                    harness.reset();
                    let ctx = harness.store.data_mut().context_mut();
                    ctx.analysis_type = 2;
                    ctx.time = 1.0;
                    ctx.set_timestep(1.0);
                    if deferred {
                        ctx.start_event_pass();
                    } else {
                        ctx.preview_explicit_events(false);
                    }
                    ctx.begin_stateful_evaluation();
                    // The worker lends the VM's variable array to the kernel.
                    // Wasmi owns separate memory. Restore each trial's accepted
                    // variables there too, including the counter's origin.
                    let variables = ctx.variables.to_vec();
                    for (slot, value) in variables.into_iter().enumerate() {
                        harness.write_f64(FusedKernelHarness::VARIABLES as usize + slot * 8, value);
                    }
                    harness.write_f64(super::abi::FRAME_TIME_OFFSET as usize, 1.0);
                    assert_eq!(
                        harness.call(&kernel),
                        0,
                        "postfix={postfix}, attempt={attempt}: {:?}",
                        harness.store.data_mut().take_error()
                    );
                    let ctx = harness.store.data_mut().context_mut();
                    if !deferred {
                        assert!(ctx.deferred_an_event());
                        assert!(
                            ctx.analog_occurrences
                                .as_ref()
                                .unwrap()
                                .records()
                                .unwrap()
                                .is_empty()
                        );
                    }
                }
                let ctx = harness.store.data_mut().context_mut();
                let events = ctx.analog_occurrences.as_ref().unwrap().records().unwrap();
                assert_eq!(events.len(), 1, "postfix={postfix}");
                assert_eq!(events[0].variable, slots[0]);
                assert_eq!(events[0].counter, 1);
                ctx.discard_trial_candidate();
                assert!(
                    ctx.analog_occurrences
                        .as_ref()
                        .unwrap()
                        .records()
                        .unwrap()
                        .is_empty()
                );
            }
        }
    }

    #[test]
    fn dynamic_packed_wasm_reads_agree_in_both_plans() {
        let source = r#"module packed_wasm(p,n,c); inout p,n,c; electrical p,n,c;
            reg [0:29] data[-1:0];
            initial begin data[-1]=30'bz; data[0]=30'bx; data[0][14]=1; end
            analog I(c)<+data[V(n)][V(p)];
            endmodule"#;
        let options = || CompilerOptions {
            enable_ams: true,
            ..Default::default()
        };
        let report = VerilogACompiler::new(options())
            .compile_runtime(source, None)
            .unwrap();
        let hir = &report.canonical_ir.hir;
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_options(
                source,
                "packed_wasm",
                postfix,
                options(),
            );
            let kernel = harness
                .artifact
                .evaluation_kernel_export()
                .unwrap()
                .to_owned();
            for (word, bit, encoded, expected) in [
                (0.0, 14.0, 32769.0, Some(1.0)),
                (0.0, 14.0, 32768.0, Some(0.0)),
                (0.0, 14.0, 0.0, None),
                (-1.0, 14.0, 32769.0, None),
                (0.0, 15.0, 32769.0, None),
                (0.0, 30.0, 32769.0, None),
                (1.0, 14.0, 32769.0, None),
                (0.0, 14.0, 32769.5, None),
                (0.0, 14.0, ((1u64 << 30) as f64) + 32769.0, None),
            ] {
                harness.reset();
                harness.store.data_mut().take_error();
                for [value, valid] in &hir.discrete_inputs {
                    let selection = hir
                        .discrete_selections
                        .iter()
                        .find(|s| s.value == *value)
                        .unwrap();
                    let selected = selection.signal == "data[0]" && selection.lsb == 15;
                    for (slot, sample) in [
                        (usize::from(*value), if selected { encoded } else { 0.0 }),
                        (usize::from(*valid), 1.0),
                    ] {
                        harness
                            .store
                            .data_mut()
                            .context_mut()
                            .sample_discrete_state(slot, sample)
                            .unwrap();
                        harness
                            .write_f64(FusedKernelHarness::VARIABLES as usize + slot * 8, sample);
                    }
                }
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .begin_stateful_evaluation();
                let inputs = harness
                    .store
                    .data()
                    .context()
                    .evaluation_state_inputs()
                    .to_vec();
                for (slot, sample) in inputs.into_iter().enumerate() {
                    harness.write_f64(
                        FusedKernelHarness::EVALUATION_INPUTS as usize + slot * 8,
                        sample,
                    );
                }
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, bit);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, word);
                harness.write_f64(FusedKernelHarness::SEQUENTIAL_CURRENTS as usize, 99.0);
                let status = harness.call(&kernel);
                let published = harness.read_f64(FusedKernelHarness::SEQUENTIAL_CURRENTS as usize);
                match expected {
                    Some(value) => {
                        assert_eq!(status, 0, "postfix={postfix}, {word}[{bit}]");
                        assert_eq!(published, value);
                    }
                    None => assert_ne!(
                        status, 0,
                        "postfix={postfix}, {word}[{bit}], encoded={encoded}"
                    ),
                }
            }
        }
    }

    #[test]
    fn qualification_covers_the_prelude_and_noise_programs_in_the_module() {
        let source = r#"module dev(p, n); inout p, n; electrical p, n; real k;
            analog begin
                k = 2.0 + V(p, n);
                I(p, n) <+ V(p, n) + k*k*white_noise(3.0*abs(V(p, n)) + 1.0, "source");
            end
        endmodule"#;
        let report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        let summary = qualify_model_plan(&report.model, &report.canonical_ir).unwrap();
        let module = compile_model_value_module(&report.model, &report.canonical_ir).unwrap();
        assert!(module.prelude_export().is_some());
        assert!(module.noise_replay_export().is_some());
        assert!(matches!(
            module.noise_metadata(),
            super::WasmJitNoiseMetadata::Compiled { .. }
        ));
        let assignments = module
            .entries()
            .iter()
            .filter(|entry| matches!(entry.role(), WasmJitValueRole::Assignment { .. }))
            .count();
        assert_eq!(summary.assignment_programs(), assignments);
        assert_eq!(
            summary.entry_programs(),
            module.entries().len() - assignments
        );
    }

    /// The browser module carries everything a noise analysis runs: the
    /// replay, a gain per injection, and the grouped-noise metadata, which
    /// publishes past the module's own variables into room the caller makes.
    #[test]
    fn wasm_noise_entries_measure_the_gain_and_the_metadata() {
        use super::abi::{FRAME_RESULT_OFFSET, FRAME_VARIABLES_LEN_OFFSET};
        let source = r#"`include "disciplines.vams"
            module gained(p,n); inout p,n; electrical p,n; real k;
            analog begin k = 2.0 + V(p,n);
                I(p,n) <+ V(p,n) + k*k*white_noise(3.0*abs(V(p,n)) + 1.0, "source"); end
            endmodule"#;
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "gained", postfix);
            let gain = harness
                .executable
                .export(WasmJitExecutableEntry::NoiseGain {
                    source: 0,
                    injection: 0,
                })
                .expect("gain export")
                .to_owned();
            let metadata = match harness.artifact.noise_metadata().clone() {
                super::WasmJitNoiseMetadata::Compiled { export, outputs } => {
                    Some((export, outputs))
                }
                // The postfix plan is a contract-test route that lowers no
                // canonical function; production plans carry the metadata.
                super::WasmJitNoiseMetadata::Absent if postfix => None,
                other => panic!("postfix={postfix}: metadata {other:?}"),
            };
            let replay = harness.artifact.noise_replay_export().map(str::to_owned);
            let offset = FRAME_VARIABLES_LEN_OFFSET as usize;
            let variables =
                u32::from_le_bytes(harness.frame[offset..offset + 4].try_into().unwrap()) as usize;
            for voltage in [-0.5_f64, 1.5] {
                harness.reset();
                if let Some((_, outputs)) = &metadata {
                    harness
                        .poke_frame_u32(FRAME_VARIABLES_LEN_OFFSET, (variables + outputs) as u32);
                }
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                harness.call_assignments();
                harness.call_prelude();
                if let Some(replay) = &replay {
                    assert_eq!(harness.call(replay), 0, "postfix={postfix}");
                }
                assert_eq!(harness.call(&gain), 0, "postfix={postfix}");
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    (2.0 + voltage).powi(2),
                    "postfix={postfix} at {voltage} V"
                );
                let Some((export, _)) = &metadata else {
                    continue;
                };
                assert_eq!(harness.call(export), 0, "at {voltage} V");
                let output = |position: usize| {
                    harness.read_f64(
                        FusedKernelHarness::VARIABLES as usize + (variables + position) * 8,
                    )
                };
                assert_eq!(output(0), 1.0, "active at {voltage} V");
                assert_eq!(output(1), 3.0 * voltage.abs() + 1.0, "power at {voltage} V");
            }
        }
    }

    #[test]
    fn wasm_noise_gain_reuses_distinct_saved_values() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::codegen::Instruction::{
            Add, LoadLocal, Mul, PushConst, PushVoltage, StoreLocal, Sub,
        };

        let source = r#"module saved(p,n); inout p,n; electrical p,n;
            analog I(p,n)<+V(p,n)+4294967296.0*(V(p,n)-0.25)*(V(p,n)+0.25)
                *white_noise(3.0,"source"); endmodule"#;
        let mut report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        // Store the voltage and offset separately, then double the product 32 times.
        let gain = &mut report.model.noise_sources[0].injections[0].gain_program;
        gain.instructions = vec![
            PushVoltage(0, 1),
            StoreLocal(0),
            LoadLocal(0),
            PushConst(0.25),
            StoreLocal(1),
            LoadLocal(1),
            Sub,
            LoadLocal(0),
            LoadLocal(1),
            Add,
            Mul,
        ];
        for slot in 2..34 {
            gain.instructions
                .extend([StoreLocal(slot), LoadLocal(slot), LoadLocal(slot), Add]);
        }
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_report(&report, postfix);
            let export = harness
                .executable
                .export(WasmJitExecutableEntry::NoiseGain {
                    source: 0,
                    injection: 0,
                })
                .unwrap()
                .to_owned();
            for bias in [-0.5, 0.0, 0.25, 0.75] {
                harness.reset();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, bias);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                assert_eq!(harness.call(&export), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    4294967296.0 * (bias - 0.25) * (bias + 0.25)
                );
            }
        }
    }

    /// A gain the backend cannot lower refuses the module's noise, not the
    /// module: the browser module is still emitted and installs, with no gain
    /// export, and carries the refusal a noise analysis reports. The compiler
    /// never emits such a gain, so one is doctored in: a voltage of a node the
    /// module does not have.
    #[test]
    fn wasm_an_uncompilable_noise_gain_refuses_only_noise() {
        let source = r#"`include "disciplines.vams"
            module refused(p,n); inout p,n; electrical p,n;
            analog begin I(p,n) <+ V(p,n) + V(p,n)*white_noise(1.0, "source"); end
            endmodule"#;
        let mut report = VerilogACompiler::default()
            .compile_runtime(source, Some("refused"))
            .expect("compile");
        report.model.noise_sources[0].injections[0]
            .gain_program
            .instructions = vec![crate::codegen::Instruction::PushVoltage(99, 98)];
        let artifact = compile_model_value_module(&report.model, &report.canonical_ir)
            .expect("the module is emitted without the gain");
        assert!(artifact.noise_refused().is_some());
        assert!(
            !artifact
                .entries()
                .iter()
                .any(|entry| matches!(entry.role(), WasmJitValueRole::NoiseGain { .. }))
        );
        WasmJitExecutable::from_artifact(&report.model, &artifact).expect("the module installs");
    }

    #[test]
    fn wasm_indexed_noise_shadows_use_the_grouped_noise_entries() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = r#"module indexed_noise(p,n); inout p,n; electrical p,n;
            real values[0:1]; integer index;
            analog begin index=V(p,n)>0.0; values[index]=white_noise(1.0+index,"source");
                I(p,n)<+V(p,n)+(2.0+index)*values[index]; end endmodule"#;
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "indexed_noise", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let psd = harness
                .executable
                .export(WasmJitExecutableEntry::NoisePsd(0))
                .expect("PSD export")
                .to_owned();
            for voltage in [-1.0_f64, 1.0, -1.0] {
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0);
                assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), voltage);
                assert_eq!(harness.call(&psd), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    if voltage > 0.0 { 2.0 } else { 1.0 }
                );
            }
        }
    }

    #[test]
    fn wasm_canonical_indexed_arrays_preserve_higher_derivatives() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = "module indexed(p,n); inout p,n; electrical p,n;
            parameter real slot=-0.5; real a[-1:1]; integer k;
            analog begin a[slot]=pow(V(p,n),4);
                for(k=0;k<3;k=k+1) a[slot]=ddx(a[slot],V(p,n));
                I(p,n)<+a[slot]; end endmodule";
        let mut harness = FusedKernelHarness::for_source(source, "indexed");
        harness.reset();
        harness.write_f64(FusedKernelHarness::PARAMETERS as usize, -0.5);
        let value = harness.stamp_value_export(0);
        let jacobian = harness.jacobian_export(0, 0);
        for voltage in [-0.75_f64, 0.0, 1.25] {
            harness
                .store
                .data_mut()
                .context_mut()
                .begin_stateful_evaluation();
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
            harness.call_assignments();
            harness.call_prelude();
            assert_eq!(harness.call(&value), 0);
            assert!(
                (harness.read_f64(FRAME_RESULT_OFFSET as usize) - 24.0 * voltage).abs() < 1e-12
            );
            assert_eq!(harness.call(&jacobian), 0);
            assert!((harness.read_f64(FRAME_RESULT_OFFSET as usize) - 24.0).abs() < 1e-12);
        }
    }

    /// `$vt` and `$vt(T)` read the frame's k/q, the pair the run's dialect
    /// gives Verilog-A, on both plans: Xyce's here, where the module once
    /// compiled CODATA 2018's in.
    #[test]
    fn wasm_vt_reads_the_frames_pair() {
        use super::abi::{
            FRAME_RESULT_OFFSET, FRAME_TEMPERATURE_OFFSET, FRAME_THERMAL_VOLTAGE_PER_KELVIN_OFFSET,
        };
        let source = "module vt_frame(p,n); inout p,n; electrical p,n;
            analog I(p,n) <+ V(p,n) * $vt + $vt(400.0); endmodule";
        let xyce = 1.3806226e-23 / 1.6021918e-19;
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "vt_frame", postfix);
            harness.reset();
            harness.write_f64(FRAME_TEMPERATURE_OFFSET as usize, 300.15);
            harness.write_f64(FRAME_THERMAL_VOLTAGE_PER_KELVIN_OFFSET as usize, xyce);
            harness
                .store
                .data_mut()
                .context_mut()
                .begin_stateful_evaluation();
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 2.0);
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
            harness.call_assignments();
            harness.call_prelude();
            let value = harness.stamp_value_export(0);
            assert_eq!(harness.call(&value), 0);
            let expected = 2.0 * (300.15 * xyce) + 400.0 * xyce;
            let got = harness.read_f64(FRAME_RESULT_OFFSET as usize);
            assert!(
                (got - expected).abs() <= 1e-15 * expected,
                "postfix={postfix}: {got:e} against Xyce's {expected:e}"
            );
        }
    }

    /// Verilog-AMS LRM 2.4 section 4.3.2: `log` is the decimal logarithm, in
    /// the value and each derivative order, on both plans.
    #[test]
    fn wasm_log_is_the_decimal_logarithm() {
        use super::abi::FRAME_RESULT_OFFSET;
        let (x, l) = (100.0_f64, std::f64::consts::LN_10);
        for (expression, value, slope) in [
            ("log(V(p,n))", x.log10(), 1.0 / (x * l)),
            ("ddx(log(V(p,n)),V(p,n))", 1.0 / (x * l), -1.0 / (x * x * l)),
            (
                "ddx(ddx(log(V(p,n)),V(p,n)),V(p,n))",
                -1.0 / (x * x * l),
                2.0 / (x * x * x * l),
            ),
        ] {
            let source = format!(
                "module decimal_log(p,n); inout p,n; electrical p,n; analog I(p,n)<+{expression}; endmodule"
            );
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "decimal_log", postfix);
                harness.reset();
                let value_export = harness.stamp_value_export(0);
                let jacobian = harness.jacobian_export(0, 0);
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, x);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                harness.call_assignments();
                harness.call_prelude();
                for (export, expected) in [(&value_export, value), (&jacobian, slope)] {
                    assert_eq!(harness.call(export), 0);
                    let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                    assert!(
                        (actual / expected - 1.0).abs() <= 4.0 * f64::EPSILON,
                        "{expression}, postfix={postfix}, {export}: expected {expected}, got {actual}"
                    );
                }
                if expression.starts_with("log") {
                    assert_eq!(harness.call(&value_export), 0);
                    assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 2.0);
                }
            }
        }
    }

    #[test]
    fn wasm_retained_inputs_preserve_values_and_derivatives_in_both_plans() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = "module retained(p,n); inout p,n; electrical p,n; real held,seen;
            analog begin seen=held; held=2*V(p,n); I(p,n)<+(held+seen+0.001)*V(p,n); end endmodule";
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "retained", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            let mut accepted = 0.0;
            for voltage in [0.5_f64, -0.25, 0.75] {
                let checkpoint = harness.store.data().context().clone();
                for (trial, restore) in [(1.25_f64, false), (voltage, false), (voltage, true)] {
                    let context = harness.store.data_mut().context_mut();
                    if restore {
                        context.clone_from(&checkpoint);
                    }
                    context.begin_stateful_evaluation();
                    let inputs = context.variables.clone();
                    for (slot, input) in inputs.iter().copied().enumerate() {
                        harness.write_f64(FusedKernelHarness::VARIABLES as usize + slot * 8, input);
                    }
                    if !harness.executable.publishes_observable_variables() {
                        harness.write_f64(FusedKernelHarness::VARIABLES as usize + 8, f64::NAN);
                    }
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, trial);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                    harness.call_assignments();
                    harness.call_prelude();
                    for _ in 0..2 {
                        assert_eq!(harness.call(&value), 0);
                        let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        let expected = (accepted + 2.0 * trial + 0.001) * trial;
                        assert!(
                            (actual - expected).abs() < 1e-12,
                            "postfix={postfix}: {actual} != {expected}"
                        );
                        assert_eq!(harness.call(&jacobian), 0);
                        let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        let expected = accepted + 4.0 * trial + 0.001;
                        assert!(
                            (actual - expected).abs() < 1e-12,
                            "postfix={postfix}: {actual} != {expected}"
                        );
                    }
                    assert_eq!(
                        harness.read_f64(FusedKernelHarness::VARIABLES as usize),
                        2.0 * trial
                    );
                    if harness.executable.publishes_observable_variables() {
                        assert_eq!(
                            harness.read_f64(FusedKernelHarness::VARIABLES as usize + 8),
                            accepted
                        );
                    } else {
                        // The CFG publishes retained candidates in its prelude;
                        // non-state reporting values are filled by readback.
                        assert!(!postfix);
                        assert!(
                            harness
                                .read_f64(FusedKernelHarness::VARIABLES as usize + 8)
                                .is_nan()
                        );
                    }
                    let candidate = (0..inputs.len())
                        .map(|slot| {
                            harness.read_f64(FusedKernelHarness::VARIABLES as usize + slot * 8)
                        })
                        .collect::<Vec<_>>();
                    harness.store.data_mut().context_mut().variables = candidate.into();
                }
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .advance_state()
                    .unwrap();
                accepted = 2.0 * voltage;
            }
        }
    }

    /// A right-nested `?:` chain has no length limit: every arm of ivtest's
    /// `br_gh330` shape, a 512-arm chain, and its last else-branch, selected
    /// through emitted WebAssembly in both plans.
    #[test]
    fn wasm_every_arm_of_a_512_arm_conditional_chain_is_selected() {
        use super::abi::FRAME_RESULT_OFFSET;
        let arms = (0..512)
            .map(|i| format!("x < {i}.5 ? {i}.0 : "))
            .collect::<String>();
        let source = format!(
            "module chain(p, n); inout p, n; electrical p, n; real x;\n\
             analog begin x = V(p, n);\nI(p, n) <+ {arms}-1.0;\nend\nendmodule\n"
        );
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(&source, "chain", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            for selected in 0..=512_u32 {
                let context = harness.store.data_mut().context_mut();
                context.begin_stateful_evaluation();
                let inputs = context.variables.clone();
                for (slot, input) in inputs.iter().copied().enumerate() {
                    harness.write_f64(FusedKernelHarness::VARIABLES as usize + slot * 8, input);
                }
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, f64::from(selected));
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0, "postfix={postfix}, V = {selected}");
                let expected = if selected == 512 {
                    -1.0
                } else {
                    f64::from(selected)
                };
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    expected,
                    "postfix={postfix}, V = {selected}"
                );
            }
        }
    }

    /// The counter and sample-and-hold of the route parity row
    /// `retained_counter_and_hold_agree_across_lowerings_and_rejected_trials`,
    /// through emitted WebAssembly in both plans: every evaluation computes its
    /// candidate from the last accepted values, so a rejected trial that
    /// crossed the threshold leaves no trace in what is accepted next.
    #[test]
    fn wasm_retained_counter_and_hold_start_every_trial_from_accepted_values() {
        let source = "module retained_counter(sense,out); inout sense,out; electrical sense,out;
            real points,changes,was_above,above,held;
            analog begin points=points+1; above=V(sense)>0.5;
            if (above!=was_above) changes=changes+1; was_above=above;
            if (above) held=V(sense);
            I(out)<+points+10.0*changes+100.0*held+1.0e-3*V(out); end endmodule";
        // Storage order: points, changes, was_above, above, held. `above` is
        // assigned before every read, so it is not retained.
        const RETAINED: [usize; 4] = [0, 1, 2, 4];
        let evaluate = |[points, changes, was_above, held]: [f64; 4], sense: f64| {
            let above = if sense > 0.5 { 1.0 } else { 0.0 };
            [
                points + 1.0,
                changes + if above != was_above { 1.0 } else { 0.0 },
                above,
                if above != 0.0 { sense } else { held },
            ]
        };
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "retained_counter", postfix);
            harness.reset();
            let mut accepted = [0.0; 4];
            for (sense, accept) in [
                (0.0, true),
                (0.8, false),
                (0.3, true),
                (0.9, true),
                (0.2, false),
                (0.7, true),
                (0.1, true),
                (0.95, false),
                (0.05, true),
            ] {
                let expected = evaluate(accepted, sense);
                for _ in 0..2 {
                    let context = harness.store.data_mut().context_mut();
                    context.begin_stateful_evaluation();
                    let inputs = context.variables.clone();
                    for (slot, input) in inputs.iter().copied().enumerate() {
                        harness.write_f64(FusedKernelHarness::VARIABLES as usize + slot * 8, input);
                    }
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, sense);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                    harness.call_assignments();
                    harness.call_prelude();
                    let candidate = (0..inputs.len())
                        .map(|slot| {
                            harness.read_f64(FusedKernelHarness::VARIABLES as usize + slot * 8)
                        })
                        .collect::<Vec<_>>();
                    assert_eq!(
                        RETAINED.map(|slot| candidate[slot]),
                        expected,
                        "postfix={postfix}, sense={sense}: the candidate must start from {accepted:?}"
                    );
                    harness.store.data_mut().context_mut().variables = candidate.into();
                }
                if accept {
                    harness
                        .store
                        .data_mut()
                        .context_mut()
                        .advance_state()
                        .unwrap();
                    accepted = expected;
                }
            }
            assert_eq!(accepted, [6.0, 2.0, 0.0, 0.7], "postfix={postfix}");
        }
    }

    #[test]
    fn wasm_switch_branches_preserve_ordered_retention_and_jacobians() {
        use super::abi::{
            FRAME_INTERNAL_VOLTAGES_LEN_OFFSET, FRAME_INTERNAL_VOLTAGES_PTR_OFFSET,
            FRAME_RESULT_OFFSET,
        };
        let source = "module switched(p); inout p; electrical p; real seen; analog begin
            seen=exp(V(p));
            V(p)<+2*I(p); I(p)<+5*V(p); V(p)<+3*I(p); V(p)<+4*I(p); end endmodule";
        let report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        let mut harness = FusedKernelHarness::for_source(source, "switched");
        assert!(!harness.executable.publishes_observable_variables());
        let seen = report
            .model
            .variable_names
            .iter()
            .position(|name| name == "seen")
            .unwrap();
        let seen_offset = FusedKernelHarness::VARIABLES as usize + seen * size_of::<f64>();
        harness.reset();
        harness.write_f64(seen_offset, f64::NAN);
        harness.poke_frame_u32(
            FRAME_INTERNAL_VOLTAGES_PTR_OFFSET,
            FusedKernelHarness::VOLTAGES + 8,
        );
        harness.poke_frame_u32(FRAME_INTERNAL_VOLTAGES_LEN_OFFSET, 1);
        harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 7.0);
        harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, -1.0);
        harness.call_assignments();
        harness.call_prelude();
        let stamp = report.model.stamp_programs.len() - 1;
        for (entry, jacobian) in report.model.stamp_programs[stamp]
            .jacobian_programs
            .iter()
            .enumerate()
        {
            let expected = match jacobian.col_axis {
                crate::codegen::ColumnAxis::Node(0) => -1.0,
                crate::codegen::ColumnAxis::Node(1) => -7.0,
                other => panic!("unexpected switch constraint column {other:?}"),
            };
            let export = harness.jacobian_export(stamp, entry);
            assert_eq!(harness.call(&export), 0);
            assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), expected);
        }
        let export = harness.stamp_value_export(stamp);
        assert_eq!(harness.call(&export), 0);
        assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 0.0);
        assert_eq!(report.model.switch_branch_variables.len(), 1);
        let kind_offset = FusedKernelHarness::VARIABLES as usize
            + report.model.switch_branch_variables[0] * size_of::<f64>();
        assert_eq!(
            harness.read_f64(kind_offset),
            1.0,
            "the final potential source publishes its branch kind"
        );
        assert!(
            harness.read_f64(seen_offset).is_nan(),
            "ordinary switch branches leave named readback to canonical observation"
        );
    }

    #[test]
    fn wasm_limit_function_identifiers_preserve_previous_iteration_state() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = r#"
module callback(p,n,c);
 inout p,n,c; electrical p,n,c;
 analog function real pnjlim;
  input real proposed,previous;
  input integer increment;
  pnjlim=min(proposed,previous+0.25*increment);
 endfunction
 analog I(p,n)<+$limit(V(p,n),pnjlim,1.6);
endmodule
"#;
        for typed in [false, true] {
            let source = if typed {
                source
                    .replace("pnjlim", "clip")
                    .replace("clip,1.6", "\"clip\",\"typed\",-1.0,1.6")
            } else {
                source.into()
            };
            let mut harness = FusedKernelHarness::for_source(&source, "callback");
            harness.reset();
            let export = harness.stamp_value_export(0);
            for (proposed, expected) in [(0.0, 0.0), (2.0, 0.5), (2.0, 1.0), (2.0, 1.5), (2.0, 2.0)]
            {
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .begin_stateful_evaluation();
                harness.write_f64(
                    FusedKernelHarness::VOLTAGES as usize,
                    if typed { -proposed } else { proposed },
                );
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&export), 0);
                assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), expected);
            }
        }
    }

    #[test]
    fn wasm_function_array_arguments_copy_in_and_out() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = r#"
module arrays(p, n);
 inout p, n; electrical p, n;
 real c[0:2], moved[2:0], unused; integer k;
 analog function real poly; input a, x; real a[0:2], x; integer i;
  for (i = 2; i >= 0; i = i - 1) poly = poly * x + a[i];
 endfunction
 analog function real turn; input a; output b; real a[0:2], b[0:2];
  begin b[0] = a[1]; b[1] = a[2]; b[2] = a[0]; end
 endfunction
 analog function real entry; input t, i; real t[0:2]; integer i; entry = t[i]; endfunction
 analog begin
  c[0] = V(p, n); c[1] = 2; c[2] = 3; k = V(p, n) > 1 ? 2 : 0;
  unused = turn(c, moved);
  I(p, n) <+ poly(moved, V(p, n)) + 10 * entry(c, k);
 end
endmodule
"#;
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "arrays", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            for (x, picked, slope) in [(0.5, 0.5, 10.0), (2.0, 3.0, 0.0)] {
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, x);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    2.0 + 3.0 * x + x * x * x + 10.0 * picked
                );
                assert_eq!(harness.call(&jacobian), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    3.0 + 3.0 * x * x + slope
                );
            }
        }
    }

    #[test]
    fn static_dae_wasm_edges_preserve_trajectories_and_algebraic_paths() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::VerilogAEvaluationMode as Mode;
        let source = include_str!("../../tests/fixtures/static_dae_edges.va");
        let report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        let control_entry = report.model.stamp_programs[0]
            .jacobian_programs
            .iter()
            .position(|entry| matches!(entry.col_axis, crate::codegen::ColumnAxis::Node(2)))
            .unwrap();
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "static_edges", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            let control = harness.jacobian_export(0, control_entry);
            for (time, dt, voltage, held, direct, rate_direction) in [
                (0.0, 1.0, 1.0, 2.0, 1.0, 0.0),
                (1.0, 1.0, 5.0, 3.5, 0.0, 1.0),
                (1.5, 0.5, 5.0, 4.75, 0.0, 1.0),
                (2.0, 0.5, 5.0, 6.0, 0.0, 1.0),
                (3.0, 1.0, 5.0, 12.5, 0.0, 1.0),
                (4.0, 1.0, 1.0, 12.0, 0.0, -1.0),
                (4.5, 0.5, 1.0, 10.75, 0.0, -1.0),
                (5.0, 0.5, 1.0, 9.5, 0.0, -1.0),
                (6.0, 1.0, 1.0, 2.0, 1.0, 0.0),
            ] {
                let context = harness.store.data_mut().context_mut();
                context.analysis_type = 2;
                context.time = time;
                context.set_timestep(dt);
                context.evaluation_mode = Mode::NewtonLimited;
                context.begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 16, 0.5);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0);
                assert_eq!(harness.call(&jacobian), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    4.0 + direct + if time == 0.0 { 2.0 } else { 3.0 / dt }
                );
                assert_eq!(harness.call(&control), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    rate_direction * dt
                );
                let context = harness.store.data_mut().context_mut();
                let before = format!(
                    "{:?} {:?}",
                    context.transition_filters, context.slew_filters
                );
                let states = context.state_values.clone();
                context.evaluation_mode = Mode::StaticDaeProbe;
                context.begin_stateful_evaluation();
                for (probe, rate) in [(voltage, 0.5), (voltage + 0.25, 0.25), (voltage, 0.5)] {
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, probe);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 16, rate);
                    harness.call_assignments();
                    harness.call_prelude();
                    assert_eq!(harness.call(&value), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        (4.0 + direct) * probe + held
                    );
                    assert_eq!(harness.call(&jacobian), 0);
                    assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 4.0 + direct);
                    assert_eq!(harness.call(&control), 0);
                    assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 0.0);
                    let context = harness.store.data_mut().context_mut();
                    assert_eq!(
                        format!(
                            "{:?} {:?}",
                            context.transition_filters, context.slew_filters
                        ),
                        before
                    );
                    assert_eq!(context.state_values, states);
                }
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .advance_state()
                    .unwrap();
            }
        }
    }

    #[test]
    fn wasm_delay_preserves_sub_ulp_time_and_cancellation() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = include_str!("../../tests/fixtures/precision_delay.va");
        let report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        let control_entry = report.model.stamp_programs[0]
            .jacobian_programs
            .iter()
            .position(|entry| matches!(entry.col_axis, crate::codegen::ColumnAxis::Node(2)))
            .unwrap();
        for postfix in [false, true] {
            for (delay, anchor, middle, trial, expected, direct, control) in [
                (
                    2.0_f64.powi(-80),
                    1.0,
                    Some(1.0),
                    0.0,
                    2.0_f64.powi(-79),
                    1.0,
                    2.0,
                ),
                (
                    f64::from_bits(1),
                    1.0,
                    Some(1.0),
                    0.0,
                    f64::from_bits(2),
                    1.0,
                    2.0,
                ),
                (
                    0.5_f64.next_down(),
                    0.0,
                    Some(0.0),
                    1.0,
                    2.0_f64.powi(-53),
                    2.0_f64.powi(-53),
                    -2.0,
                ),
                (
                    1.0 / 3.0,
                    2.0,
                    None,
                    -1.0,
                    -2.0_f64.powi(-54),
                    1.0 - 1.0 / 3.0,
                    3.0,
                ),
            ] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(source, "precision_delay", postfix);
                harness.reset();
                let value = harness.stamp_value_export(0);
                let jacobian = harness.jacobian_export(0, 0);
                let control_jacobian = harness.jacobian_export(0, control_entry);
                let mut samples = vec![(0.0, anchor)];
                if let Some(value) = middle {
                    samples.push((0.5, value));
                }
                samples.push((1.0, trial));
                for (time, voltage) in samples {
                    let context = harness.store.data_mut().context_mut();
                    context.analysis_type = 2;
                    context.time = time;
                    context.begin_stateful_evaluation();
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 16, delay);
                    harness.call_assignments();
                    harness.call_prelude();
                    assert_eq!(harness.call(&value), 0);
                    if time == 1.0 {
                        assert_eq!(
                            harness.read_f64(FRAME_RESULT_OFFSET as usize).to_bits(),
                            expected.to_bits()
                        );
                        assert_eq!(harness.call(&jacobian), 0);
                        assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), direct);
                        assert_eq!(harness.call(&control_jacobian), 0);
                        assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), control);
                    }
                    harness
                        .store
                        .data_mut()
                        .context_mut()
                        .advance_state()
                        .unwrap();
                }
            }
        }
    }

    #[test]
    fn static_dae_wasm_delay_retains_waveform_and_control_jacobian() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::VerilogAEvaluationMode as Mode;
        let source = include_str!("../../tests/fixtures/static_dae_delay.va");
        let report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        let control_entry = report.model.stamp_programs[0]
            .jacobian_programs
            .iter()
            .position(|entry| matches!(entry.col_axis, crate::codegen::ColumnAxis::Node(2)))
            .expect("voltage-controlled delay Jacobian column");
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "static_delayed", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            let control_jacobian = harness.jacobian_export(0, control_entry);
            for (time, voltage) in [(0.0, 1.0), (1.0, 5.0), (2.0, 9.0)] {
                let context = harness.store.data_mut().context_mut();
                context.analysis_type = 2;
                context.time = time;
                context.set_timestep(1.0);
                context.evaluation_mode = Mode::NewtonLimited;
                context.begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 16, 0.25);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0);
                assert_eq!(harness.call(&jacobian), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    if time == 0.0 { 4.0 } else { 6.5 }
                );
                assert_eq!(harness.call(&control_jacobian), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    if time == 0.0 { 0.0 } else { -4.0 }
                );
                let context = harness.store.data_mut().context_mut();
                let before = format!("{:?}", context.delay_buffers);
                let states = context.state_values.clone();
                context.evaluation_mode = Mode::StaticDaeProbe;
                context.begin_stateful_evaluation();
                for (probe, delay) in [(voltage, 0.25), (voltage + 1.0, 0.125), (voltage, 0.25)] {
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, probe);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 16, delay);
                    harness.call_assignments();
                    harness.call_prelude();
                    assert_eq!(harness.call(&value), 0);
                    let expected = 2.0 * probe
                        + if time == 0.0 {
                            2.0
                        } else {
                            2.0 * voltage - 1.0 - 4.0 * delay
                        };
                    assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), expected);
                    assert_eq!(harness.call(&jacobian), 0);
                    assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 2.0);
                    assert_eq!(harness.call(&control_jacobian), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        if time == 0.0 { 0.0 } else { -4.0 }
                    );
                    let context = harness.store.data_mut().context_mut();
                    assert_eq!(format!("{:?}", context.delay_buffers), before);
                    assert_eq!(context.state_values, states);
                }
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .advance_state()
                    .unwrap();
            }
        }
    }

    #[test]
    fn static_dae_wasm_zi_retains_samples_ramps_and_jacobians() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::VerilogAEvaluationMode as Mode;
        let source = include_str!("../../tests/fixtures/static_dae_zi.va");
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "static_sampled", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            for (time, dt, voltage, held_sum, feedthrough) in [
                (0.0, 0.125, 2.0, 1.0, 0.5),
                (0.125, 0.125, 4.0, 1.5, 0.0),
                (0.25, 0.125, 6.0, 2.0, 0.0),
                (1.0, 0.75, 4.0, 3.5, 0.5),
            ] {
                let context = harness.store.data_mut().context_mut();
                context.analysis_type = 2;
                context.time = time;
                context.set_timestep(dt);
                context.evaluation_mode = Mode::NewtonLimited;
                context.begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0);
                assert_eq!(harness.call(&jacobian), 0);
                assert!(
                    (harness.read_f64(FRAME_RESULT_OFFSET as usize)
                        - (2.0 + if time == 0.0 { 0.0 } else { 3.0 / dt } + feedthrough))
                        .abs()
                        < 1e-12
                );
                let context = harness.store.data_mut().context_mut();
                let before = format!("{:?}", context.zi_filters);
                let states = context.state_values.clone();
                context.evaluation_mode = Mode::StaticDaeProbe;
                context.begin_stateful_evaluation();
                for probe in [voltage, voltage + 1.0, voltage] {
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, probe);
                    harness.call_assignments();
                    harness.call_prelude();
                    assert_eq!(harness.call(&value), 0);
                    let current = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                    assert!(
                        (current - (2.0 * probe + held_sum)).abs() < 1e-12,
                        "postfix={postfix}, t={time}, probe={probe}: current={current}"
                    );
                    assert_eq!(harness.call(&jacobian), 0);
                    assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 2.0);
                    let context = harness.store.data_mut().context_mut();
                    assert_eq!(format!("{:?}", context.zi_filters), before);
                    assert_eq!(context.state_values, states);
                }
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .advance_state()
                    .unwrap();
            }
        }
    }

    #[test]
    fn distinct_integration_rules_wasm_preserve_weighted_derivatives_and_full_states() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::{IntegrationCoefficients as Rule, VerilogAEvaluationMode as Mode};
        let source = include_str!("../../tests/fixtures/distinct_integration_rules.va");
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "distinct_companions", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian_export = harness.jacobian_export(0, 0);
            let derivative = Rule::backward_euler(0.25).unwrap();
            let trapezoidal = Rule {
                previous_derivative_scale: 1.0,
                ..derivative
            };
            for (time, voltage, state_rule, current, jacobian, static_current) in [
                (0.0, 2.0, Rule::inactive(), 11.0, 3.0, 11.0),
                (0.5, 4.0, trapezoidal, 42.4, 14.7, 18.4),
                (1.0, 8.0, trapezoidal, 81.84, 14.7, 33.84),
                (
                    1.5,
                    16.0,
                    Rule::backward_euler(0.5).unwrap(),
                    148.0 + 23.68 / 3.0,
                    15.0 + 1.0 / 3.0,
                    52.0 + 23.68 / 3.0,
                ),
            ] {
                let context = harness.store.data_mut().context_mut();
                context.analysis_type = 2;
                context.time = time;
                context.set_timestep(if time == 0.0 { 0.0 } else { 0.5 });
                context
                    .try_set_integration_rules(
                        if time == 0.0 {
                            Rule::inactive()
                        } else {
                            derivative
                        },
                        state_rule,
                    )
                    .unwrap();
                context.evaluation_mode = Mode::NewtonLimited;
                context.begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0);
                let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                assert!(
                    (actual - current).abs() < 1e-11,
                    "postfix={postfix}, t={time}: current={actual}, expected={current}"
                );
                assert_eq!(harness.call(&jacobian_export), 0);
                let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                assert!(
                    (actual - jacobian).abs() < 1e-12,
                    "postfix={postfix}, t={time}: jacobian={actual}, expected={jacobian}"
                );
                if time != 0.0 {
                    let context = harness.store.data_mut().context_mut();
                    let filters = format!("{:?}", context.laplace_filters);
                    let states = context.state_values.clone();
                    let valid = context.state_candidate_valid.clone();
                    context.evaluation_mode = Mode::StaticDaeProbe;
                    context.begin_stateful_evaluation();
                    harness.call_assignments();
                    harness.call_prelude();
                    assert_eq!(harness.call(&value), 0);
                    assert!(
                        (harness.read_f64(FRAME_RESULT_OFFSET as usize) - static_current).abs()
                            < 1e-11
                    );
                    assert_eq!(harness.call(&jacobian_export), 0);
                    assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 2.0);
                    let context = harness.store.data_mut().context_mut();
                    assert_eq!(format!("{:?}", context.laplace_filters), filters);
                    assert_eq!(context.state_values, states);
                    assert_eq!(context.state_candidate_valid, valid);
                    context.advance_state().unwrap();
                }
            }
        }
    }

    /// The browser's kernels ask the host for every `ddt` by its slot, so a
    /// slot on Gear's rule stands beside one on the trapezoid. The numbers are
    /// those of `a_nested_ddt_takes_gears_rule_beside_one_on_the_trapezoid`.
    #[test]
    fn a_nested_ddt_on_gears_rule_reaches_the_wasm_kernels() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::{IntegrationCoefficients as Rule, VerilogAEvaluationMode as Mode};
        let source = "module nested(p, n); inout p, n; electrical p, n;\n\
             analog I(p, n) <+ ddt(ddt(V(p, n) * V(p, n))) + ddt(3.0 * V(p, n)); endmodule";
        let runtime = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, None)
            .unwrap();
        let [nested] = runtime.model.nested_derivatives() else {
            panic!("one ddt holds another's rate");
        };
        let slots = [nested.slot as usize, nested.rates[0] as usize];
        let rule = |derivative, previous, older, rate| Rule {
            active: true,
            derivative_scale: derivative,
            previous_value_scale: previous,
            older_value_scale: older,
            previous_derivative_scale: rate,
        };
        let trapezoid = rule(4.0, 4.0, 0.0, 1.0);
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "nested", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            for (time, voltage, circuit, own, current, slope) in [
                (0.0, 0.0, Rule::inactive(), None, 0.0, 0.0),
                (0.5, 2.0, rule(2.0, 2.0, 0.0, 0.0), None, 28.0, 22.0),
                (
                    1.0,
                    4.0,
                    trapezoid,
                    Some(rule(3.0, 4.0, -1.0, 0.0)),
                    76.0,
                    84.0,
                ),
                (1.5, 5.0, trapezoid, None, -176.0, 172.0),
            ] {
                let context = harness.store.data_mut().context_mut();
                context.analysis_type = 2;
                context.time = time;
                context.set_timestep(if time == 0.0 { 0.0 } else { 0.5 });
                context.try_set_integration_rules(circuit, circuit).unwrap();
                context.gear_derivatives.clear();
                if own.is_some() {
                    for slot in slots {
                        assert!(context.gear_derivatives.insert(slot));
                    }
                }
                context.gear_derivatives.set_rule(own);
                context.evaluation_mode = Mode::NewtonLimited;
                context.begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0);
                let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                assert_eq!(actual, current, "postfix={postfix}, t={time}");
                assert_eq!(harness.call(&jacobian), 0);
                let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                assert_eq!(actual, slope, "postfix={postfix}, t={time}");
                let context = harness.store.data_mut().context_mut();
                context.advance_state().unwrap();
            }
        }
    }

    #[test]
    fn static_dae_wasm_laplace_retains_candidate_and_direct_jacobian() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::VerilogAEvaluationMode as Mode;
        let source = include_str!("../../tests/fixtures/static_dae_laplace.va");
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "static_laplace", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            for (time, voltage, state) in [(0.5, 2.0, 2.0 / 3.0), (1.0, 4.0, 16.0 / 9.0)] {
                let context = harness.store.data_mut().context_mut();
                context.analysis_type = 2;
                context.time = time;
                context.set_timestep(0.5);
                context.evaluation_mode = Mode::NewtonLimited;
                context.begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0);
                assert_eq!(harness.call(&jacobian), 0);
                assert!(
                    (harness.read_f64(FRAME_RESULT_OFFSET as usize)
                        - if time == 0.5 { 11.0 / 3.0 } else { 29.0 / 3.0 })
                    .abs()
                        < 1e-12
                );
                let context = harness.store.data_mut().context_mut();
                let before = format!("{:?}", context.laplace_filters);
                let states = context.state_values.clone();
                let valid = context.state_candidate_valid.clone();
                context.evaluation_mode = Mode::StaticDaeProbe;
                context.begin_stateful_evaluation();
                for probe in [voltage, voltage + 1.0, voltage] {
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, probe);
                    harness.call_assignments();
                    harness.call_prelude();
                    assert_eq!(harness.call(&value), 0);
                    let current = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                    assert!(
                        (current - (4.0 * probe - state)).abs() < 1e-12,
                        "postfix={postfix}, t={time}: current={current}"
                    );
                    assert_eq!(harness.call(&jacobian), 0);
                    assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 4.0);
                    let context = harness.store.data_mut().context_mut();
                    assert_eq!(format!("{:?}", context.laplace_filters), before);
                    assert_eq!(context.state_values, states);
                    assert_eq!(context.state_candidate_valid, valid);
                }
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .advance_state()
                    .unwrap();
            }
        }
    }

    #[test]
    fn wasm_canonical_task_arguments_preserve_order_and_accepted_inputs() {
        use super::abi::{FRAME_ANALYSIS_MASK_OFFSET, FRAME_RESULT_OFFSET};
        use rspice_veriloga_runtime::AnalogTaskArgument;
        let source = include_str!("../../tests/fixtures/canonical_task_arguments.va");
        let mut harness = FusedKernelHarness::for_source(source, "canonical_task_arguments");
        harness.reset();
        let variable_count = harness.store.data().context().variables.len();
        let value = harness.stamp_value_export(0);
        let jacobian = harness.jacobian_export(0, 0);
        for initial in [true, false] {
            let accepted = harness
                .store
                .data()
                .context()
                .accepted_event_variables()
                .to_vec();
            for voltage in [-0.5_f64, 0.75] {
                let context = harness.store.data_mut().context_mut();
                context.analysis_initial_step = initial;
                context.begin_stateful_evaluation();
                let mask = context.analysis_query_mask();
                harness.poke_frame_u32(FRAME_ANALYSIS_MASK_OFFSET, mask);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                harness.call_assignments();
                harness.call_prelude();
                for _ in 0..2 {
                    assert_eq!(harness.call(&value), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        voltage * if initial { 1.0 } else { 2.0 }
                    );
                    assert_eq!(harness.call(&jacobian), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        if initial { 1.0 } else { 2.0 }
                    );
                }
                assert_eq!(
                    harness.store.data().context().accepted_event_variables(),
                    accepted
                );
            }
            let pending = harness
                .store
                .data()
                .context()
                .candidate_analog_tasks()
                .unwrap()
                .to_vec();
            assert_eq!(pending.len(), if initial { 4 } else { 0 });
            harness
                .store
                .data_mut()
                .context_mut()
                .begin_stateful_observation();
            harness.call_assignments();
            harness.call_prelude();
            assert_eq!(
                harness
                    .store
                    .data()
                    .context()
                    .candidate_analog_tasks()
                    .unwrap(),
                pending
            );
            let variables: Vec<f64> = (0..variable_count)
                .map(|index| harness.read_f64(FusedKernelHarness::VARIABLES as usize + index * 8))
                .collect();
            let context = harness.store.data_mut().context_mut();
            context.variables = variables.into();
            context.advance_state().unwrap();
            let levels: Vec<_> = context
                .drain_accepted_analog_tasks()
                .map(|call| {
                    let [AnalogTaskArgument::Integer(level)] = &*call.arguments else {
                        panic!("integer argument")
                    };
                    *level
                })
                .collect();
            assert_eq!(levels, if initial { vec![2, 0, 1, 2] } else { vec![] });
        }
    }

    #[test]
    fn wasm_canonical_task_only_prelude_keeps_identical_loop_calls() {
        let mut harness = FusedKernelHarness::for_source(
            "module task_only(p,n); inout p,n; electrical p,n; integer i;
             parameter integer repetitions=3;
             analog for(i=0;i<repetitions;i=i+1) begin $finish(1); $finish(1); end endmodule",
            "task_only",
        );
        assert_eq!(harness.stamp_count(), 0);
        assert!(harness.artifact.prelude_export().is_some());
        harness.reset();
        harness
            .store
            .data_mut()
            .context_mut()
            .begin_stateful_evaluation();
        harness.call_assignments();
        harness.call_prelude();
        let pending = harness
            .store
            .data()
            .context()
            .candidate_analog_tasks()
            .unwrap()
            .to_vec();
        assert_eq!(pending.len(), 6);
        assert_ne!(pending[0].site, pending[1].site);
        assert!(
            pending
                .chunks_exact(2)
                .all(|pair| { pair[0].site == pending[0].site && pair[1].site == pending[1].site })
        );
        harness
            .store
            .data_mut()
            .context_mut()
            .begin_stateful_observation();
        harness.call_assignments();
        harness.call_prelude();
        assert_eq!(
            harness
                .store
                .data()
                .context()
                .candidate_analog_tasks()
                .unwrap(),
            pending
        );
    }

    #[test]
    fn wasm_output_tasks_journal_their_numeric_operands_in_source_order() {
        use rspice_veriloga_runtime::{AnalogTaskArgument, AnalogTaskKind};
        let mut harness = FusedKernelHarness::for_source(
            "module printer(p,n); inout p,n; electrical p,n; integer k;
             analog begin k=3; $strobe(\"k=%d x=%g\", k, 2.5*k); $display(\"plain\");
             I(p,n)<+V(p,n); end endmodule",
            "printer",
        );
        harness.reset();
        harness
            .store
            .data_mut()
            .context_mut()
            .begin_stateful_evaluation();
        harness.call_assignments();
        harness.call_prelude();
        let pending = harness
            .store
            .data()
            .context()
            .candidate_analog_tasks()
            .unwrap()
            .iter()
            .map(|call| (call.kind, call.arguments.to_vec()))
            .collect::<Vec<_>>();
        assert_eq!(
            pending,
            vec![
                (
                    AnalogTaskKind::Strobe,
                    vec![AnalogTaskArgument::Real(3.0), AnalogTaskArgument::Real(7.5)]
                ),
                (AnalogTaskKind::Display, Vec::new()),
            ]
        );
    }

    #[test]
    fn wasm_control_debug_and_file_tasks_journal_their_operands() {
        use rspice_veriloga_runtime::{AnalogTaskArgument, AnalogTaskKind};
        let mut harness = FusedKernelHarness::for_source(
            "module controls(p,n); inout p,n; electrical p,n; integer k;
             analog begin k=3; $debug(\"k=%d\", k); $fdisplay(32'h8000_0002, \"e%d\", k);
             $fstrobe(1, k); $fclose(k); if (k > 2) $stop(2); $fatal(1, \"m%d\", k);
             I(p,n)<+V(p,n); end endmodule",
            "controls",
        );
        harness.reset();
        harness
            .store
            .data_mut()
            .context_mut()
            .begin_stateful_evaluation();
        harness.call_assignments();
        harness.call_prelude();
        let context = harness.store.data_mut().context_mut();
        context.advance_state().unwrap();
        let accepted = context
            .drain_accepted_analog_tasks()
            .map(|call| (call.kind, call.arguments.to_vec()))
            .collect::<Vec<_>>();
        let real = AnalogTaskArgument::Real;
        assert_eq!(
            accepted,
            vec![
                (AnalogTaskKind::Debug, vec![real(3.0)]),
                (
                    AnalogTaskKind::FileDisplay,
                    vec![real(2147483650.0), real(3.0)]
                ),
                (AnalogTaskKind::FileStrobe, vec![real(1.0), real(3.0)]),
                (AnalogTaskKind::FileClose, vec![real(3.0)]),
                (AnalogTaskKind::Stop, vec![real(2.0)]),
                (AnalogTaskKind::Fatal, vec![real(1.0), real(3.0)]),
            ]
        );
    }

    #[test]
    fn wasm_system_functions_draw_what_the_interpreter_draws() {
        use rspice_veriloga_runtime::random;
        let source = "module draws(p,n); inout p,n; electrical p,n; integer seed, r, b; real g;
             analog begin r = $random(seed); g = $rdist_normal(seed, 1.0, 0.5) + $arandom(5);
             b = $realtobits(-2.75e-3); I(p,n)<+V(p,n); end endmodule";
        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, Some("draws"))
            .unwrap();
        let slot = |name: &str| {
            report
                .model
                .variable_names
                .iter()
                .position(|v| v == name)
                .unwrap()
        };
        let mut harness = FusedKernelHarness::for_source(source, "draws");
        harness.reset();
        let context = harness.store.data_mut().context_mut();
        context.variables[slot("seed")] = 42.0;
        context.commit_initialization().unwrap();
        let (mut seed, mut internal) = (42, 5);
        for _ in 0..2 {
            let r = random::random(&mut seed);
            let g = random::rdist_normal(&mut seed, 1.0, 0.5)
                + f64::from(random::random(&mut internal));
            // Two Newton evaluations of one point draw the same values.
            for _ in 0..2 {
                let context = harness.store.data_mut().context_mut();
                context.begin_stateful_evaluation();
                let variables = context.variables.to_vec();
                for (index, value) in variables.into_iter().enumerate() {
                    harness.write_f64(FusedKernelHarness::VARIABLES as usize + index * 8, value);
                }
                harness.call_assignments();
                let read = |name: &str| {
                    harness.read_f64(FusedKernelHarness::VARIABLES as usize + slot(name) * 8)
                };
                assert_eq!(read("r"), f64::from(r));
                assert_eq!(read("g"), g);
                assert_eq!(read("seed"), f64::from(seed));
                // Icarus 12: `j = $realtobits(-2.75e-3)` is 34359738.
                assert_eq!(read("b"), 34_359_738.0);
            }
            let variables = (0..report.model.num_variables)
                .map(|index| harness.read_f64(FusedKernelHarness::VARIABLES as usize + index * 8))
                .collect::<Vec<_>>();
            let context = harness.store.data_mut().context_mut();
            context.variables.copy_from_slice(&variables);
            context.advance_state().unwrap();
        }
    }

    #[test]
    fn wasm_simprobe_returns_the_hosts_value_or_the_default() {
        let source = "module probes(p,n); inout p,n; electrical p,n; real x, y;
             analog begin x = $simprobe(\"r1\", \"i\", -7.0); y = $simprobe(\"r9\", \"i\", -8.0);
             I(p,n)<+V(p,n); end endmodule";
        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, Some("probes"))
            .unwrap();
        let slot = |name: &str| {
            report
                .model
                .variable_names
                .iter()
                .position(|variable| variable == name)
                .unwrap()
        };
        let mut harness = FusedKernelHarness::for_source(source, "probes");
        harness.reset();
        let context = harness.store.data_mut().context_mut();
        context.analog_system.as_mut().unwrap().set_probed(0, 1.25);
        context.begin_stateful_evaluation();
        harness.call_assignments();
        for (name, value) in [("x", 1.25), ("y", -8.0)] {
            let at = FusedKernelHarness::VARIABLES as usize + slot(name) * 8;
            assert_eq!(harness.read_f64(at), value, "{name}");
        }
    }

    #[test]
    fn wasm_postfix_output_tasks_under_a_guard_journal_and_leave_the_stack_balanced() {
        use rspice_veriloga_runtime::{AnalogTaskArgument, AnalogTaskKind};
        let mut harness = FusedKernelHarness::for_source_with_plan(
            "module guarded_printer(p,n); inout p,n; electrical p,n; integer k;
             analog begin k=3; if (k > 1) $strobe(\"k=%d\", k); $display(\"plain\");
             I(p,n)<+V(p,n); end endmodule",
            "guarded_printer",
            true,
        );
        harness.reset();
        harness
            .store
            .data_mut()
            .context_mut()
            .begin_stateful_evaluation();
        harness.call_assignments();
        harness.call_prelude();
        let pending = harness
            .store
            .data()
            .context()
            .candidate_analog_tasks()
            .unwrap()
            .iter()
            .map(|call| (call.kind, call.arguments.to_vec()))
            .collect::<Vec<_>>();
        assert_eq!(
            pending,
            vec![
                (AnalogTaskKind::Strobe, vec![AnalogTaskArgument::Real(3.0)]),
                (AnalogTaskKind::Display, Vec::new()),
            ]
        );
    }

    #[test]
    fn wasm_task_argument_function_observation_skips_invalid_input_conversion() {
        for (body, call_count) in [
            ("identity=x;", 1),
            ("$finish(1); identity=x;", 2),
            ("if(x>1) $finish(1); else $finish(2); identity=x;", 2),
            ("for(k=0;k<x;k=k+1) $finish(k); identity=x;", 2),
            (
                "for(k=0;k<x;k=k+1) for(j=0;j<x;j=j+1) $finish(k+j); identity=x;",
                2,
            ),
        ] {
            let source = format!(
                "module task_function_probe(p,n); inout p,n; electrical p,n;
             analog function integer identity;
                 input x; integer x,k,j; begin {body} end endfunction
             analog begin $finish(identity(1/V(p,n))); I(p,n)<+V(p,n); end endmodule"
            );
            let mut harness = FusedKernelHarness::for_source(&source, "task_function_probe");
            harness.reset();
            harness
                .store
                .data_mut()
                .context_mut()
                .begin_stateful_evaluation();
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 1.0);
            harness.call_assignments();
            harness.call_prelude();
            let pending = harness
                .store
                .data()
                .context()
                .candidate_analog_tasks()
                .unwrap()
                .to_vec();
            assert_eq!(pending.len(), call_count);
            harness
                .store
                .data_mut()
                .context_mut()
                .begin_stateful_observation();
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 0.0);
            harness.call_assignments();
            let prelude = harness.artifact.prelude_export().unwrap().to_owned();
            assert_eq!(
                harness.call(&prelude),
                0,
                "observation of function body: {body}"
            );
            assert_eq!(
                harness
                    .store
                    .data()
                    .context()
                    .candidate_analog_tasks()
                    .unwrap(),
                pending
            );
        }
    }

    #[test]
    fn wasm_task_argument_shared_function_output_preserves_numerical_failures() {
        for body in [
            "out=x; $finish(1); identity=x;",
            "out=0; for(k=0;k<x;k=k+1) begin out=out+k+1; $finish(k); end identity=x;",
        ] {
            let source = format!(
                "module task_shared(p,n); inout p,n; electrical p,n; real y;
             analog function integer identity;
             input x; output out; integer x,k; real out;
             begin {body} end endfunction
             analog begin $finish(identity(1/V(p,n), y)); I(p,n)<+y*V(p,n); end endmodule"
            );
            let mut harness = FusedKernelHarness::for_source(&source, "task_shared");
            harness.reset();
            harness
                .store
                .data_mut()
                .context_mut()
                .begin_stateful_evaluation();
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 1.0);
            harness.call_assignments();
            harness.call_prelude();
            assert_eq!(
                harness
                    .store
                    .data()
                    .context()
                    .candidate_analog_tasks()
                    .unwrap()
                    .len(),
                2
            );
            harness
                .store
                .data_mut()
                .context_mut()
                .begin_stateful_observation();
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 0.0);
            harness.call_assignments();
            let prelude = harness.artifact.prelude_export().unwrap().to_owned();
            assert_ne!(
                harness.call(&prelude),
                0,
                "shared numerical conversion must still fail"
            );
        }
    }

    #[test]
    fn wasm_task_argument_conversion_fails_before_a_nested_call() {
        let mut harness = FusedKernelHarness::for_source(
            "module task_failure_order(p,n); inout p,n; electrical p,n;
             analog function integer identity;
             input x; integer x; begin $finish(99); identity=x; end endfunction
             analog begin $finish(identity(1/V(p,n))); I(p,n)<+V(p,n); end endmodule",
            "task_failure_order",
        );
        harness.reset();
        harness
            .store
            .data_mut()
            .context_mut()
            .begin_stateful_evaluation();
        harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 0.0);
        harness.call_assignments();
        let prelude = harness.artifact.prelude_export().unwrap().to_owned();
        assert_ne!(harness.call(&prelude), 0);
        // The emitted integer check fails before reaching the host task helper.
        // A call of $finish(99) would leave a host error and an invalid journal.
        assert!(harness.store.data_mut().take_error().is_none());
        assert!(
            harness
                .store
                .data()
                .context()
                .candidate_analog_tasks()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn wasm_canonical_task_observation_skips_invalid_argument_evaluation() {
        let mut harness = FusedKernelHarness::for_source(
            "module task_probe(p,n); inout p,n; electrical p,n;
             analog begin $finish(1/V(p,n)); I(p,n)<+V(p,n); end endmodule",
            "task_probe",
        );
        harness.reset();
        harness
            .store
            .data_mut()
            .context_mut()
            .begin_stateful_evaluation();
        harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 1.0);
        harness.call_assignments();
        harness.call_prelude();
        let pending = harness
            .store
            .data()
            .context()
            .candidate_analog_tasks()
            .unwrap()
            .to_vec();
        assert_eq!(pending.len(), 1);
        harness
            .store
            .data_mut()
            .context_mut()
            .begin_stateful_observation();
        harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 0.0);
        harness.call_assignments();
        harness.call_prelude();
        assert_eq!(
            harness
                .store
                .data()
                .context()
                .candidate_analog_tasks()
                .unwrap(),
            pending
        );
    }

    #[test]
    fn wasm_guarded_arithmetic_skips_only_untaken_operands() {
        use super::abi::FRAME_RESULT_OFFSET;
        for (operator, expected) in [("i!=0 &&", 0.), ("i==0 ||", 1.)] {
            for postfix in [false, true] {
                let source = format!(
                    "module guarded(u,p); inout u,p; electrical u,p;
                    integer i; analog begin i=V(u); I(p)<+({operator} (7/i>1)); end endmodule"
                );
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "guarded", postfix);
                harness.reset();
                let value = harness.stamp_value_export(0);
                for (voltage, result) in [(0., expected), (1., 1.), (5., 0.)] {
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                    harness.call_assignments();
                    harness.call_prelude();
                    assert_eq!(harness.call(&value), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        result,
                        "{operator}, postfix={postfix}"
                    );
                }
            }
        }
    }

    #[test]
    fn wasm_runtime_repeat_preserves_count_and_conductance() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = "module repeated(u,p); inout u,p; electrical u,p;
            parameter integer N=3; integer i;
            analog begin i=0; repeat(N) i=i+1; I(p)<+i*V(u); end endmodule";
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "repeated", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            for n in [3.0, 0.0, 2.0, 1.0] {
                harness.write_f64(FusedKernelHarness::PARAMETERS as usize, n);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 1.0);
                harness.call_assignments();
                harness.call_prelude();
                for entry in [&value, &jacobian] {
                    assert_eq!(harness.call(entry), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        n,
                        "{entry}, postfix={postfix}"
                    );
                }
            }
        }
    }

    #[test]
    fn wasm_tangent_products_reach_the_active_measurement_tape() {
        let bias = 0.75_f64;
        let square = bias.tanh().powi(2);
        check_tangent_products("tanh(x)", bias, 2. * (1. - square) * (3. * square - 1.));

        // A variable exponent makes the third derivative reuse many
        // intermediates, including products of dynamic tangents.
        let a = 1.25 + bias;
        let b = 0.125 + bias;
        let first = a.ln() + b / a;
        let second = 2. / a - b / a.powi(2);
        let third = -3. / a.powi(2) + 2. * b / a.powi(3);
        check_tangent_products(
            "pow(1.25+x,0.125+x)",
            bias,
            a.powf(b) * (first.powi(3) + 3. * first * second + third),
        );
    }

    fn check_tangent_products(expr: &str, bias: f64, third: f64) {
        let source = &format!(
            "module product(p); inout p; electrical p; real x;
            analog begin x=V(p)+ddt(V(p));
              I(p)<+ (V(p)>-1 ? ddx(ddx({expr},V(p)),V(p)) : 3*V(p));
            end endmodule"
        );
        // At unit angular frequency the third derivative is multiplied
        // by (1+j)^3. Recomputing the tanh scale loses one factor.
        check_wasm_admittance(source, bias, 1., (-2. * third, 2. * third));
    }

    #[test]
    fn wasm_scaled_physical_seeds_survive_both_lowerings() {
        for (gain, omega, expected) in [("1e-250", 1e300, 1e-200), ("1e250", 1e-300, 1e200)] {
            let source = format!(
                "module product(p); inout p; electrical p; real x;
                 analog begin
                     x=ddt({gain}*({gain}*(V(p)>-1 ? V(p) : 0)));
                     I(p)<+(V(p)>-1 ? x : 3*V(p));
                 end endmodule"
            );
            check_wasm_admittance(&source, 0., omega, (0., expected));
        }
    }

    fn check_wasm_admittance(source: &str, bias: f64, omega: f64, expected: (f64, f64)) {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::small_signal::{
            Replay, Run, Seed, SmallSignalDynamics, SmallSignalModel, Transfer,
        };

        let model = VerilogACompiler::new(CompilerOptions::default())
            .compile(source)
            .unwrap();
        let probe = crate::ir::cut_probe_slot(&model.variable_names).unwrap();
        let low = crate::ir::cut_scale_slot(&model.variable_names);
        for postfix in [false, true] {
            let mut h = FusedKernelHarness::for_source_with_plan(source, "product", postfix);
            h.reset();
            let jacobian = h.jacobian_export(0, 0);
            // The power's base is negative here. No shared intermediate
            // may force its checked derivative out of the inactive arm.
            h.write_f64(FusedKernelHarness::VOLTAGES as usize, -2.);
            h.call_assignments();
            h.call_prelude();
            assert_eq!(h.call(&jacobian), 0);
            assert_eq!(h.read_f64(FRAME_RESULT_OFFSET as usize), 3.);
            h.reset();
            h.write_f64(FusedKernelHarness::VOLTAGES as usize, bias);
            h.store.data_mut().context_mut().analysis_type = 1;
            let mut replay = Replay::default();
            let mut run = |seed: Seed| {
                let isolate = !matches!(seed, Seed::Zero);
                h.write_f64(
                    FusedKernelHarness::VARIABLES as usize + 8 * probe,
                    f64::from(isolate),
                );
                if let Some(slot) = low {
                    let scale = seed.physical_scale().unwrap_or(0.);
                    h.write_f64(FusedKernelHarness::VARIABLES as usize + 8 * slot, scale);
                }
                h.store.data_mut().context_mut().small_signal_tape = Some(replay.begin(seed));
                h.call_assignments();
                h.call_prelude();
                assert_eq!(h.call(&jacobian), 0);
                let mut tape = *h
                    .store
                    .data_mut()
                    .context_mut()
                    .small_signal_tape
                    .take()
                    .unwrap();
                replay.finish(&mut tape);
                assert!(tape.error.is_none(), "{:?}", tape.error);
                Ok(Run {
                    tape,
                    entries: vec![h.read_f64(FRAME_RESULT_OFFSET as usize)],
                    probe_origin: Default::default(),
                    scalable_inputs: low
                        .map(|_| crate::small_signal::DirectProducts::Inputs(Vec::new())),
                })
            };
            let mut base = run(Seed::Zero).unwrap();
            base.probe_origin =
                crate::small_signal::ProbeOrigin::Isolated(Box::new(run(Seed::Isolated).unwrap()));
            let dynamics =
                SmallSignalDynamics::measure(&base, run, |cut| Transfer::freeze(cut, &[], &[]))
                    .unwrap();
            let model = SmallSignalModel::assemble(vec![(0, 0)], base.entries, dynamics).unwrap();
            let mut y = (0., 0.);
            model
                .stamp(omega / std::f64::consts::TAU, |_, _, g, b| {
                    y.0 += g;
                    y.1 += b;
                })
                .unwrap();
            for (actual, reference) in [(y.0, expected.0), (y.1, expected.1)] {
                assert!(
                    (actual - reference).abs() <= 1e-12 * reference.abs(),
                    "{source}, postfix={postfix}: {y:?} vs {expected:?}"
                );
            }
        }
    }

    #[test]
    fn wasm_bounded_ddx_preserves_parameter_overrides() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = include_str!("../../tests/fixtures/bounded_derivative_loop.va");
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "bounded_ddx", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            for order in [0_i32, 1, 4, 6, 2, -2] {
                harness.write_f64(FusedKernelHarness::PARAMETERS as usize, f64::from(order));
                for slot in [0, 1] {
                    harness.write_f64(FusedKernelHarness::PARAMETERS as usize + 8, f64::from(slot));
                    for voltage in [-0.4_f64, 0.0, 0.3] {
                        harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                        harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                        harness.call_assignments();
                        harness.call_prelude();
                        let expected = 2.0_f64.powi(order.max(0)) * (2.0 * voltage).exp();
                        assert_eq!(harness.call(&value), 0);
                        let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        assert!(
                            (actual - expected).abs() < 1e-10 * expected,
                            "current: order={order}, slot={slot}: {actual} != {expected}"
                        );
                        assert_eq!(harness.call(&jacobian), 0);
                        let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        assert!(
                            (actual - 2.0 * expected).abs() < 1e-10 * expected,
                            "Jacobian: {actual}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_reversed_ground_ddx_preserves_repeated_projection() {
        use super::abi::FRAME_RESULT_OFFSET;
        for (probe, sign) in [("V(p,0)", 1.0), ("V(0,p)", -1.0), ("V(reverse)", -1.0)] {
            let source = format!(
                "module oriented_jet(p); inout p; electrical p,g; ground g; branch(g,p) reverse; real x; integer k; analog begin x=exp(V(p)); for(k=0;k<3;k=k+1) x=ddx(x,{probe}); I(p)<+x; end endmodule"
            );
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "oriented_jet", postfix);
                harness.reset();
                let value = harness.stamp_value_export(0);
                let jacobian = harness.jacobian_export(0, 0);
                for voltage in [-0.3_f64, 0.0, 0.4] {
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                    harness.call_assignments();
                    harness.call_prelude();
                    for entry in [&value, &jacobian] {
                        assert_eq!(harness.call(entry), 0);
                        let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        let expected = sign * voltage.exp();
                        assert!(
                            (actual - expected).abs() < 1e-11,
                            "{probe}, postfix={postfix}, {entry}: {actual} != {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_higher_derivative_state_actions_preserve_dc_gain() {
        use super::abi::FRAME_RESULT_OFFSET;
        for (expression, gain) in [
            ("ddt(exp(V(p,n)))", 0.0),
            ("idt(exp(V(p,n)),2*exp(V(p,n)))", 2.0),
            ("idtmod(exp(V(p,n)),exp(V(p,n)),100,0)", 1.0),
            ("transition(exp(V(p,n)),0,0,0)", 1.0),
            ("absdelay(exp(V(p,n)),0.125)", 1.0),
            ("absdelay(exp(V(p,n)),0.125,0.5)", 1.0),
            ("slew(exp(V(p,n)),10,-10)", 1.0),
            ("laplace_nd(exp(V(p,n)),'{2},'{1})", 2.0),
            ("zi_nd(exp(V(p,n)),'{2},'{1},1,0,0)", 2.0),
        ] {
            let source = format!(
                "module state_jet(p,n); inout p,n; electrical p,n; real x; integer k; analog begin x={expression}; for(k=0;k<3;k=k+1) x=ddx(x,V(p,n)); I(p,n)<+x; end endmodule"
            );
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "state_jet", postfix);
                harness.reset();
                let value = harness.stamp_value_export(0);
                let jacobian = harness.jacobian_export(0, 0);
                for voltage in [-0.2_f64, 0.0, 0.3] {
                    harness
                        .store
                        .data_mut()
                        .context_mut()
                        .begin_stateful_evaluation();
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                    harness.call_assignments();
                    harness.call_prelude();
                    for entry in [&jacobian, &value] {
                        assert_eq!(harness.call(entry), 0, "{expression}, postfix={postfix}");
                        let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        let expected = gain * voltage.exp();
                        assert!(
                            (actual - expected).abs() < 1e-10,
                            "{expression}, postfix={postfix}, V={voltage}, {entry}: {actual} != {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_higher_subnormal_table_derivatives_follow_the_active_segment() {
        let source = include_str!("../../tests/fixtures/higher_table.va")
            .replace("u=exp", "u=1e-310*exp")
            .replace("0.0,1.0,1.0,3.0,2.0,9.0", "0.0,1.0,1e-310,3.0,2e-310,9.0");
        check_higher_table_derivatives(&source);
    }

    #[test]
    fn wasm_emitted_table_grid_preserves_both_axes_and_the_mixed_partial() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::codegen::StampIndex;
        let source = r#"module product(x,y);inout x,y; electrical x,y;real t;
            analog begin t=$table_model(V(x),V(y),"0 0 0;0 2 0;2 0 0;2 2 4");
            I(x)<+t; I(y)<+ddx(t,V(x)); end endmodule"#;
        let model = VerilogACompiler::default()
            .compile_runtime(source, Some("product"))
            .unwrap()
            .model;
        let mut expected = vec![];
        for (stamp, partials) in [[1.5, 1.25], [0.0, 1.0]].into_iter().enumerate() {
            // Each partial stamps a terminal and its opposite ground return.
            let mut seen = [[false; 2]; 2];
            for (entry, jac) in model.stamp_programs[stamp]
                .jacobian_programs
                .iter()
                .enumerate()
            {
                let StampIndex::Terminal(col) = jac.col else {
                    panic!("expected x or y column");
                };
                let ground = matches!(jac.row, StampIndex::Ground);
                assert!(ground || matches!(jac.row, StampIndex::Terminal(row) if row == stamp));
                assert_eq!(jac.sign, if ground { -1.0 } else { 1.0 });
                seen[col][usize::from(ground)] = true;
                expected.push((stamp, entry, partials[col]));
            }
            assert_eq!(seen, [[true; 2]; 2]);
        }
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "product", postfix);
            harness.reset();
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 1.25);
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 1.5);
            harness.call_assignments();
            harness.call_prelude();
            let mut checks = vec![
                (harness.stamp_value_export(0), 1.875),
                (harness.stamp_value_export(1), 1.5),
            ];
            for &(stamp, entry, value) in &expected {
                checks.push((harness.jacobian_export(stamp, entry), value));
            }
            for (entry, expected) in checks {
                assert_eq!(harness.call(&entry), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    expected,
                    "{entry}"
                );
            }
        }
    }

    #[test]
    fn wasm_spline_curvature_and_third_derivative_follow_the_primal_segment() {
        use super::abi::FRAME_RESULT_OFFSET;
        // The second derivative of this natural cubic is a tent with height
        // three. Its Jacobian takes the right-hand slope at the middle knot.
        let source = r#"module curvature(p); inout p; electrical p;
            analog I(p)<+ddx(ddx($table_model(V(p),"0 0;1 1;2 4","3"),V(p)),V(p));
            endmodule"#;
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "curvature", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            for (x, curvature, slope) in [
                (0.5, 1.5, 3.0),
                (1.0, 3.0, -3.0),
                (1.75, 0.75, -3.0),
                (2.25, 0.0, 0.0),
            ] {
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, x);
                harness.call_assignments();
                harness.call_prelude();
                for (entry, expected) in [(&jacobian, slope), (&value, curvature)] {
                    assert_eq!(harness.call(entry), 0);
                    let result = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                    assert_eq!(result, expected, "postfix={postfix}, x={x}, entry={entry}");
                }
            }
        }
    }

    #[test]
    fn wasm_table_chain_rule_retains_finite_derivatives_with_unrepresentable_slopes() {
        use super::abi::FRAME_RESULT_OFFSET;
        for (input, data, gain) in [
            ("1e-310*V(p)", "0.0,0.0,1e-310,1.0", 1.0),
            ("1e308*V(p)", "0.0,0.0,1e308,1e-310", 1e-310),
        ] {
            let source = format!(
                "module table_range(p); inout p; electrical p; analog I(p)<+$table_model({input},{data}); endmodule"
            );
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "table_range", postfix);
                harness.reset();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 0.5);
                harness.call_assignments();
                harness.call_prelude();
                let value = harness.stamp_value_export(0);
                let jacobian = harness.jacobian_export(0, 0);
                for (entry, expected) in [(&jacobian, gain), (&value, 0.5 * gain)] {
                    assert_eq!(harness.call(entry), 0);
                    let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                    assert!(
                        (actual / expected - 1.0).abs() < 1e-12,
                        "postfix={postfix}, {input}: {actual} != {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn wasm_higher_table_derivatives_follow_the_active_segment() {
        check_higher_table_derivatives(include_str!("../../tests/fixtures/higher_table.va"));
    }

    #[test]
    fn wasm_higher_tiny_table_derivatives_follow_the_active_segment() {
        let source = include_str!("../../tests/fixtures/higher_table.va")
            .replace("u=exp", "u=1e-40*exp")
            .replace("0.0,1.0,1.0,3.0,2.0,9.0", "0.0,1.0,1e-40,3.0,2e-40,9.0");
        check_higher_table_derivatives(&source);
    }

    fn check_higher_table_derivatives(source: &str) {
        use super::abi::FRAME_RESULT_OFFSET;
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "higher_table", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            for voltage in [-0.4_f64, 0.0, 0.3, 0.8, -0.4] {
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                harness.call_assignments();
                harness.call_prelude();
                let u = (2.0 * voltage).exp();
                let slope = if u < 1.0 { 2.0 } else { 6.0 };
                for (entry, gain) in [(&jacobian, 16.0), (&value, 8.0)] {
                    assert_eq!(harness.call(entry), 0);
                    let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                    let expected = gain * slope * u;
                    assert!(
                        (actual - expected).abs() < 1e-10,
                        "postfix={postfix}, v={voltage}: {actual} != {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn wasm_nested_widths_advance_once_in_both_plans() {
        let source = "module widths(p,n); inout p,n; electrical p,n; genvar i;
            analog for(i=0;i<2;i=i+1)
                I(p,n)<+transition(V(p,n),0,transition(1+i+V(p,n),0,1,1,0.125));
            endmodule";
        check_transition_steps(source, "widths", [0., 0., 0.75, 1.5, 2.]);
    }

    #[test]
    fn wasm_indexed_transition_histories_in_both_plans() {
        let source = "module indexed(p,n); inout p,n; electrical p,n; real a[0:1];
            analog begin
                a[0]=0; a[1]=0;
                a[transition(V(p,n),0,1,1,0.125)>0.5]=transition(2*V(p,n),0,2,2,0.25);
                I(p,n)<+a[0]+2*a[1];
            end endmodule";
        check_transition_steps(source, "indexed", [0., 0., 0.5, 2., 4.]);
    }

    fn check_transition_steps(source: &str, module: &str, expected: [f64; 5]) {
        use super::abi::FRAME_RESULT_OFFSET;
        for postfix in [false, true] {
            let mut h = FusedKernelHarness::for_source_with_plan(source, module, postfix);
            h.reset();
            let value = h.stamp_value_export(0);
            let mut previous = 0.;
            for ((time, input), expected) in [(0., 0.), (1., 1.), (1.5, 1.), (2., 1.), (3., 1.)]
                .into_iter()
                .zip(expected)
            {
                let ctx = h.store.data_mut().context_mut();
                ctx.analysis_type = 2;
                ctx.time = time;
                ctx.set_timestep(time - previous);
                previous = time;
                ctx.begin_stateful_evaluation();
                h.write_f64(FusedKernelHarness::VOLTAGES as usize, input);
                h.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.);
                h.call_assignments();
                h.call_prelude();
                assert_eq!(h.call(&value), 0);
                assert_eq!(
                    h.read_f64(FRAME_RESULT_OFFSET as usize),
                    expected,
                    "at {time}"
                );
                h.store.data_mut().context_mut().advance_state().unwrap();
            }
        }
    }

    #[test]
    fn wasm_transition_scales_a_direction_before_the_unit_gain_underflows() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = "module scaled(p,n); inout p,n; electrical p,n;
            analog I(p,n)<+transition(1e308*V(p,n),0,1e308,1e308); endmodule";
        for postfix in [false, true] {
            let mut h = FusedKernelHarness::for_source_with_plan(source, "scaled", postfix);
            h.reset();
            let value = h.stamp_value_export(0);
            let gain = h.jacobian_export(0, 0);
            for (time, input) in [(0., 0.), (1e-18, 1.)] {
                let ctx = h.store.data_mut().context_mut();
                ctx.analysis_type = 2;
                ctx.time = time;
                ctx.set_timestep(1e-18);
                ctx.set_transition_input_step_origin(Some(0.));
                ctx.begin_stateful_evaluation();
                h.write_f64(FusedKernelHarness::VOLTAGES as usize, input);
                h.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.);
                h.call_assignments();
                h.call_prelude();
                assert_eq!(h.call(&value), 0);
                assert!((h.read_f64(FRAME_RESULT_OFFSET as usize) - time).abs() < 1e-33);
                if input != 0. {
                    assert_eq!(h.call(&gain), 0);
                    assert!((h.read_f64(FRAME_RESULT_OFFSET as usize) - time).abs() < 1e-33);
                }
                h.store.data_mut().context_mut().advance_state().unwrap();
            }
        }
    }

    #[test]
    fn wasm_absdelay_keeps_the_control_residue_below_a_time_ulp() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = "module tiny(p,n); inout p,n; electrical p,n; real x;
            analog begin x=V(p,n); I(p,n)<+absdelay(x,1e-20+x*(x-1),2); end endmodule";
        for postfix in [false, true] {
            let mut h = FusedKernelHarness::for_source_with_plan(source, "tiny", postfix);
            h.reset();
            let value = h.stamp_value_export(0);
            let gain = h.jacobian_export(0, 0);
            for time in [0., 1.] {
                let ctx = h.store.data_mut().context_mut();
                ctx.analysis_type = 2;
                ctx.time = time;
                ctx.set_timestep(1.);
                ctx.begin_stateful_evaluation();
                h.write_f64(FusedKernelHarness::VOLTAGES as usize, time);
                h.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.);
                h.call_assignments();
                h.call_prelude();
                assert_eq!(h.call(&value), 0);
                assert_eq!(h.read_f64(FRAME_RESULT_OFFSET as usize), time);
                if time == 1. {
                    assert_eq!(h.call(&gain), 0);
                    assert_eq!(h.read_f64(FRAME_RESULT_OFFSET as usize), -1e-20);
                }
                h.store.data_mut().context_mut().advance_state().unwrap();
            }
        }
    }

    #[test]
    fn wasm_absdelay_higher_moving_delay_derivatives_preserve_primal_history() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::VerilogAEvaluationMode as Mode;
        let source = include_str!("../../tests/fixtures/higher_moving_delay.va");
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "higher_moving_delay", postfix);
            harness.reset();
            harness.write_f64(FusedKernelHarness::PARAMETERS as usize, 0.25);
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            for time in [0.0, 1.0, 1.1] {
                for voltage in [-0.2_f64, 0.3, -0.2] {
                    let context = harness.store.data_mut().context_mut();
                    context.analysis_type = 2;
                    context.time = time;
                    context.set_timestep(1.0);
                    context.evaluation_mode = Mode::NewtonLimited;
                    context.begin_stateful_evaluation();
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                    harness.call_assignments();
                    harness.call_prelude();
                    // Independent derivatives of the interpolation polynomial.
                    let d = 0.25 + 0.1 * voltage + 0.05 * voltage * voltage;
                    let dp = 0.1 + 0.1 * voltage;
                    let (third, fourth) = if time == 0.0 {
                        (8.0, 16.0)
                    } else if time == 1.0 {
                        (
                            8.0 * (1.0 - d) - 12.0 * dp - 0.6,
                            16.0 * (1.0 - d) - 32.0 * dp - 2.4,
                        )
                    } else {
                        (0.0, 0.0)
                    };
                    for (entry, gain) in [(&jacobian, fourth), (&value, third)] {
                        assert_eq!(harness.call(entry), 0);
                        let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        let expected = gain * (2.0 * voltage).exp();
                        assert!(
                            (actual - expected).abs() < 1e-11,
                            "postfix={postfix}, t={time}, v={voltage}: {actual} != {expected}"
                        );
                    }
                    let context = harness.store.data_mut().context_mut();
                    let before = format!("{:?}", context.delay_buffers);
                    context.evaluation_mode = Mode::StaticDaeProbe;
                    context.begin_stateful_evaluation();
                    harness.call_assignments();
                    harness.call_prelude();
                    for entry in [&jacobian, &value] {
                        assert_eq!(harness.call(entry), 0);
                        assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 0.0);
                    }
                    let context = harness.store.data_mut().context_mut();
                    assert_eq!(format!("{:?}", context.delay_buffers), before);
                    context.evaluation_mode = Mode::NewtonLimited;
                }
                let context = harness.store.data_mut().context_mut();
                context.advance_state().unwrap();
                assert_eq!(context.delay_buffers.len(), 1);
                assert_eq!(
                    context.delay_buffers[0].checkpoint().samples.last(),
                    Some(&(time, (-0.4_f64).exp()))
                );
            }
        }
    }

    #[test]
    fn wasm_absdelay_higher_input_derivatives_preserve_primal_history() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::VerilogAEvaluationMode as Mode;
        for bounded in [false, true] {
            let source = include_str!("../../tests/fixtures/higher_delay.va");
            let source = if bounded {
                source.replace(", td);", ", td, 1.0);")
            } else {
                source.to_owned()
            };
            for postfix in [false, true] {
                for delay in [0.125, 0.5] {
                    let mut harness =
                        FusedKernelHarness::for_source_with_plan(&source, "higher_delay", postfix);
                    harness.reset();
                    harness.write_f64(FusedKernelHarness::PARAMETERS as usize, delay);
                    let value = harness.stamp_value_export(0);
                    let jacobian = harness.jacobian_export(0, 0);
                    for (time, coefficient) in [(0.0, 1.0), (1.0, 1.0 - delay), (1.1, 0.0)] {
                        for voltage in [-0.2_f64, 0.3, -0.2] {
                            let context = harness.store.data_mut().context_mut();
                            context.analysis_type = 2;
                            context.time = time;
                            context.set_timestep(1.0);
                            context.evaluation_mode = Mode::NewtonLimited;
                            context.begin_stateful_evaluation();
                            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                            harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                            harness.call_assignments();
                            harness.call_prelude();
                            for (entry, gain) in [(&jacobian, 16.0), (&value, 8.0)] {
                                assert_eq!(harness.call(entry), 0);
                                let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                                let expected = coefficient * gain * (2.0 * voltage).exp();
                                assert!(
                                    (actual - expected).abs() < 1e-11,
                                    "t={time}, td={delay}, postfix={postfix}, bounded={bounded}: {actual} != {expected}"
                                );
                            }
                            let context = harness.store.data_mut().context_mut();
                            let before = format!("{:?}", context.delay_buffers);
                            context.evaluation_mode = Mode::StaticDaeProbe;
                            context.begin_stateful_evaluation();
                            harness.call_assignments();
                            harness.call_prelude();
                            for entry in [&jacobian, &value] {
                                assert_eq!(harness.call(entry), 0);
                                assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 0.0);
                            }
                            let context = harness.store.data_mut().context_mut();
                            assert_eq!(format!("{:?}", context.delay_buffers), before);
                            context.evaluation_mode = Mode::NewtonLimited;
                        }
                        let context = harness.store.data_mut().context_mut();
                        context.advance_state().unwrap();
                        assert_eq!(context.delay_buffers.len(), 1);
                        assert_eq!(
                            context.delay_buffers[0].checkpoint().samples.last(),
                            Some(&(time, (-0.4_f64).exp()))
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_higher_ddt_derivatives_preserve_trial_and_probe_state() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::VerilogAEvaluationMode as Mode;
        let source = "module jet_ddt(p,n); inout p,n; electrical p,n; real x; integer k; analog begin x=ddt(exp(V(p,n))); for(k=0;k<3;k=k+1) x=ddx(x,V(p,n)); I(p,n)<+x; end endmodule";
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "jet_ddt", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            let context = harness.store.data_mut().context_mut();
            context.analysis_type = 2;
            context.set_timestep(0.25);
            for initialized in [false, true] {
                for voltage in [-0.2_f64, 0.0, 0.3] {
                    harness
                        .store
                        .data_mut()
                        .context_mut()
                        .begin_stateful_evaluation();
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                    harness.call_assignments();
                    harness.call_prelude();
                    for entry in [&jacobian, &value] {
                        assert_eq!(harness.call(entry), 0);
                        let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        let expected = if initialized {
                            4.0 * voltage.exp()
                        } else {
                            0.0
                        };
                        assert!(
                            (actual - expected).abs() < 1e-10,
                            "postfix={postfix}, initialized={initialized}: {actual} != {expected}"
                        );
                    }
                }
                let context = harness.store.data_mut().context_mut();
                let states = context.state_values.clone();
                let valid = context.state_candidate_valid.clone();
                context.evaluation_mode = Mode::StaticDaeProbe;
                context.begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 0.8);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&jacobian), 0);
                assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 0.0);
                let context = harness.store.data_mut().context_mut();
                assert_eq!(context.state_values, states);
                assert_eq!(context.state_candidate_valid, valid);
                context.evaluation_mode = Mode::NewtonLimited;
                context.advance_state().unwrap();
            }
        }
    }

    #[test]
    fn wasm_event_readback_preserves_source_order_derivatives_and_accepted_inputs() {
        use super::abi::{FRAME_ANALYSIS_MASK_OFFSET, FRAME_RESULT_OFFSET};
        let source = include_str!("../../tests/fixtures/event_derivative_readback.va");
        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, Some("event_derivative_readback"))
            .unwrap();
        let slot = |name: &str| {
            report
                .model
                .variable_names
                .iter()
                .position(|v| v == name)
                .unwrap()
        };
        let mut harness = FusedKernelHarness::for_source(source, "event_derivative_readback");
        harness.reset();
        let context = harness.store.data_mut().context_mut();
        context.variables[slot("count")] = 2.0;
        context.commit_initialization().unwrap();
        let value = harness.stamp_value_export(0);
        let jacobian = harness.jacobian_export(0, 0);
        for initial in [true, false] {
            let accepted = harness
                .store
                .data()
                .context()
                .accepted_event_variables()
                .to_vec();
            for voltage in [-0.5_f64, 0.0, 0.75] {
                let context = harness.store.data_mut().context_mut();
                context.analysis_initial_step = initial;
                context.begin_stateful_evaluation();
                let mask = context.analysis_query_mask();
                harness.poke_frame_u32(FRAME_ANALYSIS_MASK_OFFSET, mask);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                harness.call_assignments();
                harness.call_prelude();
                let held = if initial {
                    voltage.exp()
                } else {
                    0.75_f64.exp()
                };
                let gain = if initial { 5.0 } else { 6.0 };
                assert_eq!(harness.call(&value), 0);
                assert!(
                    (harness.read_f64(FRAME_RESULT_OFFSET as usize) - gain * voltage - held).abs()
                        < 1e-12
                );
                assert_eq!(harness.call(&jacobian), 0);
                let expected_jacobian = gain + if initial { voltage.exp() } else { 0.0 };
                assert!(
                    (harness.read_f64(FRAME_RESULT_OFFSET as usize) - expected_jacobian).abs()
                        < 1e-12
                );
                for (name, expected) in [
                    ("count", 3.0),
                    ("before", if initial { 2.0 } else { 3.0 }),
                    ("after", 3.0),
                    ("held", held),
                    ("reported", voltage.exp()),
                ] {
                    let observed =
                        harness.read_f64(FusedKernelHarness::VARIABLES as usize + slot(name) * 8);
                    assert!(
                        (observed - expected).abs() < 1e-12,
                        "{name}: {observed} != {expected}"
                    );
                }
                assert_eq!(
                    harness.store.data().context().accepted_event_variables(),
                    accepted
                );
            }
            let variables: Vec<f64> = (0..report.model.num_variables)
                .map(|index| harness.read_f64(FusedKernelHarness::VARIABLES as usize + index * 8))
                .collect();
            let context = harness.store.data_mut().context_mut();
            context.variables = variables.into();
            context.advance_state().unwrap();
        }
    }

    #[test]
    fn static_dae_wasm_event_bodies_retain_the_settled_candidate() {
        use super::abi::{FRAME_ANALYSIS_MASK_OFFSET, FRAME_RESULT_OFFSET};
        use crate::vm::VerilogAEvaluationMode as Mode;
        let source = include_str!("../../tests/fixtures/static_dae_events.va");
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "static_dae_events", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            // The timer, the crossing and `above` at 0.5 take effect at that
            // instant: the point solves their left limit, and only the final
            // step (10.0) and the initial step (1.0) are in its equations.
            for (time, voltage, initial, final_step, expected) in [
                (0.0, -1.0, true, false, -1.0),
                (0.5, 1.0, false, true, 13.0),
            ] {
                let context = harness.store.data_mut().context_mut();
                context.analysis_type = 2;
                context.time = time;
                context.set_timestep(0.5);
                context.analysis_initial_step = initial;
                context.analysis_final_step = final_step;
                context.evaluation_mode = Mode::NewtonLimited;
                context.begin_stateful_evaluation();
                let mask = context.analysis_query_mask();
                let inputs = context.variables.clone();
                harness
                    .memory
                    .write(
                        &mut harness.store,
                        FRAME_ANALYSIS_MASK_OFFSET as usize,
                        &mask.to_le_bytes(),
                    )
                    .unwrap();
                for (index, value) in inputs.iter().copied().enumerate() {
                    harness.write_f64(FusedKernelHarness::VARIABLES as usize + index * 8, value);
                }
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0);
                let variables = (0..inputs.len())
                    .map(|index| {
                        harness.read_f64(FusedKernelHarness::VARIABLES as usize + index * 8)
                    })
                    .collect::<Vec<_>>();
                let context = harness.store.data_mut().context_mut();
                (*context.variables).clone_from(&variables);
                context.evaluation_mode = Mode::StaticDaeProbe;
                context.begin_stateful_evaluation();
                let mask = context.analysis_query_mask();
                harness
                    .memory
                    .write(
                        &mut harness.store,
                        FRAME_ANALYSIS_MASK_OFFSET as usize,
                        &mask.to_le_bytes(),
                    )
                    .unwrap();
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    expected,
                    "postfix={postfix}, time={time}, candidate={variables:?}"
                );
                for &index in &harness.event_state_variables {
                    assert_eq!(
                        harness.read_f64(FusedKernelHarness::VARIABLES as usize + index * 8),
                        variables[index]
                    );
                }
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .advance_state()
                    .unwrap();
            }
        }
    }

    #[test]
    fn wasm_guarded_ddt_preserves_charge_and_trial_history_in_both_plans() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::IntegrationCoefficients;

        let source = "module guarded(p,n); inout p,n; electrical p,n;
            parameter integer outer=1, enabled=1;
            analog if(outer) if(enabled) I(p,n)<+ddt(2.0*V(p,n)*V(p,n)); endmodule";
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "guarded", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 0.5);
            harness
                .store
                .data_mut()
                .context_mut()
                .begin_stateful_evaluation();
            harness.call_assignments();
            harness.call_prelude();
            assert_eq!(harness.call(&value), 0);
            assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 0.0);
            harness
                .store
                .data_mut()
                .context_mut()
                .advance_state()
                .unwrap();
            harness.store.data_mut().context_mut().analysis_type = 2;
            let mut accepted_voltage = 0.5_f64;
            let mut time = 0.0;
            for (voltage, step) in [(0.75_f64, 0.125), (-0.25, 0.25), (1.25, 0.0625)] {
                time += step;
                let checkpoint = harness
                    .store
                    .data()
                    .context()
                    .accepted_checkpoint()
                    .unwrap();
                for (trial, restore) in [(1.5_f64, false), (voltage, false), (voltage, true)] {
                    let context = harness.store.data_mut().context_mut();
                    if restore {
                        context.restore_accepted_checkpoint(&checkpoint);
                    }
                    context.time = time;
                    context.set_timestep(step);
                    context.set_integration_coefficients(IntegrationCoefficients {
                        active: true,
                        derivative_scale: 1.0 / step,
                        previous_value_scale: 1.0 / step,
                        older_value_scale: 0.0,
                        previous_derivative_scale: 0.0,
                    });
                    context.begin_stateful_evaluation();
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, trial);
                    harness.call_assignments();
                    harness.call_prelude();
                    // Ask for the derivative first: it must read the same
                    // candidate that the following value entry publishes.
                    assert_eq!(harness.call(&jacobian), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        4.0 * trial / step,
                        "postfix={postfix}"
                    );
                    assert_eq!(harness.call(&value), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        2.0 * (trial * trial - accepted_voltage * accepted_voltage) / step,
                        "postfix={postfix}"
                    );
                }
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .advance_state()
                    .unwrap();
                accepted_voltage = voltage;
            }
        }
    }

    #[test]
    fn switched_gain_wasm_distinguishes_written_and_terminal_derivatives() {
        use super::abi::FRAME_RESULT_OFFSET;
        for (attribute, switched, steady) in [
            ("", 16.0, 0.0),
            ("(* rspice_terminal_charges *)", 20.0, -12.0),
        ] {
            let source = format!(
                "{attribute} module switched(p,c); inout p,c; electrical p,c;
                 (* units=\"A\" *) real rate;
                 analog begin rate=ddt(V(p)); I(p)<+(V(c)>0?2.0:4.0)*rate; end endmodule"
            );
            let mut harness = FusedKernelHarness::for_source(&source, "switched");
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            for (driven, control, current, slope) in [
                (1.0, 1.0, 0.0, 0.0),
                (3.0, -1.0, switched, 8.0),
                (3.0, 1.0, steady, 4.0),
            ] {
                let context = harness.store.data_mut().context_mut();
                context.analysis_type = 2;
                context.set_timestep(0.5);
                context.begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, driven);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, control);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0);
                assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), current);
                assert_eq!(harness.call(&jacobian), 0);
                assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), slope);
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .advance_state()
                    .unwrap();
            }
        }
    }

    #[test]
    fn wasm_ddt_derivatives_share_candidate_initialization_in_both_plans() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = "module first_ddt(p,n); inout p,n; electrical p,n;
            analog I(p,n)<+ddt(V(p,n)*V(p,n)); endmodule";
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "first_ddt", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            let context = harness.store.data_mut().context_mut();
            context.analysis_type = 2;
            context.set_timestep(0.25);
            for initialized in [false, true] {
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 1.5);
                harness.call_assignments();
                harness.call_prelude();
                // Calling the tangent first must still evaluate its primal.
                assert_eq!(harness.call(&jacobian), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    if initialized { 12.0 } else { 0.0 },
                    "postfix={postfix}"
                );
                assert_eq!(harness.call(&value), 0);
                assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 0.0);
                harness
                    .store
                    .data_mut()
                    .context_mut()
                    .advance_state()
                    .unwrap();
            }
        }
    }

    #[test]
    fn static_dae_wasm_value_and_jacobian_retain_the_primal_candidate() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::VerilogAEvaluationMode as Mode;
        let source = "module static_history(p,n,c); inout p,n,c; electrical p,n,c;
            analog I(p,n)<+2.0*V(p,n)+ddt(3.0*V(p,n))+idt(V(p,n),0.0); endmodule";
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "static_history", postfix);
            harness.reset();
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            let context = harness.store.data_mut().context_mut();
            context.analysis_type = 2;
            context.set_timestep(0.5);
            context.begin_stateful_evaluation();
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 2.0);
            harness.call_assignments();
            harness.call_prelude();
            assert_eq!(harness.call(&value), 0);
            assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 5.0);
            let context = harness.store.data_mut().context_mut();
            let states = context.state_values.clone();
            let valid = context.state_candidate_valid.clone();
            context.evaluation_mode = Mode::StaticDaeProbe;
            context.begin_stateful_evaluation();
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 4.0);
            harness.call_assignments();
            harness.call_prelude();
            assert_eq!(harness.call(&value), 0);
            assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 9.0);
            assert_eq!(harness.call(&jacobian), 0);
            assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 2.0);
            let context = harness.store.data_mut().context_mut();
            assert_eq!(context.state_values, states);
            assert_eq!(context.state_candidate_valid, valid);
        }
    }

    #[test]
    fn wasm_only_records_the_active_integrator_tangent() {
        use crate::small_signal::{Cut, Replay, Seed};

        let source = "module gated(p); inout p; electrical p; parameter integer on=0;
                      analog I(p)<+(on ? idt(V(p),0) : 0); endmodule";
        for postfix in [false, true] {
            let mut h = FusedKernelHarness::for_source_with_plan(source, "gated", postfix);
            assert_eq!(h.artifact.prelude_export().is_some(), !postfix);
            let jacobian = h.jacobian_export(0, 0);
            for on in [false, true, false] {
                h.reset();
                h.write_f64(FusedKernelHarness::PARAMETERS as usize, f64::from(on));
                let context = h.store.data_mut().context_mut();
                context.analysis_type = 1;
                context.small_signal_tape = Some(Replay::default().begin(Seed::Zero));
                h.call_assignments();
                h.call_prelude();
                assert_eq!(h.call(&jacobian), 0);
                let tape = h
                    .store
                    .data_mut()
                    .context_mut()
                    .small_signal_tape
                    .take()
                    .unwrap();
                assert!(tape.error.is_none(), "{:?}", tape.error);
                let recorded = tape
                    .cuts
                    .iter()
                    .any(|(kind, gain)| matches!(kind, Cut::Integral(_)) && *gain != 0.);
                assert_eq!(recorded, on, "postfix={postfix}");
            }
        }
    }

    #[test]
    fn wasm_parameter_gate_skips_invalid_inactive_modulus_in_both_plans() {
        for body in [
            "I(p)<+(on ? idtmod(V(p),0.25,0) : 3.0);",
            "if(on) x=idtmod(V(p),0.25,0); else x=3.0; I(p)<+x;",
        ] {
            let source = format!(
                "module gated(p); inout p; electrical p; parameter integer on=0;
                      real x; analog begin {body} end endmodule"
            );
            for postfix in [false, true] {
                let mut h = FusedKernelHarness::for_source_with_plan(&source, "gated", postfix);
                assert_eq!(h.artifact.prelude_export().is_some(), !postfix);
                h.reset();
                h.write_f64(FusedKernelHarness::PARAMETERS as usize, 0.);
                let value = h.stamp_value_export(0);
                h.store.data_mut().context_mut().analysis_type = 1;
                h.call_assignments();
                h.call_prelude();
                assert_eq!(h.call(&value), 0);
                assert_eq!(h.read_f64(super::abi::FRAME_RESULT_OFFSET as usize), 3.);
            }
        }
    }

    #[test]
    fn wasm_circular_integrators_share_exact_history_in_both_plans() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::{PeriodicOperatorAxis::Node, PeriodicOperatorFrame};
        let source = "module circular(p,n,m); inout p,n,m; electrical p,n,m;
            real phase; analog begin
              phase=idtmod(V(p,n),5.0,V(m,n),0.25);
              I(p,n)<+phase; I(m,n)<+2.0*phase;
            end endmodule";
        let report = VerilogACompiler::default()
            .compile_runtime(source, Some("circular"))
            .unwrap();
        let modulus_entry = report.model.stamp_programs[0]
            .jacobian_programs
            .iter()
            .position(|entry| matches!(entry.col_axis, crate::codegen::ColumnAxis::Node(2)))
            .unwrap();
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "circular", postfix);
            assert_eq!(harness.artifact.prelude_export().is_some(), !postfix);
            harness.reset();
            let first = harness.stamp_value_export(0);
            let second = harness.stamp_value_export(1);
            let integrand_jacobian = harness.jacobian_export(0, 0);
            let modulus_jacobian = harness.jacobian_export(0, modulus_entry);
            harness.store.data_mut().context_mut().analysis_type = 2;
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 1.0);
            for (step, (modulus, expected)) in
                [(2.0, 1.0), (2.0, 1.25), (3.0, 2.5), (4.0, 1.75), (2.0, 2.0)]
                    .into_iter()
                    .enumerate()
            {
                let context = harness.store.data_mut().context_mut();
                context.time = step as f64 * 0.25;
                context.set_timestep(if step == 0 { 0.0 } else { 0.25 });
                context.begin_stateful_evaluation();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 16, modulus);
                for _ in 0..2 {
                    harness.call_assignments();
                    harness.call_prelude();
                    for (export, gain) in [(&first, 1.0), (&second, 2.0)] {
                        assert_eq!(harness.call(export), 0);
                        assert_eq!(
                            harness.read_f64(FRAME_RESULT_OFFSET as usize),
                            gain * expected,
                            "postfix={postfix}; step={step}"
                        );
                    }
                }
                for (export, expected) in [
                    (&integrand_jacobian, if step == 0 { 0.0 } else { 0.25 }),
                    (
                        &modulus_jacobian,
                        -((5.0 + step as f64 * 0.25 - 0.25) / modulus).floor(),
                    ),
                ] {
                    assert_eq!(harness.call(export), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        expected,
                        "postfix={postfix}; step={step}"
                    );
                }
                let context = harness.store.data_mut().context_mut();
                assert_eq!(context.idtmod_origins.len(), 1);
                context.advance_state().unwrap();
                assert_eq!(
                    context.accepted_checkpoint().unwrap().idtmod_origins.len(),
                    1
                );
            }

            // Both emitted plans must identify the solver column of each
            // tangent under a periodic frame. The input moves with p,
            // while m moves only the modulus. A seeded site returns one.
            let sites = crate::device::VerilogADevice::periodic_operator_sites_of(&report.model);
            assert_eq!(sites.len(), 1);
            let mut frame = PeriodicOperatorFrame::new(sites.into());
            frame.prepare(&[3.5], Some(0));
            let context = harness.store.data_mut().context_mut();
            context.periodic_frame = Some(Box::new(frame));
            context.begin_stateful_evaluation();
            harness.call_assignments();
            harness.call_prelude();
            for export in [&integrand_jacobian, &modulus_jacobian] {
                assert_eq!(harness.call(export), 0);
                assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), 1.0);
            }
            let context = harness.store.data().context();
            let record = &context.periodic_frame.as_ref().unwrap().record;
            assert_eq!(record.input_partials[&(0, Node(0))], 1.0);
            assert_eq!(record.input_partials[&(0, Node(2))], 0.0);
            assert!(record.dependent_parameters[0]);
        }
    }

    #[test]
    fn wasm_default_limit_preserves_probe_history_in_automatic_and_postfix_plans() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::vm::VerilogAEvaluationMode as Mode;
        let source = "module bounded(p,n,c); inout p,n,c; electrical p,n,c;
            analog I(p,n)<+$limit(V(p,n),0.25); endmodule";
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "bounded", postfix);
            harness.reset();
            let export = harness.stamp_value_export(0);
            for (mode, proposed, expected, active) in [
                (Mode::NewtonLimited, 0.0, 0.0, 0),
                (Mode::NewtonLimited, 1.0, 0.25, 1),
                (Mode::StaticProbe, 2.0, 2.0, 1),
                (Mode::SmallSignal, 2.0, 2.0, 1),
                (Mode::NewtonLimited, 1.0, 0.5, 1),
                (Mode::NewtonLimited, 1.0, 0.75, 1),
                (Mode::NewtonLimited, 1.0, 1.0, 0),
            ] {
                let context = harness.store.data_mut().context_mut();
                context.evaluation_mode = mode;
                context.begin_stateful_evaluation();
                if mode.limiting_enabled() {
                    context.limiter_active = 0;
                }
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, proposed);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&export), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    expected,
                    "postfix={postfix}; mode={mode:?}"
                );
                assert_eq!(
                    harness.store.data_mut().context_mut().limiter_active,
                    active
                );
            }
        }
    }

    /// The browser's observation module publishes what the machine code's
    /// observation pass does, from the same storage, the unknown a probed
    /// contribution current is solved as included, and refuses storage too
    /// short for what it reads.
    #[test]
    fn the_observation_module_publishes_every_named_variable() {
        use super::abi::{
            FRAME_INTERNAL_VOLTAGES_LEN_OFFSET, FRAME_INTERNAL_VOLTAGES_PTR_OFFSET,
            FRAME_VARIABLES_LEN_OFFSET,
        };

        const EXPORT: &str = "rspice_wasm_jit_value_00000000";
        let source = "module observed(p,n,c); inout p,n,c; electrical p,n,c;
            real unread, slope, after, looped; integer i;
            analog begin
                unread=exp(V(p,n))*3; slope=ddx(unread*V(p,n),V(p)); looped=0;
                for (i=0;i<3;i=i+1) looped=looped+sin(V(p,n)*i);
                I(p,n)<+V(p,n)*V(p,n);
                after=I(p,n)*2+looped;
            end endmodule";
        let report = VerilogACompiler::default()
            .compile_runtime(source, Some("observed"))
            .unwrap();
        let observation =
            super::observation::WasmJitObservation::compile(&report.model, &report.canonical_ir)
                .unwrap();
        let mut device = crate::device::VerilogADevice::try_new_with_canonical_ir(
            "X",
            report.model.clone(),
            &report.canonical_ir,
            &[1, 2, 0],
        )
        .unwrap();
        device.set_internal_node_indices(&[3]);
        let mut harness = FusedKernelHarness::for_source(source, "observed");
        harness.install_observation(&observation);
        let internal = FusedKernelHarness::VOLTAGES + 64;
        let frame = |harness: &mut FusedKernelHarness| {
            harness.reset();
            harness.poke_frame_u32(FRAME_INTERNAL_VOLTAGES_PTR_OFFSET, internal);
            harness.poke_frame_u32(FRAME_INTERNAL_VOLTAGES_LEN_OFFSET, 1);
        };
        let named = ["unread", "slope", "after", "looped"].map(|name| {
            (
                name,
                report
                    .model
                    .variable_names
                    .iter()
                    .position(|known| known == name)
                    .unwrap(),
            )
        });
        for [p, n] in [[0.5, 0.25], [-1.5, 0.75], [2.0, -0.125]] {
            frame(&mut harness);
            for (index, value) in [p, n, 0.0].into_iter().enumerate() {
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + index * 8, value);
            }
            let through = (p - n) * (p - n);
            harness.write_f64(internal as usize, through);
            for (_, slot) in named {
                harness.write_f64(FusedKernelHarness::VARIABLES as usize + slot * 8, f64::NAN);
            }
            let status = harness.call(EXPORT);
            let failure = harness.store.data_mut().take_error();
            assert_eq!(status, super::WASM_JIT_STATUS_OK, "{failure:?}");
            device.update_all_voltages(&[p, n, through]);
            device.try_evaluate().unwrap();
            device.observe_variables(&report.canonical_ir).unwrap();
            assert_ne!(device.variable("after"), device.variable("looped"));
            for (name, slot) in named {
                let browser = harness.read_f64(FusedKernelHarness::VARIABLES as usize + slot * 8);
                let native = device.variable(name).unwrap();
                assert_eq!(
                    browser.to_bits(),
                    native.to_bits(),
                    "{name} at {p}, {n}: {browser} {native}"
                );
            }
        }
        for length in [
            FRAME_VARIABLES_LEN_OFFSET,
            FRAME_INTERNAL_VOLTAGES_LEN_OFFSET,
        ] {
            frame(&mut harness);
            harness.poke_frame_u32(length, 0);
            assert_ne!(harness.call(EXPORT), super::WASM_JIT_STATUS_OK);
        }
    }

    #[test]
    fn wasm_observation_coverage_matches_published_variables() {
        for (expression, has_limiter) in [
            ("V(p,n)", false),
            ("$limit(V(p,n),0.25)", true),
            ("$limit(V(p,n),clip)", true),
            ("$limit(V(n,p),\"clip\",\"typed\",-1.0)", true),
        ] {
            let source = format!(
                "module observed(p,n,c); inout p,n,c; electrical p,n,c;
                 real limited, observed;
                 analog function real clip; input real proposed,previous;
                   clip=min(proposed,previous+0.25); endfunction
                 analog begin limited={expression}; observed=3*limited;
                   I(p,n)<+limited*limited; end endmodule"
            );
            let report = VerilogACompiler::default()
                .compile_runtime(&source, Some("observed"))
                .unwrap();
            let slot = report
                .model
                .variable_names
                .iter()
                .position(|name| name == "observed")
                .expect("declared observable variable");
            let offset = FusedKernelHarness::VARIABLES as usize + slot * size_of::<f64>();
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "observed", postfix);
                let published = harness.executable.publishes_observable_variables();
                assert_eq!(published, postfix || has_limiter, "{expression}");
                harness.reset();
                for (proposal, expected) in [(0.0, 0.0), (1.0, 0.75)] {
                    harness.write_f64(offset, f64::NAN);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, proposal);
                    harness
                        .store
                        .data_mut()
                        .context_mut()
                        .begin_stateful_evaluation();
                    harness.call_assignments();
                    harness.call_prelude();
                    let value = harness.stamp_value_export(0);
                    assert_eq!(harness.call(&value), 0);
                    let observed = harness.read_f64(offset);
                    if published {
                        assert_eq!(
                            observed,
                            if has_limiter {
                                expected
                            } else {
                                3.0 * proposal
                            }
                        );
                    } else {
                        assert!(observed.is_nan(), "CFG readback still requires observation");
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_nonlinear_limit_reuses_previous_newton_history_for_derivatives() {
        use super::abi::FRAME_RESULT_OFFSET;
        for body in [
            "limited=$limit(V(p,n),0.25); I(p,n)<+limited*limited;",
            "limited=pow($limit(V(p,n),0.25),2); I(p,n)<+limited;",
            "I(p,n)<+pow($limit(V(p,n),0.25),2);",
            "I(p,n)<+pow($limit(V(p,n),clip),2);",
            "I(p,n)<+pow($limit(V(n,p),\"clip\",\"typed\",-1.0),2);",
        ] {
            let source = format!(
                "module bounded(p,n,c); inout p,n,c; electrical p,n,c; real limited; analog function real clip; input real proposed,previous; clip=min(proposed,previous+0.25); endfunction analog begin {body} end endmodule"
            );
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "bounded", postfix);
                harness.reset();
                let value = harness.stamp_value_export(0);
                let derivative = harness.jacobian_export(0, 0);
                let correction = harness
                    .executable
                    .export(WasmJitExecutableEntry::LimiterCorrection(0))
                    .expect("limiter correction export")
                    .to_owned();
                for (proposed, limited) in
                    [(0.0, 0.0), (1.0, 0.25), (1.0, 0.5), (1.0, 0.75), (1.0, 1.0)]
                {
                    harness
                        .store
                        .data_mut()
                        .context_mut()
                        .begin_stateful_evaluation();
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, proposed);
                    harness.call_assignments();
                    harness.call_prelude();
                    for _ in 0..2 {
                        assert_eq!(harness.call(&value), 0);
                        assert_eq!(
                            harness.read_f64(FRAME_RESULT_OFFSET as usize),
                            limited * limited,
                            "{body}; postfix={postfix}"
                        );
                        assert_eq!(harness.call(&correction), 0);
                        let correction = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        assert_eq!(
                            correction,
                            2.0 * limited * (limited - proposed),
                            "{body}; postfix={postfix}"
                        );
                        assert_eq!(
                            2.0 * limited * proposed - limited * limited + correction,
                            limited * limited
                        );
                        assert_eq!(harness.call(&derivative), 0);
                        assert_eq!(
                            harness.read_f64(FRAME_RESULT_OFFSET as usize),
                            2.0 * limited,
                            "{body}; postfix={postfix}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn nonlinear_branch_reaches_both_wasm_plans() {
        use super::abi::{FRAME_RESULT_OFFSET, FRAME_TEMPERATURE_OFFSET};
        use super::nonlinear_branch::{FORMS, POINTS, check, expected};
        use crate::codegen::{ColumnAxis, StampIndex};
        for &(form, body) in FORMS {
            let source = format!("module dut(x,y); inout x,y; electrical x,y; {body} endmodule");
            let report = VerilogACompiler::default()
                .compile_runtime(&source, None)
                .unwrap();
            let stamp = &report.model.stamp_programs[0];
            for postfix in [false, true] {
                let mut h = FusedKernelHarness::for_source_with_plan(&source, "dut", postfix);
                for point @ [x, y, kelvin] in POINTS {
                    let [i, g, _, c] = expected(point);
                    h.reset();
                    h.write_f64(FRAME_TEMPERATURE_OFFSET as usize, kelvin);
                    h.write_f64(FusedKernelHarness::VOLTAGES as usize, x);
                    h.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, y);
                    h.store.data_mut().context_mut().begin_stateful_evaluation();
                    h.call_assignments();
                    h.call_prelude();
                    let mut value = |role| {
                        let export = h.executable.export(role).unwrap().to_owned();
                        assert_eq!(h.call(&export), 0, "{form}, postfix={postfix}");
                        h.read_f64(FRAME_RESULT_OFFSET as usize)
                    };
                    check(form, point, value(WasmJitExecutableEntry::StampValue(0)), i);
                    for (reactive, entries, slope) in [
                        (false, &stamp.jacobian_programs, g),
                        (true, &stamp.reactive_jacobians, c),
                    ] {
                        let mut matrix = [[0.0; 2]; 2];
                        for (entry, derivative) in entries.iter().enumerate() {
                            let ColumnAxis::Node(column) = derivative.col_axis else {
                                panic!("expected voltage axis")
                            };
                            let StampIndex::Terminal(row) = derivative.row else {
                                panic!("expected terminal row")
                            };
                            matrix[row][column] += derivative.sign
                                * value(if reactive {
                                    WasmJitExecutableEntry::ReactiveJacobian { stamp: 0, entry }
                                } else {
                                    WasmJitExecutableEntry::Jacobian { stamp: 0, entry }
                                });
                        }
                        for (row, sign) in matrix.into_iter().zip([1.0, -1.0]) {
                            check(form, point, row[0], sign * slope);
                            check(form, point, row[1], -sign * slope);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_reactive_stamping_holds_external_derivative_coefficients_at_the_bias_point() {
        use super::abi::FRAME_RESULT_OFFSET;
        for (expression, capacitances) in [
            ("V(p,n)*ddt(V(p,n))", [3.0, -2.0]),
            ("V(c,n)*ddt(V(p,n))", [2.0, -4.0]),
            ("ddt(V(p,n))/V(c,n)", [0.5, -0.25]),
            ("((V(c,n)>0)?2.0:4.0)*ddt(V(p,n))", [2.0, 4.0]),
            ("(2.0+V(c,n))*ddt(V(p,n)*V(p,n))", [24.0, 8.0]),
        ] {
            let source = format!(
                "module weighted_derivative(p,n,c); inout p,n,c; electrical p,n,c; analog I(p,n)<+{expression}; endmodule"
            );
            let report = VerilogACompiler::default()
                .compile_runtime(&source, Some("weighted_derivative"))
                .unwrap();
            // Both production CFG lowering and the canonical MIR fallback must
            // preserve the held tangent. Execute both through an independent VM.
            for postfix in [false, true] {
                let mut harness = FusedKernelHarness::for_source_with_plan(
                    &source,
                    "weighted_derivative",
                    postfix,
                );
                harness.reset();
                for (bias, capacitance) in [[3.0, 0.0, 2.0], [-2.0, 0.0, -4.0]]
                    .into_iter()
                    .zip(capacitances)
                {
                    for (node, value) in bias.into_iter().enumerate() {
                        harness.write_f64(
                            FusedKernelHarness::VOLTAGES as usize + node * size_of::<f64>(),
                            value,
                        );
                    }
                    harness.call_assignments();
                    harness.call_prelude();
                    let entries = &report.model.stamp_programs[0].reactive_jacobians;
                    assert!(!entries.is_empty());
                    for (entry, derivative) in entries.iter().enumerate() {
                        let expected = match derivative.col_axis {
                            crate::codegen::ColumnAxis::Node(0) => capacitance,
                            crate::codegen::ColumnAxis::Node(1) => -capacitance,
                            _ => 0.0,
                        };
                        let export = harness
                            .executable
                            .export(WasmJitExecutableEntry::ReactiveJacobian { stamp: 0, entry })
                            .unwrap()
                            .to_owned();
                        assert_eq!(harness.call(&export), 0);
                        assert_eq!(
                            harness.read_f64(FRAME_RESULT_OFFSET as usize),
                            expected,
                            "{expression}; postfix={postfix}; entry={entry}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_discontinuity_preserves_degree_flags_and_resets_in_both_plans() {
        let source = "module hints(p,n); inout p,n; electrical p,n; parameter real degree=0; analog begin if(V(p,n)>0) $discontinuity(degree); if(V(p,n)>1) $discontinuity(-1); I(p,n)<+V(p,n); end endmodule";
        let report = VerilogACompiler::default()
            .compile_runtime(source, Some("hints"))
            .unwrap();
        let slot = report
            .model
            .variable_names
            .iter()
            .position(|name| name == crate::analog_tasks::DISCONTINUITY_SLOT)
            .unwrap();
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "hints", postfix);
            harness.reset();
            for (degree, voltage, expected) in [
                (-1.0, 1.0, 2.0),
                (0.0, 1.0, 1.0),
                (2.0, 2.0, 3.0),
                (0.5, 1.0, 4.0),
                (f64::INFINITY, 1.0, 4.0),
                (-2.0, 0.0, 0.0),
                (3.0, 1.0, 1.0),
            ] {
                harness.write_f64(FusedKernelHarness::PARAMETERS as usize, degree);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                harness.call_assignments();
                assert_eq!(
                    harness.read_f64(FusedKernelHarness::VARIABLES as usize + slot * 8),
                    expected,
                    "postfix={postfix}, degree={degree}, voltage={voltage}"
                );
            }
        }
    }

    #[test]
    fn wasm_indirect_sources_export_analysis_constant_activation_in_both_plans() {
        use super::abi::FRAME_RESULT_OFFSET;

        let source = "module gated(p,n); inout p,n; electrical p,n;
            parameter integer en=1;
            analog if(en) V(p,n): V(p,n)==3;
            endmodule";
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "gated", postfix);
            harness.reset();
            let condition = harness
                .executable
                .export(WasmJitExecutableEntry::StaticCondition(0))
                .expect("indirect source exposes its structural activation condition")
                .to_owned();
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 0.25);
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
            for enabled in [1.0, 0.0, 1.0] {
                harness.write_f64(FusedKernelHarness::PARAMETERS as usize, enabled);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&condition), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    enabled,
                    "postfix={postfix}, enabled={enabled}"
                );
                if enabled != 0.0 {
                    let residual = harness.stamp_value_export(0);
                    assert_eq!(harness.call(&residual), 0);
                    assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), -2.75);
                }
            }
        }
    }

    /// A conditional inside a contribution's value is the value: a potential
    /// source stays active whichever arm runs, and a flow source stays a flow
    /// source. Only a statement guard exports an activation condition, and it
    /// is that guard alone.
    #[test]
    fn wasm_a_conditional_value_keeps_its_potential_source_in_both_plans() {
        use super::abi::FRAME_RESULT_OFFSET;

        // Each value is (k <= 1, k > 1) with both nodes held at 0 V.
        for (body, guarded, value) in [
            ("V(o) <+ (k > 1) ? 2.0 : 0.0;", false, (0.0, 2.0)),
            ("V(o) <+ (k > 1) ? 0.0 : 2.0;", false, (2.0, 0.0)),
            ("if (en) V(o) <+ (k > 1) ? 2.0 : 0.0;", true, (0.0, 2.0)),
            ("V(o) <+ (V(s) > 10) ? 2.0 : 0.0*V(s);", false, (0.0, 0.0)),
            ("I(o, s) <+ (k > 1) ? V(o, s) : 0.0;", false, (0.0, 0.0)),
        ] {
            let source = format!(
                "module vx(o, s); inout o, s; electrical o, s;
                parameter real k = 0; parameter integer en = 1;
                analog begin {body} end endmodule"
            );
            for postfix in [false, true] {
                let mut harness = FusedKernelHarness::for_source_with_plan(&source, "vx", postfix);
                harness.reset();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 0.0);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
                let condition = harness
                    .executable
                    .export(WasmJitExecutableEntry::StaticCondition(0))
                    .map(str::to_owned);
                assert_eq!(condition.is_some(), guarded, "{body}; postfix={postfix}");
                for (k, en) in [(0.5, 1.0), (2.0, 1.0), (0.5, 0.0)] {
                    harness.write_f64(FusedKernelHarness::PARAMETERS as usize, k);
                    harness.write_f64(FusedKernelHarness::PARAMETERS as usize + 8, en);
                    harness.call_assignments();
                    harness.call_prelude();
                    if let Some(condition) = &condition {
                        assert_eq!(harness.call(condition), 0);
                        assert_eq!(
                            harness.read_f64(FRAME_RESULT_OFFSET as usize),
                            en,
                            "{body}; postfix={postfix}, k={k}, en={en}"
                        );
                    }
                    if guarded && en == 0.0 {
                        continue;
                    }
                    let residual = harness.stamp_value_export(0);
                    assert_eq!(harness.call(&residual), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        if k > 1.0 { value.1 } else { value.0 },
                        "{body}; postfix={postfix}, k={k}, en={en}"
                    );
                }
            }
        }

        // Both arms of an `if`/`else` are guarded statements on one branch:
        // exactly one is active, and it holds its own value.
        let source = "module vx(o, s); inout o, s; electrical o, s;
            parameter real k = 0;
            analog begin if (k > 1) V(o) <+ 2.0; else V(o) <+ 0.0; end endmodule";
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "vx", postfix);
            harness.reset();
            let conditions: Vec<String> = (0..2)
                .map(|stamp| {
                    harness
                        .executable
                        .export(WasmJitExecutableEntry::StaticCondition(stamp))
                        .expect("each arm exports its guard")
                        .to_owned()
                })
                .collect();
            for k in [0.5, 2.0] {
                harness.write_f64(FusedKernelHarness::PARAMETERS as usize, k);
                harness.call_assignments();
                harness.call_prelude();
                for (stamp, (condition, value)) in conditions.iter().zip([2.0, 0.0]).enumerate() {
                    assert_eq!(harness.call(condition), 0);
                    let active = (k > 1.0) == (stamp == 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        if active { 1.0 } else { 0.0 },
                        "postfix={postfix}, k={k}, stamp {stamp}"
                    );
                    if !active {
                        continue;
                    }
                    let residual = harness.stamp_value_export(stamp);
                    assert_eq!(harness.call(&residual), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        value,
                        "postfix={postfix}, k={k}, stamp {stamp}"
                    );
                }
            }
        }
    }

    #[test]
    fn wasm_potential_sources_preserve_branch_identity_in_both_plans() {
        use super::abi::{
            FRAME_BRANCH_UNKNOWNS_LEN_OFFSET, FRAME_BRANCH_UNKNOWNS_PTR_OFFSET, FRAME_RESULT_OFFSET,
        };
        use crate::codegen::ColumnAxis;
        for (declarations, body, branches, derivatives) in [
            (
                "branch(p) a,b;",
                "V(a)<+2*I(a); V(b)<+3*I(b);",
                2,
                [[2.0, 0.0], [0.0, 3.0]],
            ),
            (
                "branch(p) a;",
                "V(a)<+2*I(a); V(p)<+3*I(p);",
                2,
                [[2.0, 0.0], [0.0, 3.0]],
            ),
            (
                "branch(p) a,b;",
                "V(a)<+2*I(a)+I(b); V(b)<+I(a)+3*I(b);",
                2,
                [[2.0, 1.0], [1.0, 3.0]],
            ),
            (
                "branch(p) a;",
                "V(a)<+2*I(a); V(a)<+3*I(a);",
                1,
                [[2.0, 0.0], [3.0, 0.0]],
            ),
            (
                "electrical g; ground g;",
                "V(p)<+2*I(p); V(g,p)<+3*I(g,p);",
                1,
                [[2.0, 0.0], [3.0, 0.0]],
            ),
            (
                "branch(p) a,b;",
                "V(a)<+I(a)+ddx(I(a)*I(b),I(b)); V(b)<+3*I(b)+ddx(I(a)*I(a),I(b));",
                2,
                [[2.0, 0.0], [0.0, 3.0]],
            ),
        ] {
            let source = format!(
                "module parallel(p); inout p; electrical p; {declarations} analog begin {body} end endmodule"
            );
            let report = VerilogACompiler::default()
                .compile_runtime(&source, Some("parallel"))
                .unwrap();
            assert_eq!(report.model.branch_sources.len(), branches);
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "parallel", postfix);
                harness.reset();
                let currents = FusedKernelHarness::VOLTAGES + 64;
                harness.poke_frame_u32(FRAME_BRANCH_UNKNOWNS_PTR_OFFSET, currents);
                harness.poke_frame_u32(FRAME_BRANCH_UNKNOWNS_LEN_OFFSET, branches as u32);
                harness.write_f64(currents as usize, 1.0);
                harness.write_f64(currents as usize + 8, 2.0);
                harness.call_assignments();
                harness.call_prelude();
                for (stamp, program) in report.model.stamp_programs.iter().enumerate() {
                    let export = harness.stamp_value_export(stamp);
                    assert_eq!(harness.call(&export), 0);
                    let value = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                    let expected = derivatives[stamp][0] + 2.0 * derivatives[stamp][1];
                    assert!(
                        (value - expected).abs() < 1e-12,
                        "{body}; postfix={postfix}, stamp={stamp}: {value} != {expected}"
                    );
                    let mut actual = [0.0; 2];
                    for (entry, jacobian) in program.jacobian_programs.iter().enumerate() {
                        let export = harness.jacobian_export(stamp, entry);
                        assert_eq!(harness.call(&export), 0);
                        let value = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        match jacobian.col_axis {
                            ColumnAxis::Branch(column) => actual[column] = value,
                            ColumnAxis::Node(_) => assert_eq!(value, 0.0),
                        }
                    }
                    assert_eq!(actual, derivatives[stamp], "{body}; postfix={postfix}");
                }
            }
        }
    }

    #[test]
    fn wasm_hierarchy_port_currents_keep_instance_jacobians_in_both_plans() {
        use super::abi::{
            FRAME_INTERNAL_VOLTAGES_LEN_OFFSET, FRAME_INTERNAL_VOLTAGES_PTR_OFFSET,
            FRAME_RESULT_OFFSET,
        };
        use crate::codegen::{ColumnAxis, StampIndex};
        let source = "module child(p,q); inout p,q; electrical p,q; parameter real gain=1;
            analog begin if(gain>0) I(p)<+gain*V(p); I(q)<+3*I(<p>); end endmodule
            module top(p,q); inout p,q; electrical p,q;
            child #(.gain(1)) a(p,q); child #(.gain(2)) b(p,q); endmodule";
        let report = VerilogACompiler::default()
            .compile_runtime(source, Some("top"))
            .unwrap();
        assert_eq!(report.model.internal_state_nodes.len(), 2);
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "top", postfix);
            harness.reset();
            let internal = FusedKernelHarness::VOLTAGES + 64;
            harness.poke_frame_u32(FRAME_INTERNAL_VOLTAGES_PTR_OFFSET, internal);
            harness.poke_frame_u32(FRAME_INTERNAL_VOLTAGES_LEN_OFFSET, 2);
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 1.0);
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 0.0);
            harness.write_f64(internal as usize, 0.0);
            harness.write_f64(internal as usize + 8, 0.0);
            // The host supplies resolved instance overrides, just as the
            // browser worker does after its parameter-default pass.
            assert_eq!(report.model.parameters.len(), 2);
            for (index, value) in [1.0, 2.0].into_iter().enumerate() {
                harness.write_f64(FusedKernelHarness::PARAMETERS as usize + 8 * index, value);
            }
            harness.call_assignments();
            harness.call_prelude();
            let mut matrix = [[0.0; 4]; 4];
            let mut residual = [0.0; 4];
            for (stamp, program) in report.model.stamp_programs.iter().enumerate() {
                let export = harness.stamp_value_export(stamp);
                assert_eq!(harness.call(&export), 0);
                let value = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                let rows = program
                    .stamp_locations
                    .iter()
                    .filter_map(|location| {
                        let row = match location.row {
                            StampIndex::Terminal(row) => row,
                            StampIndex::Internal(row) => row + 2,
                            StampIndex::Ground => return None,
                            StampIndex::Branch(_) => panic!("unexpected potential source"),
                        };
                        Some((row, -location.sign))
                    })
                    .collect::<Vec<_>>();
                for &(row, sign) in &rows {
                    residual[row] += sign * value;
                }
                for (entry, derivative) in program.jacobian_programs.iter().enumerate() {
                    let ColumnAxis::Node(col) = derivative.col_axis else {
                        panic!("unexpected branch axis")
                    };
                    let export = harness.jacobian_export(stamp, entry);
                    assert_eq!(harness.call(&export), 0);
                    let value = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                    let row = match derivative.row {
                        StampIndex::Terminal(row) => row,
                        StampIndex::Internal(row) => row + 2,
                        StampIndex::Ground => continue,
                        StampIndex::Branch(_) => panic!("unexpected potential source"),
                    };
                    matrix[row][col] += derivative.sign * value;
                }
            }
            for row in 0..4 {
                assert!((matrix[row][0] - residual[row]).abs() < 1e-12);
            }
            for pivot in (2..4).rev() {
                assert!((matrix[pivot][pivot] - 1.0).abs() < 1e-12, "{matrix:?}");
                for row in 0..pivot {
                    for col in 0..pivot {
                        matrix[row][col] -=
                            matrix[row][pivot] * matrix[pivot][col] / matrix[pivot][pivot];
                    }
                }
            }
            assert!((matrix[0][0] - 3.0).abs() < 1e-12, "{matrix:?}");
            assert!((matrix[1][0] - 9.0).abs() < 1e-12, "{matrix:?}");
        }
    }

    #[test]
    fn wasm_flow_probes_use_simultaneous_current_unknowns_in_both_plans() {
        use super::abi::{
            FRAME_INTERNAL_VOLTAGES_LEN_OFFSET, FRAME_INTERNAL_VOLTAGES_PTR_OFFSET,
            FRAME_RESULT_OFFSET,
        };
        use crate::codegen::ColumnAxis;
        let source = "module flow(p,n,q); inout p,n,q; electrical p,n,q; analog begin I(q,n)<+3*I(p,n); I(p,n)<+2*V(p,n)+0.1*I(p,n); end endmodule";
        let report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        assert_eq!(report.model.internal_state_nodes.len(), 1);
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "flow", postfix);
            harness.reset();
            let internal = FusedKernelHarness::VOLTAGES + 64;
            harness.poke_frame_u32(FRAME_INTERNAL_VOLTAGES_PTR_OFFSET, internal);
            harness.poke_frame_u32(FRAME_INTERNAL_VOLTAGES_LEN_OFFSET, 1);
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 1.0);
            harness.write_f64(internal as usize, -2.0 / 0.9);
            harness.call_assignments();
            harness.call_prelude();
            for (stamp, expected) in [6.0 / 0.9, 2.0 / 0.9, -2.0 / 0.9, -2.0 / 0.9]
                .into_iter()
                .enumerate()
            {
                let export = harness.stamp_value_export(stamp);
                assert_eq!(harness.call(&export), 0);
                assert!((harness.read_f64(FRAME_RESULT_OFFSET as usize) - expected).abs() < 1e-12);
                for (entry, derivative) in report.model.stamp_programs[stamp]
                    .jacobian_programs
                    .iter()
                    .enumerate()
                {
                    let expected = match (stamp, derivative.col_axis) {
                        (0, ColumnAxis::Node(3)) => -3.0,
                        (1, ColumnAxis::Node(0)) => 2.0,
                        (1, ColumnAxis::Node(1)) => -2.0,
                        (1, ColumnAxis::Node(3)) => -0.1,
                        (2 | 3, ColumnAxis::Node(3)) => 1.0,
                        _ => panic!("unexpected current-probe derivative"),
                    };
                    let export = harness.jacobian_export(stamp, entry);
                    assert_eq!(harness.call(&export), 0);
                    assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), expected);
                }
            }
        }
    }

    #[test]
    fn wasm_implicit_integrator_uses_its_solver_unknown_in_both_plans() {
        for expression in ["idt(V(p,n))", "laplace_nd(V(p,n),'{1},'{0,1})"] {
            let source = format!(
                "module implicit_integrator(p,n); inout p,n; electrical p,n; parameter integer enabled=1; analog I(p)<+(enabled ? {expression} : 0.25); endmodule"
            );
            verify_implicit_integrator(&source);
        }
    }

    fn verify_implicit_integrator(source: &str) {
        use super::abi::{
            FRAME_INTERNAL_VOLTAGES_LEN_OFFSET, FRAME_INTERNAL_VOLTAGES_PTR_OFFSET,
            FRAME_RESULT_OFFSET,
        };
        use crate::codegen::ColumnAxis;
        let report = VerilogACompiler::default()
            .compile_runtime(source, Some("implicit_integrator"))
            .unwrap();
        for postfix in [false, true] {
            let mut harness =
                FusedKernelHarness::for_source_with_plan(source, "implicit_integrator", postfix);
            for enabled in [1.0, 0.0, 1.0] {
                harness.reset();
                let internal = FusedKernelHarness::VOLTAGES + 64;
                harness.poke_frame_u32(FRAME_INTERNAL_VOLTAGES_PTR_OFFSET, internal);
                harness.poke_frame_u32(FRAME_INTERNAL_VOLTAGES_LEN_OFFSET, 1);
                harness.write_f64(FusedKernelHarness::PARAMETERS as usize, enabled);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 2.0);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, 1.5);
                harness.write_f64(internal as usize, 9.0);
                harness.call_assignments();
                harness.call_prelude();
                let on = enabled > 0.0;
                for (stamp, expected) in [if on { 9.0 } else { 0.25 }, if on { -0.5 } else { 9.0 }]
                    .into_iter()
                    .enumerate()
                {
                    let export = harness.stamp_value_export(stamp);
                    assert_eq!(harness.call(&export), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        expected,
                        "postfix={postfix}, enabled={enabled}, stamp={stamp}"
                    );
                    for (entry, derivative) in report.model.stamp_programs[stamp]
                        .jacobian_programs
                        .iter()
                        .enumerate()
                    {
                        let expected = match (stamp, derivative.col_axis, on) {
                            (0, ColumnAxis::Node(2), true)
                            | (1, ColumnAxis::Node(1), true)
                            | (1, ColumnAxis::Node(2), false) => 1.0,
                            (1, ColumnAxis::Node(0), true) => -1.0,
                            _ => 0.0,
                        };
                        let export = harness.jacobian_export(stamp, entry);
                        assert_eq!(harness.call(&export), 0);
                        assert_eq!(
                            harness.read_f64(FRAME_RESULT_OFFSET as usize),
                            expected,
                            "postfix={postfix}, enabled={enabled}, stamp={stamp}, entry={entry}"
                        );
                    }
                }
                for (entry, derivative) in report.model.stamp_programs[1]
                    .reactive_jacobians
                    .iter()
                    .enumerate()
                {
                    let expected = if on && matches!(derivative.col_axis, ColumnAxis::Node(2)) {
                        1.0
                    } else {
                        0.0
                    };
                    let export = harness
                        .executable
                        .export(WasmJitExecutableEntry::ReactiveJacobian { stamp: 1, entry })
                        .unwrap()
                        .to_owned();
                    assert_eq!(harness.call(&export), 0);
                    assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), expected);
                }
            }
        }
    }

    #[test]
    fn wasm_homogeneous_math_preserves_extreme_scales() {
        use super::abi::FRAME_RESULT_OFFSET;
        for op in ["hypot", "atan2"] {
            for derivative in 0..3 {
                let expression = format!("{op}(V(p),V(q))");
                let expression = match derivative {
                    1 => format!("ddx({expression},V(p))"),
                    2 => format!("ddx({expression},V(q))"),
                    _ => expression,
                };
                let source = format!(
                    "module planar(p,q); inout p,q; electrical p,q; analog I(p)<+{expression}; endmodule"
                );
                for postfix in [false, true] {
                    let mut harness =
                        FusedKernelHarness::for_source_with_plan(&source, "planar", postfix);
                    let mut entries = vec![(harness.stamp_value_export(0), 0)];
                    {
                        let report = VerilogACompiler::default()
                            .compile_runtime(&source, Some("planar"))
                            .unwrap();
                        for (index, entry) in report.model.stamp_programs[0]
                            .jacobian_programs
                            .iter()
                            .enumerate()
                        {
                            let expected_index = match entry.col_axis {
                                crate::codegen::ColumnAxis::Node(0) => 1,
                                crate::codegen::ColumnAxis::Node(1) => 2,
                                _ => panic!("unexpected planar column"),
                            };
                            entries.push((harness.jacobian_export(0, index), expected_index));
                        }
                    }
                    for scale in [1e-200, 1e-100, 1.0, 1e100, 1e200, 8e307] {
                        for (a, b) in [(-1.0_f64, 2.0_f64), (0.0, -2.0), (1.0, -1.0), (1.0, 1.0)] {
                            let (p, q) = (a * scale, b * scale);
                            let expected = if op == "hypot" {
                                let r = a.hypot(b);
                                [p.hypot(q), a / r, b / r]
                            } else {
                                let d = a * a + b * b;
                                [p.atan2(q), (b / d) / scale, (-a / d) / scale]
                            };
                            let d = a * a + b * b;
                            let hessian = if op == "hypot" {
                                let r = a.hypot(b);
                                let factor = (1.0 / (r * r * r)) / scale;
                                [b * b * factor, -a * b * factor, a * a * factor]
                            } else {
                                let factor = ((1.0 / (d * d)) / scale) / scale;
                                [
                                    -2.0 * a * b * factor,
                                    (a * a - b * b) * factor,
                                    2.0 * a * b * factor,
                                ]
                            };
                            let outputs = match derivative {
                                1 => [expected[1], hessian[0], hessian[1]],
                                2 => [expected[2], hessian[1], hessian[2]],
                                _ => expected,
                            };
                            harness.reset();
                            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, p);
                            harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, q);
                            harness.call_assignments();
                            harness.call_prelude();
                            for (entry, expected_index) in &entries {
                                if derivative != 0
                                    && *expected_index != 0
                                    && !(1e-100..=1e100).contains(&scale)
                                {
                                    continue;
                                }
                                let expected = outputs[*expected_index];
                                assert_eq!(harness.call(entry), 0, "{expression} at {p},{q}");
                                let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                                if expected == 0.0 {
                                    assert_eq!(actual, expected);
                                } else {
                                    assert!(
                                        (actual / expected - 1.0).abs() < 1e-12,
                                        "{expression}, postfix={postfix}, entry={entry} at {p:e},{q:e}: expected {expected:e}, got {actual:e}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_quotient_range_large_gain() {
        assert_large_gain_derivative("ddx(1e308/(1e308*V(p)),V(p))", 0.01, 1.0, -1e4, 2e6);
    }

    #[test]
    fn wasm_quotient_range_large_canceling_terms() {
        assert_large_gain_derivative(
            "ddx(1.6e308*V(p)/(3*V(p)-1),V(p))",
            1.0,
            1.0,
            -4e307,
            1.2e308,
        );
    }

    #[test]
    fn wasm_quotient_range_tiny_proportional_cancellation() {
        assert_large_gain_derivative("ddx(V(p)/V(p),V(p))", 1e-309, 1.0, 0.0, 0.0);
        for expression in ["ddx((2*V(p))/(3*V(p)),V(p))", "ddx((5*V(p))/(7*V(p)),V(p))"] {
            for bias in [-1e-309, 1e-309, 1e-100, 1.0] {
                assert_large_gain_derivative(expression, bias, 1.0, 0.0, 0.0);
            }
        }
    }

    #[test]
    fn wasm_quotient_range_rescued_tiny_tangent() {
        assert_large_gain_derivative(
            "ddx(1e308/(1e200+1e-200*V(p)),V(p))",
            0.0,
            1.0,
            -1e-292,
            0.0,
        );
    }

    #[test]
    fn wasm_large_gain_hypot_keeps_finite_curvature() {
        for gain in [1e-200_f64, 1.0, 1e200, -1e200] {
            let slope = gain.abs() / std::f64::consts::SQRT_2;
            assert_large_gain_derivative(
                &format!("ddx(hypot({gain:e}*V(p),{gain:e}*V(q)),V(p))"),
                1.0,
                1.0,
                slope,
                slope / 2.0,
            );
        }
        for (a, b) in [(1e150_f64, 1e-150_f64), (1e-150, 1e150)] {
            let base = format!("hypot({a:e}*V(p),{b:e}*V(q))");
            for (axis, value, curvature) in [
                (
                    "p",
                    a / std::f64::consts::SQRT_2,
                    (a * a) / (2.0 * std::f64::consts::SQRT_2),
                ),
                (
                    "q",
                    b / std::f64::consts::SQRT_2,
                    -(a * b) / (2.0 * std::f64::consts::SQRT_2),
                ),
            ] {
                assert_large_gain_derivative(
                    &format!("ddx({base},V({axis}))"),
                    1.0 / a,
                    1.0 / b,
                    value,
                    curvature,
                );
            }
        }
    }

    fn assert_large_gain_derivative(expression: &str, p: f64, q: f64, value: f64, slope: f64) {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = format!(
            "module gain(p,q); inout p,q; electrical p,q; analog I(p)<+{expression}; endmodule"
        );
        let report = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap();
        let column = report.model.stamp_programs[0]
            .jacobian_programs
            .iter()
            .position(|entry| matches!(entry.col_axis, crate::codegen::ColumnAxis::Node(0)))
            .unwrap();
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(&source, "gain", postfix);
            harness.reset();
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, p);
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, q);
            harness.call_assignments();
            harness.call_prelude();
            for (entry, expected) in [
                (harness.stamp_value_export(0), value),
                (harness.jacobian_export(0, column), slope),
            ] {
                assert_eq!(
                    harness.call(&entry),
                    0,
                    "{expression}, postfix={postfix}, {entry}"
                );
                let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                if expected == 0.0 {
                    assert_eq!(actual, expected, "{expression}, postfix={postfix}, {entry}");
                } else {
                    assert!(
                        (actual / expected - 1.0).abs() < 1e-12,
                        "{expression}, postfix={postfix}, {entry}: expected {expected:e}, got {actual:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn wasm_inverse_hyperbolic_gain_keeps_finite_curvature() {
        for (op, p) in [("asinh", 1.25_f64), ("asinh", -1.25), ("acosh", 1.25)] {
            let expr = format!("{op}(V(p)*1e200)");
            let x = p * 1e200;
            let value = if op == "asinh" { x.asinh() } else { x.acosh() };
            assert_large_gain_derivative(&expr, p, 0.0, value, 0.8);
            assert_large_gain_derivative(
                &format!("ddx({expr},V(p))"),
                p,
                0.0,
                0.8,
                -0.64 * p.signum(),
            );
        }
    }

    #[test]
    fn wasm_quotient_derivatives_preserve_representable_results() {
        use super::abi::FRAME_RESULT_OFFSET;
        for derivative in [false, true] {
            let expression = if derivative {
                "ddx(1e308/V(p),V(p))"
            } else {
                "1e308/V(p)"
            };
            let source = format!(
                "module quotient(p); inout p; electrical p; analog I(p)<+{expression}; endmodule"
            );
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "quotient", postfix);
                for p in [-1e200_f64, -1e100, 1e100, 1e200] {
                    let q = 1e308 / p;
                    let slope = -q / p;
                    let curvature = (-2.0 * slope) / p;
                    let outputs = if derivative {
                        [slope, curvature]
                    } else {
                        [q, slope]
                    };
                    harness.reset();
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, p);
                    harness.call_assignments();
                    harness.call_prelude();
                    for (entry, expected) in [
                        (harness.stamp_value_export(0), outputs[0]),
                        (harness.jacobian_export(0, 0), outputs[1]),
                    ] {
                        assert_eq!(harness.call(&entry), 0);
                        let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        assert!(
                            (actual / expected - 1.0).abs() < 1e-12,
                            "{expression}, postfix={postfix}, {entry}, p={p:e}: expected {expected:e}, got {actual:e}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_quotient_mixed_partials_preserve_representable_results() {
        use super::abi::FRAME_RESULT_OFFSET;
        for derivative in 0..3 {
            let expression = "1e200*V(p)*V(p)/(V(q)*V(q))";
            let expression = match derivative {
                1 => format!("ddx({expression},V(p))"),
                2 => format!("ddx({expression},V(q))"),
                _ => expression.into(),
            };
            let source = format!(
                "module quotient(p,q); inout p,q; electrical p,q; analog I(p)<+{expression}; endmodule"
            );
            let report = VerilogACompiler::default()
                .compile_runtime(&source, None)
                .unwrap();
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "quotient", postfix);
                let mut entries = vec![(harness.stamp_value_export(0), 0)];
                for (index, entry) in report.model.stamp_programs[0]
                    .jacobian_programs
                    .iter()
                    .enumerate()
                {
                    let expected_index = match entry.col_axis {
                        crate::codegen::ColumnAxis::Node(0) => 1,
                        crate::codegen::ColumnAxis::Node(1) => 2,
                        _ => panic!("unexpected quotient column"),
                    };
                    entries.push((harness.jacobian_export(0, index), expected_index));
                }
                for p in [-2.0, 0.0, 0.75] {
                    for q in [-1e150, -1e100, 1e50, 1e100, 1e150] {
                        let scale = (1e200 / q) / q;
                        let value = scale * p * p;
                        let dp = 2.0 * scale * p;
                        let dq = (-2.0 * value) / q;
                        let outputs = match derivative {
                            1 => [dp, 2.0 * scale, (-2.0 * dp) / q],
                            2 => [dq, (-2.0 * dp) / q, (-3.0 * dq) / q],
                            _ => [value, dp, dq],
                        };
                        harness.reset();
                        harness.write_f64(FusedKernelHarness::VOLTAGES as usize, p);
                        harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, q);
                        harness.call_assignments();
                        harness.call_prelude();
                        for (entry, output) in &entries {
                            assert_eq!(harness.call(entry), 0);
                            let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                            let expected = outputs[*output];
                            if expected == 0.0 {
                                assert_eq!(actual, expected);
                            } else {
                                assert!(
                                    (actual / expected - 1.0).abs() < 1e-12,
                                    "{expression}, postfix={postfix}, {entry}, p={p:e}, q={q:e}: expected {expected:e}, got {actual:e}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_hypot_shared_operand_preserves_range() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source =
            "module shared(p); inout p; electrical p; analog I(p)<+hypot(V(p),V(p)); endmodule";
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "shared", postfix);
            for p in [-1e308_f64, 1e308, -1e-200, 1e-200] {
                harness.reset();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, p);
                harness.call_assignments();
                harness.call_prelude();
                for (entry, expected) in [
                    (harness.stamp_value_export(0), p.hypot(p)),
                    (
                        harness.jacobian_export(0, 0),
                        p.signum() * std::f64::consts::SQRT_2,
                    ),
                ] {
                    assert_eq!(harness.call(&entry), 0);
                    let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                    assert!(
                        (actual / expected - 1.0).abs() < 1e-12,
                        "postfix={postfix}, {entry}, p={p:e}: expected {expected:e}, got {actual:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn wasm_extrema_select_numeric_values_and_derivatives() {
        use super::abi::FRAME_RESULT_OFFSET;
        for (expression, p) in [
            ("max(V(p),sqrt(V(q)))", 1.0),
            ("max(sqrt(V(q)),V(p))", 1.0),
            ("min(V(p),sqrt(V(q)))", -1.0),
            ("min(sqrt(V(q)),V(p))", -1.0),
        ] {
            for (expression, expected) in [
                (expression.to_string(), p),
                (format!("ddx({expression},V(p))"), 1.0),
                (format!("ddx({expression},V(q))"), 0.0),
            ] {
                let source = format!(
                    "module extrema(p,q); inout p,q; electrical p,q; analog I(p)<+{expression}; endmodule"
                );
                let report = VerilogACompiler::default()
                    .compile_runtime(&source, Some("extrema"))
                    .unwrap();
                for postfix in [false, true] {
                    let mut harness =
                        FusedKernelHarness::for_source_with_plan(&source, "extrema", postfix);
                    let value = harness.stamp_value_export(0);
                    let mut entries = vec![(value, expected)];
                    if !expression.starts_with("ddx") {
                        for (index, entry) in report.model.stamp_programs[0]
                            .jacobian_programs
                            .iter()
                            .enumerate()
                        {
                            let expected = match entry.col_axis {
                                crate::codegen::ColumnAxis::Node(0) => 1.0,
                                crate::codegen::ColumnAxis::Node(1) => 0.0,
                                _ => panic!("unexpected extrema column"),
                            };
                            entries.push((harness.jacobian_export(0, index), expected));
                        }
                    }
                    for q in [-1.0, 0.0] {
                        harness.reset();
                        harness.write_f64(FusedKernelHarness::VOLTAGES as usize, p);
                        harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, q);
                        harness.call_assignments();
                        harness.call_prelude();
                        for (entry, expected) in &entries {
                            assert_eq!(
                                harness.call(entry),
                                0,
                                "{expression}, q={q}, postfix={postfix}, entry={entry}"
                            );
                            assert_eq!(
                                harness.read_f64(FRAME_RESULT_OFFSET as usize),
                                *expected,
                                "{expression}, q={q}, postfix={postfix}, entry={entry}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_signed_zero_factors_preserve_values_and_jacobians() {
        use super::abi::FRAME_RESULT_OFFSET;
        for (zero, values, apply) in [
            (
                "0.0*V(q)",
                [-2.0, 2.0],
                (|x: f64| 0.0 * x) as fn(f64) -> f64,
            ),
            ("0.0/V(q)", [-2.0, 2.0], |x| 0.0 / x),
            ("ceil(V(q))", [-0.25, 0.0_f64.next_down()], f64::ceil),
            ("0.0+V(q)", [-0.0, 0.0], |x| 0.0 + x),
            ("V(q)-(-0.0)", [-0.0, 0.0], |x| x - (-0.0)),
            ("pow(0.0*V(q),0.5)", [-2.0, 2.0], |x| (0.0 * x).powf(0.5)),
            ("pow(sqrt(0.0*V(q)),0.5)", [-2.0, 2.0], |x| {
                (0.0 * x).sqrt().powf(0.5)
            }),
        ] {
            let source = format!(
                "module signed_zero(p,q); inout p,q; electrical p,q; analog I(p)<+V(p)*atan2({zero},-1.0); endmodule"
            );
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "signed_zero", postfix);
                let value = harness.stamp_value_export(0);
                let jacobian = harness.jacobian_export(0, 0);
                for q in values {
                    harness.reset();
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 1.0);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, q);
                    harness.call_assignments();
                    harness.call_prelude();
                    for export in [&value, &jacobian] {
                        assert_eq!(harness.call(export), 0);
                        assert_eq!(
                            harness.read_f64(FRAME_RESULT_OFFSET as usize),
                            apply(q).atan2(-1.0),
                            "{zero} at {q:?}, postfix={postfix}, {export}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_ddx_preserves_domain_failures_through_predicates_and_nested_derivatives() {
        use super::abi::FRAME_RESULT_OFFSET;
        for (expression, valid) in [
            ("ddx(V(p)%V(q),V(p))", 1.0),
            ("ddx(ddx(V(p)%V(q),V(p)),V(p))", 0.0),
            ("(ddx(V(p)%V(q),V(p))>0 ? 1 : 0)", 1.0),
            ("ddx(a/b,V(p))", 0.0),
            ("min(ddx(0.0/V(q),V(p))+V(p),V(p))", 5.0),
            ("max(ddx(0.0/V(q),V(p))+V(p),V(p))", 5.0),
        ] {
            let source = format!(
                "module derivative_domain(p,q,n); inout p,q,n; electrical p,q,n;
                integer a,b; analog begin a=V(p); b=V(q);
                I(p,n)<+(V(q)<0 ? 3 : {expression}); end endmodule"
            );
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "derivative_domain", postfix);
                let value = harness.stamp_value_export(0);
                for (denominator, expected) in [(-1.0, Some(3.0)), (0.0, None), (2.0, Some(valid))]
                {
                    harness.reset();
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 5.0);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, denominator);
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 16, 0.0);
                    let exports = [
                        harness.artifact.assignment_export().map(str::to_owned),
                        harness.artifact.prelude_export().map(str::to_owned),
                        Some(value.clone()),
                    ];
                    let mut status = 0;
                    for export in exports.into_iter().flatten() {
                        status = harness.call(&export);
                        if status != 0 {
                            break;
                        }
                    }
                    if let Some(expected) = expected {
                        assert_eq!(status, 0, "{expression}, postfix={postfix}");
                        assert_eq!(harness.read_f64(FRAME_RESULT_OFFSET as usize), expected);
                    } else {
                        assert_ne!(
                            status, 0,
                            "{expression} hid division by zero, postfix={postfix}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn integer_wasm_arithmetic_preserves_values_and_zero_tangents() {
        use super::abi::FRAME_RESULT_OFFSET;
        for (operator, left, right, expected) in [
            ("/", 5.0, 2.0, 2.0),
            ("/", -5.0, 2.0, -2.0),
            ("+", 2147483647.0, 1.0, -2147483648.0),
            ("-", -2147483648.0, 1.0, 2147483647.0),
            ("*", 2147483647.0, 2.0, -2.0),
            ("**", 2.0, 31.0, -2147483648.0),
            ("**", 2.0, -1.0, 0.0),
            ("**", -1.0, -3.0, -1.0),
            ("%", -5.0, 2.0, -1.0),
        ] {
            let source = format!(
                "module typed_wasm(p,q,n); inout p,q,n; electrical p,q,n; integer a,b; analog begin a=V(p,n); b=V(q,n); I(p,n)<+(a {operator} b)+0.25*V(p,n); end endmodule"
            );
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "typed_wasm", postfix);
                let value = harness.stamp_value_export(0);
                let jacobian = harness.jacobian_export(0, 0);
                harness.reset();
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, left);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 8, right);
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize + 16, 0.0);
                harness.call_assignments();
                harness.call_prelude();
                for (export, expected) in [(&value, expected + 0.25 * left), (&jacobian, 0.25)] {
                    assert_eq!(harness.call(export), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        expected,
                        "{left} {operator} {right}"
                    );
                }
            }
        }
    }

    #[test]
    fn analog_conversions_execute_in_wasm_with_piecewise_zero_slope() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = "module convert(p,n); inout p,n; electrical p,n; integer q; analog begin q=$rtoi(V(p,n)); I(p,n)<+$itor(q)/2+$clog2(q)+0.25*V(p,n); end endmodule";
        for postfix in [false, true] {
            let mut harness = FusedKernelHarness::for_source_with_plan(source, "convert", postfix);
            let value = harness.stamp_value_export(0);
            let jacobian = harness.jacobian_export(0, 0);
            harness.reset();
            for (v, converted) in [(-2.8, 31.), (0.2, 0.), (1.1, 0.5), (8.1, 7.), (9.2, 8.5)] {
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, v);
                harness.call_assignments();
                harness.call_prelude();
                for (export, expected) in [(&value, converted + 0.25 * v), (&jacobian, 0.25)] {
                    assert_eq!(harness.call(export), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        expected,
                        "at {v}"
                    );
                }
            }
        }
    }

    #[test]
    fn integer_wasm_assignments_round_before_differentiation() {
        use super::abi::FRAME_RESULT_OFFSET;
        let source = "module integer_wasm(p,n); inout p,n; electrical p,n; integer q; analog begin q=V(p,n); I(p,n)<+q+0.25*V(p,n); end endmodule";
        let mut harness = FusedKernelHarness::for_source(source, "integer_wasm");
        let value = harness.stamp_value_export(0);
        let jacobian = harness.jacobian_export(0, 0);
        harness.reset();
        for v in [-2.5_f64, -0.5, 0.49, 0.5, 1.25, 2.5] {
            harness.write_f64(FusedKernelHarness::VOLTAGES as usize, v);
            harness.call_assignments();
            harness.call_prelude();
            for (export, expected) in [(&value, v.round() + 0.25 * v), (&jacobian, 0.25)] {
                assert_eq!(harness.call(export), 0);
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    expected,
                    "at {v}"
                );
            }
        }
    }

    #[test]
    fn conditional_integer_wasm_assignments_skip_invalid_untaken_values() {
        use super::abi::FRAME_RESULT_OFFSET;
        for declarations_and_body in [
            "integer q; analog begin q=0; if(V(p,n)>0.0) begin if(V(p,n)<10.0) q=V(p,n); else q=3; end I(p,n)<+q; end",
            "integer q[0:0],idx; analog begin idx=0; q[idx]=0; if(V(p,n)>0.0) begin if(V(p,n)<10.0) q[idx]=V(p,n); else q[idx]=3; end I(p,n)<+q[idx]; end",
        ] {
            let source = format!(
                "module guarded_wasm(p,n); inout p,n; electrical p,n; {declarations_and_body} endmodule"
            );
            let mut harness = FusedKernelHarness::for_source(&source, "guarded_wasm");
            let value = harness.stamp_value_export(0);
            harness.reset();
            for (v, expected) in [(1.5, 2.0), (3e9, 3.0), (-3e9, 0.0), (2.5, 3.0)] {
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, v);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value), 0, "at {v}");
                assert_eq!(
                    harness.read_f64(FRAME_RESULT_OFFSET as usize),
                    expected,
                    "at {v}"
                );
            }
        }
    }

    #[test]
    fn real_modulo_wasm_kernels_preserve_values_and_derivatives() {
        use super::abi::FRAME_RESULT_OFFSET;
        for (body, order) in [
            (
                "I(p,n)<+(10.0+V(p,n)*V(p,n)*V(p,n))%(2.0+V(p,n)*V(p,n)*V(p,n));",
                0,
            ),
            (
                "r=(10.0+V(p,n)*V(p,n)*V(p,n))%(2.0+V(p,n)*V(p,n)*V(p,n)); I(p,n)<+ddx(r,V(p,n));",
                1,
            ),
            (
                "I(p,n)<+ddx(ddx((10.0+V(p,n)*V(p,n)*V(p,n))%(2.0+V(p,n)*V(p,n)*V(p,n)),V(p,n)),V(p,n));",
                2,
            ),
        ] {
            let source = format!(
                "module remainder_wasm(p,n); inout p,n; electrical p,n; real r; analog begin {body} end endmodule"
            );
            let mut harness = FusedKernelHarness::for_source(&source, "remainder_wasm");
            let value_export = harness.stamp_value_export(0);
            let jacobian_export = harness.jacobian_export(0, 0);
            harness.reset();
            for v in [-3.0_f64, -0.75, 0.5, 1.25] {
                let a = 10.0 + v * v * v;
                let b = 2.0 + v * v * v;
                let scale = 1.0 - (a / b).trunc();
                let derivatives = [a % b, scale * 3.0 * v * v, scale * 6.0 * v, scale * 6.0];
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, v);
                harness.call_assignments();
                harness.call_prelude();
                for (export, expected) in [
                    (&value_export, derivatives[order]),
                    (&jacobian_export, derivatives[order + 1]),
                ] {
                    assert_eq!(harness.call(export), 0);
                    let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                    assert!(
                        (actual - expected).abs() < 1e-10,
                        "{body} at {v}: {actual} != {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn nested_ddx_wasm_kernels_preserve_higher_order_jacobians() {
        use super::abi::FRAME_RESULT_OFFSET;
        for body in [
            "analog I(p,n)<+ddx(ddx(V(p,n)*V(p,n)*V(p,n),V(p,n)),V(p,n));",
            "real x,y; analog begin x=V(p,n)*V(p,n)*V(p,n); y=ddx(x,V(p,n)); I(p,n)<+ddx(y,V(p,n)); end",
            "real q[2:2]; integer idx; analog begin idx=2; q[idx]=V(p,n)*V(p,n)*V(p,n); I(p,n)<+ddx(ddx(q[idx],V(p,n)),V(p,n)); end",
        ] {
            let source =
                format!("module nested_wasm(p,n); inout p,n; electrical p,n; {body} endmodule");
            let mut harness = FusedKernelHarness::for_source(&source, "nested_wasm");
            let value_export = harness.stamp_value_export(0);
            let jacobian_export = harness.jacobian_export(0, 0);
            harness.reset();
            for v in [-0.75, 0.0, 1.25] {
                harness.write_f64(FusedKernelHarness::VOLTAGES as usize, v);
                harness.call_assignments();
                harness.call_prelude();
                assert_eq!(harness.call(&value_export), 0);
                let value = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                assert!((value - 6.0 * v).abs() < 1e-10, "{body}: {value}");
                assert_eq!(harness.call(&jacobian_export), 0);
                let value = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                assert!((value - 6.0).abs() < 1e-10, "{body}: {value}");
            }
        }
    }

    #[test]
    fn wasm_derivative_demand_follows_each_assignment() {
        use super::abi::FRAME_RESULT_OFFSET;
        for body in [
            "real x,reported; analog begin x=V(p)*V(p)*V(p); reported=ddx(ddx(x,V(p)),V(p)); x=exp(V(p)); I(p)<+reported+x; end",
            "real q[2:3],reported; integer idx; analog begin idx=2; q[2]=0; q[3]=0; q[idx]=V(p)*V(p)*V(p); reported=ddx(ddx(q[idx],V(p)),V(p)); q[idx]=exp(V(p)); I(p)<+reported+q[idx]; end",
            "real x,reported; integer k; analog begin for(k=0;k<2;k=k+1) begin x=V(p)*V(p)*V(p); reported=ddx(ddx(x,V(p)),V(p)); x=exp(V(p)); end I(p)<+reported+x; end",
        ] {
            let source = format!("module demanded(p); inout p; electrical p; {body} endmodule");
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "demanded", postfix);
                let value_export = harness.stamp_value_export(0);
                let jacobian_export = harness.jacobian_export(0, 0);
                harness.reset();
                for voltage in [-0.75_f64, 0.0, 1.25, -0.75] {
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                    harness.call_assignments();
                    harness.call_prelude();
                    for (export, expected) in [
                        (&value_export, 6.0 * voltage + voltage.exp()),
                        (&jacobian_export, 6.0 + voltage.exp()),
                    ] {
                        assert_eq!(harness.call(export), 0);
                        let actual = harness.read_f64(FRAME_RESULT_OFFSET as usize);
                        assert!(
                            (actual - expected).abs() < 1e-12,
                            "postfix={postfix}: {body}: {actual} != {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn wasm_ddx_self_updates_stage_values_shadows_and_array_indices() {
        use super::abi::FRAME_RESULT_OFFSET;
        for body in [
            "real x; analog begin x=V(p)*V(p)*V(p); x=ddx(x,V(p)); I(p)<+ddx(x,V(p)); end",
            "real q[2:3]; integer idx; analog begin idx=2; q[idx]=V(p)*V(p)*V(p); q[idx]=ddx(q[idx],V(p)); I(p)<+ddx(q[idx],V(p)); end",
            "real q[2:3]; analog begin q[2]=2*V(p); q[3]=9; q[ddx(q[2],V(p))]=3*V(p); I(p)<+q[2]+q[3]; end",
            "real x; integer k; analog begin x=V(p)*V(p)*V(p); for(k=0;k<2;k=k+1) x=ddx(x,V(p)); I(p)<+x; end",
        ] {
            let indexed_index = body.contains("q[ddx");
            let source = format!("module staged_wasm(p); inout p; electrical p; {body} endmodule");
            for postfix in [false, true] {
                let mut harness =
                    FusedKernelHarness::for_source_with_plan(&source, "staged_wasm", postfix);
                let value_export = harness.stamp_value_export(0);
                let jacobian_export = harness.jacobian_export(0, 0);
                harness.reset();
                for voltage in [-0.75, 0.0, 1.25, -0.75] {
                    harness.write_f64(FusedKernelHarness::VOLTAGES as usize, voltage);
                    harness.call_assignments();
                    harness.call_prelude();
                    assert_eq!(harness.call(&value_export), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        if indexed_index {
                            3.0 * voltage + 9.0
                        } else {
                            6.0 * voltage
                        },
                        "postfix={postfix}: {body}"
                    );
                    assert_eq!(harness.call(&jacobian_export), 0);
                    assert_eq!(
                        harness.read_f64(FRAME_RESULT_OFFSET as usize),
                        if indexed_index { 3.0 } else { 6.0 },
                        "postfix={postfix}: {body}"
                    );
                }
            }
        }
    }

    /// The shape `ekv3_302.00` has: a scratch variable a contribution reads
    /// and a later statement reassigns.
    const REUSED_AFTER_READ: &str = r#"
`include "disciplines.vams"
module wasm_reuse(p, n);
  inout p, n;
  electrical p, n, m;
  real tmp;
  real reported;
  analog begin
    tmp = 2.5e-3;
    I(p, n) <+ V(p, n) * tmp;
    tmp = 1.25;
    reported = tmp;
    I(m, n) <+ reported;
  end
endmodule
"#;

    /// The browser route reads the definition reaching the contribution.
    ///
    /// `tests/reaching_definitions.rs` holds this on the VM and the machine
    /// backends; this is the same arithmetic executed as WebAssembly, because
    /// the module is compiled from the same plan and nothing else pins that the
    /// spliced copy survives into the emitted module. The expected value is the
    /// LRM's — `V * 2.5e-3` at the reading contribution's own program point —
    /// so it cannot agree with a defect two routes share.
    ///
    /// The second contribution is the guard: it reads `tmp` through `reported`
    /// after the overwrite, so a module that had simply dropped the later write
    /// would fail it, and the first assertion would otherwise be satisfied by a
    /// module that never wrote `tmp` twice at all. Both readings come out of
    /// emitted code rather than out of the variable array, which is what lets
    /// the pin stand on a plan that publishes no variable.
    #[test]
    fn a_wasm_contribution_reads_the_definition_reaching_it() {
        use std::mem::size_of;

        use super::abi::FRAME_RESULT_OFFSET;

        const BIAS: f64 = 4.0;
        const REACHING: f64 = 2.5e-3;
        const OVERWRITTEN: f64 = 1.25;

        let mut harness = FusedKernelHarness::for_source(REUSED_AFTER_READ, "wasm_reuse");
        let reaching_export = harness.stamp_value_export(0);
        let overwritten_export = harness.stamp_value_export(1);

        harness.reset();
        harness.write_f64(FusedKernelHarness::VOLTAGES as usize, BIAS);
        harness.write_f64(
            FusedKernelHarness::VOLTAGES as usize + size_of::<f64>(),
            0.0,
        );
        harness.call_assignments();
        harness.call_prelude();
        assert_eq!(harness.call(&reaching_export), 0);

        assert_eq!(
            harness.read_f64(FRAME_RESULT_OFFSET as usize),
            BIAS * REACHING,
            "the contribution reads tmp at its reaching definition"
        );

        assert_eq!(harness.call(&overwritten_export), 0);
        assert_eq!(
            harness.read_f64(FRAME_RESULT_OFFSET as usize),
            OVERWRITTEN,
            "the later write has to have happened, or this pin proves nothing"
        );
    }

    /// The fused driver publishes exactly what the per-entry path produces.
    ///
    /// Fusing is the whole point of the browser backend's hot path -- one call
    /// instead of one JavaScript round trip per stamp value -- so the risk it
    /// carries is that the driver and the individual exports disagree. This
    /// runs both against the same frame and compares the published
    /// contribution array.
    #[test]
    fn fused_evaluation_kernel_publishes_the_per_entry_results() {
        use std::mem::size_of;

        use super::abi::FRAME_RESULT_OFFSET;

        let mut harness = FusedKernelHarness::new();
        let kernel_export = harness
            .artifact
            .evaluation_kernel_export()
            .expect("a model with no prior-current reads must fuse")
            .to_owned();
        let stamp_count = harness.stamp_count();
        assert!(stamp_count >= 3, "the model must exercise several stamps");

        // Per-entry path: assignment kernel, then each stamp value export.
        harness.reset();
        harness.call_assignments();
        harness.call_prelude();
        let mut per_entry = Vec::with_capacity(stamp_count);
        for stamp in 0..stamp_count {
            let export = harness.stamp_value_export(stamp);
            assert_eq!(harness.call(&export), 0);
            per_entry.push(harness.read_f64(FRAME_RESULT_OFFSET as usize));
        }

        // Fused path: one call publishing every stamp.
        harness.reset();
        assert_eq!(harness.call(&kernel_export), 0);
        for (stamp, expected) in per_entry.iter().copied().enumerate() {
            let published = harness.read_f64(
                FusedKernelHarness::SEQUENTIAL_CURRENTS as usize + stamp * size_of::<f64>(),
            );
            assert_eq!(
                published.to_bits(),
                expected.to_bits(),
                "stamp {stamp}: fused kernel published {published}, per-entry produced {expected}"
            );
        }
        assert!(
            per_entry.iter().any(|value| *value != 0.0),
            "the comparison must exercise non-trivial contributions"
        );

        // A deactivated stamp must be skipped, exactly as the native drivers do.
        harness.reset();
        harness.deactivate_every_stamp();
        assert_eq!(harness.call(&kernel_export), 0);
        for stamp in 0..stamp_count {
            assert_eq!(
                harness.read_f64(
                    FusedKernelHarness::SEQUENTIAL_CURRENTS as usize + stamp * size_of::<f64>()
                ),
                0.0,
                "stamp {stamp} published a contribution while inactive"
            );
        }
    }

    #[test]
    fn portable_transcendentals_preserve_wasmi_result_bits() {
        use super::abi::FRAME_RESULT_OFFSET;

        for &(op, arg, bits) in super::portable_vectors::INPUTS {
            for input in [arg, "p+V(x)"] {
                let source = format!(
                    "module t(x); inout x; electrical x;
                    parameter real p=1.0; analog I(x)<+{op}({input}); endmodule"
                );
                for postfix in [false, true] {
                    let mut h = FusedKernelHarness::for_source_with_plan(&source, "t", postfix);
                    h.reset();
                    h.write_f64(FusedKernelHarness::VOLTAGES as usize, 0.0);
                    h.write_f64(
                        FusedKernelHarness::PARAMETERS as usize,
                        arg.parse().unwrap(),
                    );
                    h.call_assignments();
                    h.call_prelude();
                    assert_eq!(h.call(&h.stamp_value_export(0)), 0);
                    let value = h.read_f64(FRAME_RESULT_OFFSET as usize);
                    assert_eq!(
                        value.to_bits(),
                        bits,
                        "{source}, p={arg}, postfix={postfix}"
                    );
                }
            }
        }
    }

    fn check_derivative_domain(rhs: &str, x: f64, p: f64, value: f64, gain: f64) {
        let source = format!(
            "module domains(a,y);inout a,y; electrical a,y;parameter real p=1.001;analog I(y)<+{rhs}; endmodule"
        );
        check_source_domain(&source, rhs, x, p, value, gain);
    }

    fn check_source_domain(source: &str, rhs: &str, x: f64, p: f64, value: f64, gain: f64) {
        use super::abi::FRAME_RESULT_OFFSET;
        for postfix in [false, true] {
            let mut h = FusedKernelHarness::for_source_with_plan(source, "domains", postfix);
            h.reset();
            h.write_f64(FusedKernelHarness::VOLTAGES as usize, x);
            h.write_f64(FusedKernelHarness::PARAMETERS as usize, p);
            h.call_assignments();
            h.call_prelude();
            for (entry, expected) in [
                (h.stamp_value_export(0), value),
                (h.jacobian_export(0, 0), gain),
            ] {
                assert_eq!(h.call(&entry), 0, "{rhs}, {entry}, postfix={postfix}");
                let actual = h.read_f64(FRAME_RESULT_OFFSET as usize);
                assert!(
                    (actual - expected).abs() < 1e-9,
                    "{rhs}, {entry}, postfix={postfix}: {actual} != {expected}"
                );
            }
        }
    }

    /// Collect independent automatic and forced-postfix measurements in the
    /// actual Wasmi frame for tools/ci/veriloga_audit.py --followup.
    #[test]
    fn followup_numerical_probes() {
        use super::abi::FRAME_RESULT_OFFSET;
        use crate::codegen::StampIndex::Terminal;
        use serde_json::{Value, json};
        let Some(folder) = std::env::var_os("RSPICE_FOLLOWUP_PROBES") else {
            eprintln!(
                "RSPICE_FOLLOWUP_PROBES unset, running the automatic and forced-postfix smoke case"
            );
            check_derivative_domain("2.0*V(a)", 1.0, 1.0, 2.0, 2.0);
            return;
        };
        let folder = std::path::Path::new(&folder);
        let input: Value =
            serde_json::from_slice(&std::fs::read(folder.join("requests.json")).unwrap()).unwrap();
        let mut rows = Vec::new();
        for request in input["requests"].as_array().unwrap() {
            let source = request["source"].as_str().unwrap();
            let model = VerilogACompiler::default()
                .compile_runtime(source, Some("dut"))
                .unwrap()
                .model;
            let measure = |postfix| {
                let mut h = FusedKernelHarness::for_source_with_plan(source, "dut", postfix);
                h.reset();
                h.write_f64(
                    FusedKernelHarness::VOLTAGES as usize,
                    request["bias"].as_f64().unwrap(),
                );
                h.write_f64(
                    FusedKernelHarness::PARAMETERS as usize,
                    request["parameter"].as_f64().unwrap(),
                );
                h.call_assignments();
                h.call_prelude();
                let stamp = h.stamp_value_export(0);
                let status = h.call(&stamp);
                let value = h.read_f64(FRAME_RESULT_OFFSET as usize);
                let mut gain = 0.0;
                for (i, j) in model.stamp_programs[0].jacobian_programs.iter().enumerate() {
                    if matches!((&j.row, &j.col), (Terminal(1), Terminal(0))) {
                        let export = h.jacobian_export(0, i);
                        assert_eq!(h.call(&export), 0, "{} {export}", request["key"]);
                        gain += h.read_f64(FRAME_RESULT_OFFSET as usize) * j.sign;
                    }
                }
                assert!(
                    value.is_finite() && gain.is_finite(),
                    "{} {postfix}",
                    request["key"]
                );
                json!([status, value, gain])
            };
            rows.push(json!({"key":request["key"],"backend":"wasmi","values":measure(false),"postfix":measure(true)}));
        }
        let result = json!({"run":input["run"],"rows":rows});
        serde_json::to_writer(
            std::fs::File::create_new(folder.join("samples.json")).unwrap(),
            &result,
        )
        .unwrap();
    }

    #[test]
    fn shared_derivative_cases() {
        for (name, body, x, value, gain) in super::derivative_cases::cases() {
            let source = format!(
                "module domains(x,y); inout x,y; electrical x,y; parameter real p=1; {body} endmodule"
            );
            check_source_domain(&source, name, x, 1., value, gain);
        }
    }

    #[test]
    fn wasm_bounded_exponential_curvature_follows_the_active_piece() {
        for rhs in [
            "ddx(__rspice_limited_exp(V(a)),V(a))",
            "ddx(ddx(__rspice_limited_exp(V(a)),V(a)),V(a))",
        ] {
            let e = std::f64::consts::E;
            check_derivative_domain(rhs, 1.0, 1.0, e, e);
            check_derivative_domain(rhs, -81.0, 1.0, 0.0, 0.0);
        }
    }

    #[test]
    fn wasm_flat_operands_keep_finite_jacobians() {
        for rhs in [
            "sqrt(max(V(a)-1.0,0.0))",
            "sqrt(V(a)>1.0?V(a)-1.0:0.0)",
            "hypot(max(V(a)-1.0,0.0),0.0)",
            "acosh(1.0+max(V(a)-1.0,0.0))",
            "acos(1.0-max(V(a)-1.0,0.0))",
        ] {
            check_derivative_domain(rhs, 0.0, 1.001, 0.0, 0.0);
            check_derivative_domain(&format!("ddx({rhs},V(a))"), 0.0, 1.001, 0.0, 0.0);
        }
        check_derivative_domain("sqrt(max(V(a)-1.0,0.0))", 1.25, 1.001, 0.5, 1.0);
        let source = "module domains(a,y);inout a,y; electrical a,y;parameter real p=1.001;real t;
        analog begin t=max(V(a)-1.0,0.0); I(y)<+sqrt(t); end endmodule";
        check_source_domain(source, "sqrt(t)", 0.0, 1.001, 0.0, 0.0);
        check_derivative_domain(
            "ddx(sqrt(max(V(a)-1.0,0.0)+V(y)),V(a))",
            0.0,
            1.001,
            0.0,
            0.0,
        );
    }

    #[test]
    fn wasm_guarded_clamp_uses_the_comparison_before_the_write() {
        for extra in ["", "I(a)<+absdelay(V(y),1e-6);"] {
            let source = format!(
                "module domains(a,y); inout a,y; electrical a,y;
                parameter real p=1.0; real t; analog begin
                t=V(a); if(t<0)t=0.0; I(y)<+sqrt(t); {extra} end endmodule"
            );
            check_source_domain(&source, &source, -1.0, 1.0, 0.0, 0.0);
            check_source_domain(&source, &source, 4.0, 1.0, 2.0, 0.25);
        }
    }

    #[test]
    fn wasm_guarded_and_indexed_flat_writes() {
        for (expr, kink) in [
            ("max(0,V(a)-2.0)", 2.0),
            ("-min(0,2.0-V(a))", 2.0),
            ("V(a)>1.0?V(a)-1.0:0.0", 1.0),
            ("max(max(-2.0,V(a)-2.0),0.0)", 2.0),
        ] {
            for (declaration, setup, read, value, gain) in [
                ("real t;", "t=1.0; if(V(a)<0.5) t=", "t", 1.0, 0.0),
                (
                    "real t[0:1]; integer idx;",
                    "t[0]=V(a);t[1]=1;idx=0;t[idx]=",
                    "t[0]",
                    0.5,
                    1.0,
                ),
            ] {
                let source=format!("module domains(a,y); inout a,y; electrical a,y;parameter real p=1.001;{declaration}
                    analog begin {setup}{expr}; I(y)<+V(a)+sqrt({read}); end endmodule");
                check_source_domain(&source, &source, 0.0, 1.001, 0.0, 1.0);
                let x = kink + 0.25;
                check_source_domain(&source, &source, x, 1.001, x + value, 1.0 + gain);
            }
        }
    }

    #[test]
    fn wasm_nested_guards_and_parameter_members() {
        for (decl, setup, read, idx, value, gain) in [
            (
                "real t;",
                "if(V(a)<0.5) t=max(0,V(a)-2.0);else t=1;",
                "t",
                0.0,
                1.0,
                0.0,
            ),
            (
                "real t;",
                "t=V(a);if(V(a)<0.5) t=max(0,V(a)-2.0);",
                "t",
                0.0,
                1.5,
                1.0 / 3.0,
            ),
            (
                "real t;",
                "t=max(0,V(a)-2.0);t=min(t,20);",
                "t",
                0.0,
                0.5,
                1.0,
            ),
            (
                "real t;",
                "t=max(max(0,V(a)-2.0),-1.0);",
                "t",
                0.0,
                0.5,
                1.0,
            ),
            (
                "real t[2:1];integer idx;",
                "t[1]=V(a);t[2]=1;idx=1;t[idx]=max(0,V(a)-2.0);",
                "t[idx]",
                0.0,
                0.5,
                1.0,
            ),
            (
                "real t[1:0];",
                "t[0]=V(a)*V(a);t[1]=1;t[p]=max(0,V(a)-2.0);",
                "t[0]",
                0.0,
                0.5,
                1.0,
            ),
            (
                "real t[1:0];",
                "t[0]=V(a)*V(a);t[1]=1;t[p]=max(0,V(a)-2.0);",
                "t[p]",
                1.0,
                0.5,
                1.0,
            ),
        ] {
            let source = format!(
                "module domains(a,y); inout a,y; electrical a,y; parameter integer p=0;{decl}
                analog begin {setup} I(y)<+V(a)+sqrt({read}); end endmodule"
            );
            check_source_domain(&source, &source, 0.0, idx, 0.0, 1.0);
            check_source_domain(&source, &source, 2.25, idx, 2.25 + value, 1.0 + gain);
        }
    }

    #[test]
    fn wasm_tanh_slope_and_curvature_survive_saturation() {
        for x in [20.0_f64, -20.0] {
            let slope = 0.16993417021166356;
            check_derivative_domain(
                "1e16*ddx(tanh(V(a)),V(a))",
                x,
                1.001,
                slope,
                -2.0 * x.signum() * slope,
            );
        }
        check_derivative_domain("ddx(tanh(V(a)),V(a))", 1000.0, 1.001, 0.0, 0.0);
        check_derivative_domain("ddx(tanh(V(a)),V(a))", 0.0, 1.001, 1.0, 0.0);
    }

    #[test]
    fn wasm_scaled_tangents_match_closed_forms_in_both_plans() {
        use super::abi::FRAME_RESULT_OFFSET;
        let power = 1e-310_f64.powf(0.001);
        let slope = 1e100 / 400.0_f64.cosh() / 400.0_f64.cosh();
        for (expr, x, y, g) in [
            ("pow(1e-310*V(a),0.001)", 1., power, 0.001 * power),
            (
                "ddx(pow(1e-310*V(a),p),V(a))",
                1.,
                0.001 * power,
                -0.999 * 0.001 * power,
            ),
            ("hypot(1e-200+1e200*(V(a)-1.0),1e150)", 1., 1e150, 1e-150),
            ("1e200*(hypot(1e-200+1e200*V(a),1e200)-1e200)", 0., 0., 1.),
            ("tanh(400.0+1e100*V(a))", 0., 1., slope),
            (
                "ddx(tanh(400.0+1e100*V(a)),V(a))",
                0.,
                slope,
                -2e100 * slope,
            ),
            (
                "atan2(1e308*V(a),1e308*(2.0-V(a)))",
                1.,
                std::f64::consts::FRAC_PI_4,
                1.,
            ),
            (
                "1e-308*(1e308*V(a)*(V(a)-1.0)+1e308*(V(a)-1.0))",
                1.,
                0.,
                2.,
            ),
        ] {
            let source = format!(
                "module domains(a,y); inout a,y; electrical a,y; parameter real p=0.001; analog I(y)<+{expr}; endmodule"
            );
            for postfix in [false, true] {
                let mut h = FusedKernelHarness::for_source_with_plan(&source, "domains", postfix);
                h.reset();
                h.write_f64(FusedKernelHarness::VOLTAGES as usize, x);
                h.write_f64(FusedKernelHarness::PARAMETERS as usize, 0.001);
                h.call_assignments();
                h.call_prelude();
                for (entry, expected) in
                    [(h.stamp_value_export(0), y), (h.jacobian_export(0, 0), g)]
                {
                    assert_eq!(h.call(&entry), 0, "{expr}, {entry}, postfix={postfix}");
                    let actual = h.read_f64(FRAME_RESULT_OFFSET as usize);
                    assert!(
                        actual.is_finite() && (actual - expected).abs() <= 1e-12 * expected.abs(),
                        "{expr}, {entry}, postfix={postfix}: {actual:e} != {expected:e}"
                    );
                }
            }
        }
    }

    #[test]
    fn wasm_scaled_runtime_power_curvature() {
        for scale in [1e-309_f64, 1e-307, 1e307] {
            for p in [0.25_f64, 0.5, 1.0, 0.0] {
                let expr = format!("ddx(pow((1.25+V(a))*{scale:e},p)/pow({scale:e},p),V(a))");
                check_derivative_domain(
                    &expr,
                    0.0,
                    p,
                    p * 1.25_f64.powf(p - 1.0),
                    p * (p - 1.0) * 1.25_f64.powf(p - 2.0),
                );
            }
        }
    }

    #[test]
    fn wasm_scaled_logarithms_and_half_powers() {
        for scale in [1e-309_f64, 1e307, 1e308] {
            for (op, change) in [("ln", 1.0), ("log", std::f64::consts::LN_10)] {
                let expr = format!("{op}((1.25+V(a))*{scale:e})");
                check_derivative_domain(
                    &expr,
                    0.0,
                    1.001,
                    (1.25_f64.ln() + scale.ln()) / change,
                    0.8 / change,
                );
                check_derivative_domain(
                    &format!("ddx({expr},V(a))"),
                    0.0,
                    1.001,
                    0.8 / change,
                    -0.64 / change,
                );
            }
            for root in [
                format!("pow((1.25+V(a))*{scale:e},0.5)"),
                format!("sqrt((1.25+V(a))*{scale:e})"),
            ] {
                let value = 1.25_f64.sqrt();
                check_derivative_domain(
                    &format!("ddx({root}/sqrt({scale:e}),V(a))"),
                    0.0,
                    1.001,
                    0.5 / value,
                    -0.25 / value.powi(3),
                );
            }
        }
    }

    #[test]
    fn wasm_power_preserves_exact_zero_for_runtime_exponents() {
        for exponent in ["1.001", "p", "1.001+V(a)"] {
            check_derivative_domain(&format!("pow(abs(V(a)),{exponent})"), 0.0, 1.001, 0.0, 0.0);
        }
        check_derivative_domain("pow(V(a),p)", 0.0, 1.0, 0.0, 1.0);
        check_derivative_domain("pow(V(a),p)", -2.0, 3.0, -8.0, 12.0);
        check_derivative_domain("ddx(pow(V(a),p),V(a))", 0.0, 2.001, 0.0, 0.0);
    }

    /// The power rule's exponent term at a zero base, under wasmi.
    ///
    /// The WebAssembly route lowers the same canonical plan as x64 and AArch64
    /// (`compile_model_value_module` → `build_default_model_plan`), so the
    /// derivative pass's unguarded `a^b · ln(a)` at `a = 0` reached it too.
    /// The fixture is the x64 one
    /// (`native::x64::tests::power_rule_exponent_term_is_finite_at_a_zero_base`),
    /// resistive form: the exponent reaches `V(t)` only through a merge whose
    /// taken arm does not depend on it, so the derivative is analytically 0.
    #[test]
    fn power_rule_exponent_term_is_finite_at_a_zero_base_under_wasm() {
        use std::mem::size_of;

        use super::abi::FRAME_RESULT_OFFSET;

        const SOURCE: &str = r#"
module wasm_pow_exponent_zero_base(p, n, t);
  inout p, n, t;
  electrical p, n, t;
  parameter real vsat = 0.04;
  parameter real m = 4.0;
  parameter real tm = 0.0;
  parameter integer sh = 0;
  real temp, mt;
  analog begin
    if (sh != 0)
      temp = $temperature + V(t);
    else
      temp = $temperature;
    mt = m * (1.0 + tm * (temp - 300.15));
    I(p, n) <+ 1.0e-3 * pow(V(p, n) / vsat, mt);
  end
endmodule
"#;
        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(SOURCE, Some("wasm_pow_exponent_zero_base"))
            .expect("compile fixture");
        let entry = report.model.stamp_programs[0]
            .jacobian_programs
            .iter()
            .position(|entry| matches!(entry.col_axis, crate::codegen::ColumnAxis::Node(2)))
            .expect("a Jacobian column for V(t)");

        let mut harness = FusedKernelHarness::for_source(SOURCE, "wasm_pow_exponent_zero_base");
        harness.reset();
        // The harness's default point is not this fixture's: the parameters
        // keep their declared defaults and every terminal sits at 0 V, which
        // puts the power's base at exactly zero.
        for (index, parameter) in report.model.parameters.iter().enumerate() {
            harness.write_f64(
                FusedKernelHarness::PARAMETERS as usize + index * size_of::<f64>(),
                parameter.default,
            );
        }
        for index in 0..3 {
            harness.write_f64(
                FusedKernelHarness::VOLTAGES as usize + index * size_of::<f64>(),
                0.0,
            );
        }
        harness.call_assignments();
        harness.call_prelude();
        let export = harness.jacobian_export(0, entry);
        assert_eq!(harness.call(&export), 0);
        let value = harness.read_f64(FRAME_RESULT_OFFSET as usize);
        assert!(
            value.is_finite(),
            "d I(p, n) / d V(t) at V(p, n) = 0 under wasm is {value}; the exponent term is 0 · ln(0) · 0 and must be 0"
        );
        assert_eq!(value, 0.0);
    }

    /// The power rule's base term at a zero base, under wasmi.
    ///
    /// Sibling of [`power_rule_exponent_term_is_finite_at_a_zero_base_under_wasm`]
    /// and of the x64 fixture
    /// (`native::x64::tests::power_rule_base_term_is_finite_at_a_zero_base`):
    /// `b · a^(b−1) · da` is `∞ · 0` at `a = 0` for `b < 1`, and the merge
    /// keeps `da/dV(t)` a live lane whose value is exactly 0.
    #[test]
    fn power_rule_base_term_is_finite_at_a_zero_base_under_wasm() {
        use std::mem::size_of;

        use super::abi::FRAME_RESULT_OFFSET;

        const SOURCE: &str = r#"
module wasm_pow_base_zero_base(p, n, t);
  inout p, n, t;
  electrical p, n, t;
  parameter integer sh = 0;
  real a;
  analog begin
    if (sh != 0)
      a = V(p, n) + V(t);
    else
      a = V(p, n);
    I(p, n) <+ 1.0e-3 * pow(a, 0.5);
  end
endmodule
"#;
        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(SOURCE, Some("wasm_pow_base_zero_base"))
            .expect("compile fixture");
        let entry = report.model.stamp_programs[0]
            .jacobian_programs
            .iter()
            .position(|entry| matches!(entry.col_axis, crate::codegen::ColumnAxis::Node(2)))
            .expect("a Jacobian column for V(t)");

        let mut harness = FusedKernelHarness::for_source(SOURCE, "wasm_pow_base_zero_base");
        harness.reset();
        for (index, parameter) in report.model.parameters.iter().enumerate() {
            harness.write_f64(
                FusedKernelHarness::PARAMETERS as usize + index * size_of::<f64>(),
                parameter.default,
            );
        }
        for index in 0..3 {
            harness.write_f64(
                FusedKernelHarness::VOLTAGES as usize + index * size_of::<f64>(),
                0.0,
            );
        }
        harness.call_assignments();
        harness.call_prelude();
        let export = harness.jacobian_export(0, entry);
        assert_eq!(harness.call(&export), 0);
        let value = harness.read_f64(FRAME_RESULT_OFFSET as usize);
        assert!(
            value.is_finite(),
            "d I(p, n) / d V(t) at V(p, n) = 0 under wasm is {value}; the base term is 0.5 · 0^-0.5 · 0 and must be 0"
        );
        assert_eq!(value, 0.0);
    }

    /// The wasm half of
    /// `native::x64::tests::condition_snapshot_of_an_untaken_block_stays_out_of_the_physics`:
    /// the plan is shared, so a hoisted inner-`if` snapshot that reads a slot
    /// the untaken block did not write must not select the block's assignment
    /// on a second pass either. `I(p, n) = g · V(p, n)` with `g = 1.0` below
    /// `vth`; a leaking snapshot would make it `2.0 · V(p, n)`.
    #[test]
    fn a_condition_snapshot_of_an_untaken_block_stays_out_of_the_wasm_physics() {
        use std::mem::size_of;

        use super::abi::FRAME_RESULT_OFFSET;

        const SOURCE: &str = r#"
module wasm_condition_snapshot_untaken(p, n);
  inout p, n;
  electrical p, n;
  parameter real vth = 0.5;
  real g, t;
  analog begin
    g = 1.0;
    if (V(p, n) > vth) begin
      t = V(p, n) - vth;
      if (t > 0.1) g = 2.0;
    end
    t = 3.0;
    I(p, n) <+ g * V(p, n);
  end
endmodule
"#;
        const BIAS: f64 = 0.25;

        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(SOURCE, Some("wasm_condition_snapshot_untaken"))
            .expect("compile fixture");
        let mut harness = FusedKernelHarness::for_source(SOURCE, "wasm_condition_snapshot_untaken");
        let export = harness.stamp_value_export(0);
        harness.reset();
        for (index, parameter) in report.model.parameters.iter().enumerate() {
            harness.write_f64(
                FusedKernelHarness::PARAMETERS as usize + index * size_of::<f64>(),
                parameter.default,
            );
        }
        harness.write_f64(FusedKernelHarness::VOLTAGES as usize, BIAS);
        harness.write_f64(
            FusedKernelHarness::VOLTAGES as usize + size_of::<f64>(),
            0.0,
        );
        for pass in 0..2 {
            harness.call_assignments();
            harness.call_prelude();
            assert_eq!(harness.call(&export), 0);
            let value = harness.read_f64(FRAME_RESULT_OFFSET as usize);
            assert_eq!(
                value, BIAS,
                "pass {pass}: I(p, n) = g · V(p, n) with g = 1.0 below vth; the snapshot of the untaken block's inner condition must not select g = 2.0"
            );
        }
    }

    /// The wasm half of
    /// `native::x64::tests::assignment_pass_power_rule_base_term_is_finite_at_a_zero_base`:
    /// the canonical evaluation publishes its power rule's base term through
    /// the variable array. `seen` is event state, so this exercises publication
    /// by the complete source body rather than a later observation pass.
    #[test]
    fn the_wasm_assignment_pass_power_rule_base_term_is_finite_at_a_zero_base() {
        use std::mem::size_of;

        const SOURCE: &str = r#"
module wasm_pow_shadow_zero_base(p, n, t);
  inout p, n, t;
  electrical p, n, t;
  parameter integer sh = 0;
  real a, q, c, seen;
  analog begin
    if (sh != 0)
      a = V(p, n) + V(t);
    else
      a = V(p, n);
    q = 1.0e-12 * pow(a, 0.5);
    c = ddx(q, V(t));
    @(initial_step) seen = c;
    I(p, n) <+ ddt(q);
    I(p, n) <+ 1.0e-3 * V(p, n);
  end
endmodule
"#;

        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(SOURCE, Some("wasm_pow_shadow_zero_base"))
            .expect("compile fixture");
        assert!(
            report.model.num_variables <= 32,
            "the harness's variable region holds 32 slots"
        );
        let slot = |name: &str| {
            report
                .model
                .variable_names
                .iter()
                .position(|variable| variable == name)
                .unwrap_or_else(|| panic!("variable {name}"))
        };
        let (a, c) = (slot("a"), slot("c"));
        let mut harness = FusedKernelHarness::for_source(SOURCE, "wasm_pow_shadow_zero_base");
        harness.reset();
        for (index, parameter) in report.model.parameters.iter().enumerate() {
            harness.write_f64(
                FusedKernelHarness::PARAMETERS as usize + index * size_of::<f64>(),
                parameter.default,
            );
        }
        let variable =
            |index: usize| FusedKernelHarness::VARIABLES as usize + index * size_of::<f64>();

        // Away from zero first, to prove the pass writes the slots this test
        // reads: `a` is `V(p, n)` and `c` is 0 because `a` does not carry V(t).
        for (index, value) in [0.09, 0.0, 0.0].into_iter().enumerate() {
            harness.write_f64(
                FusedKernelHarness::VOLTAGES as usize + index * size_of::<f64>(),
                value,
            );
        }
        harness.call_assignments();
        harness.call_prelude();
        assert_eq!(harness.read_f64(variable(a)), 0.09, "the pass publishes a");
        assert_eq!(harness.read_f64(variable(c)), 0.0, "dq/dV(t) at a = 0.09");

        // At the zero base the same term is `0.5 · 0^-0.5 · 0`.
        harness.write_f64(FusedKernelHarness::VOLTAGES as usize, 0.0);
        harness.call_assignments();
        harness.call_prelude();
        let value = harness.read_f64(variable(c));
        assert!(
            value.is_finite(),
            "c = ddx(q, V(t)) at V(p, n) = 0 under wasm is {value}; the base term is 0.5 · 0^-0.5 · 0 and must be 0"
        );
        assert_eq!(value, 0.0);
    }

    /// The fused stamp driver writes each derivative to the slot the device
    /// reads it back from.
    ///
    /// The device consumes one flat, model-order Jacobian array indexed by a
    /// running per-stamp base. An error in the emitted output index would not
    /// fail anything: it would attribute one contribution's derivative to
    /// another and converge on a wrong answer. So the entries are compared
    /// slot by slot against the per-entry exports, and the model is chosen so
    /// the values differ.
    #[test]
    fn fused_stamp_calls_each_pure_resistor_derivative_once() {
        use wasmparser::{Operator, Parser, Payload};
        let source = "module r(p,n); inout p,n; electrical p,n;
            parameter real g=0.01; analog I(p,n)<+g*V(p,n); endmodule";
        let report = VerilogACompiler::default()
            .compile_runtime(source, None)
            .unwrap();
        let model = compile_model_value_module(&report.model, &report.canonical_ir).unwrap();
        let mut exports = std::collections::HashMap::new();
        let mut bodies = Vec::new();
        for item in Parser::new(0).parse_all(model.module().bytes()) {
            match item.unwrap() {
                Payload::ExportSection(section) => {
                    for export in section {
                        let e = export.unwrap();
                        exports.insert(e.name, e.index);
                    }
                }
                Payload::CodeSectionEntry(body) => bodies.push(body),
                _ => {}
            }
        }
        let start = exports[model.entries()[0].export_name()];
        let index = exports[model.stamp_kernel_export().unwrap()] - start;
        let jacobians: Vec<_> = model
            .entries()
            .iter()
            .filter(|e| matches!(e.role(), WasmJitValueRole::Jacobian { .. }))
            .map(|e| exports[e.export_name()])
            .collect();
        assert_eq!(jacobians.len(), 4);
        let calls = bodies[index as usize]
            .get_operators_reader()
            .unwrap()
            .into_iter()
            .filter(|op| {
                matches!(op, Ok(Operator::Call { function_index })
                if jacobians.contains(function_index))
            })
            .count();
        assert_eq!(calls, 2);
    }

    #[test]
    fn fused_stamp_kernel_publishes_the_per_entry_jacobians() {
        use std::mem::size_of;

        use super::abi::{FRAME_JACOBIANS_LEN_OFFSET, FRAME_RESULT_OFFSET};

        let mut harness = FusedKernelHarness::new();
        let kernel_export = harness
            .artifact
            .stamp_kernel_export()
            .expect("a model whose Jacobians read no later contribution must fuse")
            .to_owned();
        let stamp_count = harness.stamp_count();
        assert!(
            harness.stamp_jacobians.iter().any(|entries| *entries >= 2),
            "one stamp must carry several Jacobian entries, or the per-stamp \
             output base is never exercised"
        );

        // Per-entry path, interleaved exactly as the driver runs it: a stamp's
        // value publishes before its own derivatives are evaluated.
        harness.reset();
        harness.call_assignments();
        harness.call_prelude();
        let mut per_entry = Vec::with_capacity(harness.jacobian_count());
        for stamp in 0..stamp_count {
            let export = harness.stamp_value_export(stamp);
            assert_eq!(harness.call(&export), 0);
            let value = harness.read_f64(FRAME_RESULT_OFFSET as usize);
            harness.write_f64(
                FusedKernelHarness::SEQUENTIAL_CURRENTS as usize + stamp * size_of::<f64>(),
                value,
            );
            for entry in 0..harness.stamp_jacobians[stamp] {
                let export = harness.jacobian_export(stamp, entry);
                assert_eq!(harness.call(&export), 0);
                per_entry.push(harness.read_f64(FRAME_RESULT_OFFSET as usize));
            }
        }

        // Fused path: one call publishing every contribution and derivative.
        harness.reset();
        assert_eq!(harness.call(&kernel_export), 0);
        for stamp in 0..stamp_count {
            let base = harness.jacobian_base(stamp);
            for entry in 0..harness.stamp_jacobians[stamp] {
                let slot = base + entry;
                let published = harness
                    .read_f64(FusedKernelHarness::JACOBIANS as usize + slot * size_of::<f64>());
                let expected = per_entry[slot];
                assert_eq!(
                    published.to_bits(),
                    expected.to_bits(),
                    "stamp {stamp} entry {entry}: fused driver published {published}, \
                     per-entry produced {expected}"
                );
            }
        }
        assert!(
            per_entry.iter().filter(|value| **value != 0.0).count() >= 2,
            "the comparison must exercise several non-trivial derivatives"
        );
        assert!(
            per_entry.windows(2).any(|pair| pair[0] != pair[1]),
            "the derivatives must differ, or a permuted output slot would go \
             unnoticed"
        );

        // A deactivated stamp evaluates no derivative at all.
        harness.reset();
        harness.deactivate_every_stamp();
        assert_eq!(harness.call(&kernel_export), 0);
        for slot in 0..harness.jacobian_count() {
            assert_eq!(
                harness.read_f64(FusedKernelHarness::JACOBIANS as usize + slot * size_of::<f64>()),
                0.0,
                "Jacobian slot {slot} was written while its stamp was inactive"
            );
        }

        // A frame that disagrees with the module about the model's shape fails
        // the dispatch rather than leaving a stale zero to be stamped as a real
        // derivative.
        harness.reset();
        harness.poke_frame_u32(FRAME_JACOBIANS_LEN_OFFSET, 0);
        assert_eq!(
            harness.call(&kernel_export),
            super::WASM_JIT_STATUS_RUNTIME_ERROR
        );
    }

    /// A non-finite contribution stops the driver before it is published.
    ///
    /// On the per-entry path the device audits each value as it comes back, so
    /// an infinity never reaches the solver. A fused driver publishes into the
    /// context itself, so the audit has to be inside the generated code -- and
    /// it has to run before the store, not after, or the contribution the
    /// device reads back is already wrong.
    #[test]
    fn a_non_finite_contribution_fails_the_fused_driver_before_publishing_it() {
        use std::mem::size_of;

        use super::abi::FRAME_ERROR_STATUS_OFFSET;

        let mut harness =
            FusedKernelHarness::for_source(FUSED_KERNEL_OVERFLOW_SOURCE, "wasm_kernel_overflow");
        let kernel_export = harness
            .artifact
            .evaluation_kernel_export()
            .expect("a model with no prior-current reads must fuse")
            .to_owned();
        assert_eq!(harness.stamp_count(), 2);

        harness.reset();
        assert_eq!(
            harness.call(&kernel_export),
            super::WASM_JIT_STATUS_RUNTIME_ERROR,
            "an overflowing contribution must fail the dispatch"
        );
        assert_eq!(
            harness.read_i32(FRAME_ERROR_STATUS_OFFSET as usize),
            super::WASM_JIT_STATUS_RUNTIME_ERROR,
            "the frame must record why, not only that the status was non-zero"
        );

        let published = harness.read_f64(FusedKernelHarness::SEQUENTIAL_CURRENTS as usize);
        assert_eq!(
            published,
            4.0_f64.ln(),
            "the driver must keep the contributions it evaluated before the bad one"
        );
        assert_eq!(
            harness.read_f64(FusedKernelHarness::SEQUENTIAL_CURRENTS as usize + size_of::<f64>()),
            0.0,
            "the infinity must never be stored where the device reads contributions"
        );
    }

    #[cfg(all(
        feature = "native",
        any(target_arch = "aarch64", target_arch = "x86_64")
    ))]
    #[test]
    fn browser_wasm_and_host_native_jits_match_for_real_pure_model() {
        use std::mem::size_of;

        use wasmi::{Engine, Linker, Memory, MemoryType, Module, Store};

        use super::{
            WASM_JIT_IMPORT_MODULE, WASM_JIT_MEMORY_IMPORT, WasmJitValueRole,
            codegen::WASM_JIT_EVAL_HELPER_IMPORT,
        };
        use crate::native::{EvalContext, compile_native_with_canonical_ir};
        use crate::wasm_jit::abi::{
            FRAME_ABI_VERSION_OFFSET, FRAME_BYTE_LEN_OFFSET, FRAME_MAGIC_OFFSET,
            FRAME_PARAMETERS_LEN_OFFSET, FRAME_PARAMETERS_PTR_OFFSET,
            FRAME_PRELUDE_SLOTS_LEN_OFFSET, FRAME_PRELUDE_SLOTS_PTR_OFFSET, FRAME_RESULT_OFFSET,
            FRAME_TERMINAL_VOLTAGES_LEN_OFFSET, FRAME_TERMINAL_VOLTAGES_PTR_OFFSET,
            FRAME_VARIABLES_LEN_OFFSET, FRAME_VARIABLES_PTR_OFFSET,
        };

        let source = r#"
`include "disciplines.vams"
module jit_differential(p, n);
  inout p, n;
  electrical p, n;
  parameter real gain = 2.0;
  real scaled;
  analog begin
    scaled = exp(V(p, n)) + gain;
    I(p, n) <+ scaled / gain + flicker_noise(3.0 * gain, 1.5, "differential");
  end
endmodule
"#;
        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(source, Some("jit_differential"))
            .expect("compile differential model");
        let native = compile_native_with_canonical_ir(&report.model, &report.canonical_ir)
            .expect("compile host-native differential model");
        let artifact = compile_model_value_module(&report.model, &report.canonical_ir)
            .expect("compile browser-WASM differential model");

        let params = [2.0_f64];
        let voltages = [4.0_f64.ln(), 0.0];
        let mut native_variables = vec![0.0_f64; report.model.num_variables];
        let mut native_prelude_slots =
            vec![0.0_f64; native.required_storage().prelude_slots.max(1)];
        let mut native_context = EvalContext::empty_for_test();
        native_context.params = params.as_ptr();
        native_context.voltages = voltages.as_ptr();
        native_context.num_terminals = report.model.num_terminals;
        native_context.prelude_slots = native_prelude_slots.as_mut_ptr();
        native_context.prelude_slots_len = native_prelude_slots.len();
        native.run_assignments(&native_context, native_variables.as_mut_ptr());
        // Both backends publish their prelude between the assignment pass and
        // the first entry, and this test's whole claim is that the two agree
        // entry by entry — so both have to have run it, or it compares one
        // route's values against the other route's seeded zeros.
        native.run_prelude(&native_context, native_variables.as_ptr());
        assert!(native_context.take_runtime_error().is_none());

        let engine = Engine::default();
        let module = Module::new(&engine, artifact.module().bytes())
            .expect("compile generated module in independent WebAssembly engine");
        let mut store = Store::new(&engine, ());
        let memory = Memory::new(&mut store, MemoryType::new(1, None))
            .expect("allocate imported primary memory");
        let mut linker = Linker::new(&engine);
        linker
            .define(WASM_JIT_IMPORT_MODULE, WASM_JIT_MEMORY_IMPORT, memory)
            .expect("define memory import");
        linker
            .func_wrap(
                WASM_JIT_IMPORT_MODULE,
                WASM_JIT_EVAL_HELPER_IMPORT,
                |_: i32,
                 opcode: i32,
                 aux0: i32,
                 aux1: i32,
                 aux2: i64,
                 operand0: f64,
                 operand1: f64,
                 operand2: f64,
                 operand3: f64,
                 operand4: f64|
                 -> f64 {
                    super::runtime::evaluate_helper(
                        opcode,
                        aux0,
                        aux1,
                        aux2,
                        [operand0, operand1, operand2, operand3, operand4],
                        &[],
                    )
                    .expect("pure differential helper operation")
                },
            )
            .expect("define helper import");
        super::codegen::define_test_math_imports(&mut linker, memory);
        let instance = linker
            .instantiate_and_start(&mut store, &module)
            .expect("instantiate browser-WASM differential model");

        const FRAME_OFFSET: usize = 0;
        const PARAMS_OFFSET: usize = 256;
        const VOLTAGES_OFFSET: usize = 512;
        const VARIABLES_OFFSET: usize = 768;
        const PRELUDE_SLOTS_OFFSET: usize = 4096;
        let mut frame = vec![0_u8; super::WASM_JIT_EVAL_FRAME_BYTES as usize];
        let mut write_frame_u32 = |offset: u64, value: u32| {
            frame[offset as usize..offset as usize + size_of::<u32>()]
                .copy_from_slice(&value.to_le_bytes());
        };
        write_frame_u32(FRAME_MAGIC_OFFSET, super::WASM_JIT_FRAME_MAGIC);
        write_frame_u32(FRAME_ABI_VERSION_OFFSET, super::WASM_JIT_ABI_VERSION);
        write_frame_u32(FRAME_BYTE_LEN_OFFSET, super::WASM_JIT_EVAL_FRAME_BYTES);
        write_frame_u32(FRAME_PARAMETERS_PTR_OFFSET, PARAMS_OFFSET as u32);
        write_frame_u32(FRAME_PARAMETERS_LEN_OFFSET, params.len() as u32);
        write_frame_u32(FRAME_TERMINAL_VOLTAGES_PTR_OFFSET, VOLTAGES_OFFSET as u32);
        write_frame_u32(FRAME_TERMINAL_VOLTAGES_LEN_OFFSET, voltages.len() as u32);
        write_frame_u32(FRAME_VARIABLES_PTR_OFFSET, VARIABLES_OFFSET as u32);
        write_frame_u32(FRAME_VARIABLES_LEN_OFFSET, native_variables.len() as u32);
        write_frame_u32(FRAME_PRELUDE_SLOTS_PTR_OFFSET, PRELUDE_SLOTS_OFFSET as u32);
        write_frame_u32(
            FRAME_PRELUDE_SLOTS_LEN_OFFSET,
            artifact.prelude_slots() as u32,
        );
        memory
            .write(&mut store, FRAME_OFFSET, &frame)
            .expect("write WASM evaluation frame");
        for (index, value) in params.into_iter().enumerate() {
            memory
                .write(
                    &mut store,
                    PARAMS_OFFSET + index * size_of::<f64>(),
                    &value.to_le_bytes(),
                )
                .expect("write WASM parameter");
        }
        for (index, value) in voltages.into_iter().enumerate() {
            memory
                .write(
                    &mut store,
                    VOLTAGES_OFFSET + index * size_of::<f64>(),
                    &value.to_le_bytes(),
                )
                .expect("write WASM terminal voltage");
        }
        memory
            .write(
                &mut store,
                VARIABLES_OFFSET,
                &vec![0_u8; native_variables.len() * size_of::<f64>()],
            )
            .expect("clear WASM variables");

        if let Some(export) = artifact.assignment_export() {
            let assignment = instance
                .get_typed_func::<i32, i32>(&store, export)
                .expect("resolve WASM assignment kernel");
            assert_eq!(
                assignment
                    .call(&mut store, FRAME_OFFSET as i32)
                    .expect("run WASM assignment kernel"),
                super::WASM_JIT_STATUS_OK
            );
        }
        if let Some(export) = artifact.prelude_export() {
            let prelude = instance
                .get_typed_func::<i32, i32>(&store, export)
                .expect("resolve WASM prelude");
            assert_eq!(
                prelude
                    .call(&mut store, FRAME_OFFSET as i32)
                    .expect("run WASM prelude"),
                super::WASM_JIT_STATUS_OK
            );
        }
        let wasm_variables = (0..native_variables.len())
            .map(|index| {
                let offset = VARIABLES_OFFSET + index * size_of::<f64>();
                f64::from_le_bytes(
                    memory.data(&store)[offset..offset + size_of::<f64>()]
                        .try_into()
                        .unwrap(),
                )
            })
            .collect::<Vec<_>>();

        assert_eq!(wasm_variables, native_variables);
        let mut compared_stamp = false;
        let mut compared_jacobian = false;
        let mut compared_noise_psd = false;
        let mut compared_noise_exponent = false;
        for entry in artifact.entries() {
            let expected = match entry.role() {
                WasmJitValueRole::Assignment { .. } | WasmJitValueRole::Prelude => continue,
                // `tests/compiled_setup.rs` holds what configures an instance.
                WasmJitValueRole::ParameterConstraint { .. }
                | WasmJitValueRole::EquationAbstol { .. }
                | WasmJitValueRole::OperatorOperand { .. } => continue,
                WasmJitValueRole::ParameterDefault { parameter_index } => native
                    .run_parameter_default(
                        *parameter_index as usize,
                        &native_context,
                        native_variables.as_ptr(),
                    ),
                WasmJitValueRole::StaticCondition { stamp_index } => native.run_static_condition(
                    *stamp_index as usize,
                    &native_context,
                    native_variables.as_ptr(),
                ),
                WasmJitValueRole::LimiterCorrection { stamp_index } => native
                    .run_limiter_correction(
                        *stamp_index as usize,
                        &native_context,
                        native_variables.as_ptr(),
                    ),
                WasmJitValueRole::StampValue { stamp_index } => {
                    compared_stamp = true;
                    native.run_stamp_value(
                        *stamp_index as usize,
                        &native_context,
                        native_variables.as_ptr(),
                    )
                }
                WasmJitValueRole::Jacobian {
                    stamp_index,
                    entry_index,
                } => {
                    compared_jacobian = true;
                    native.run_jacobian(
                        *stamp_index as usize,
                        *entry_index as usize,
                        &native_context,
                        native_variables.as_ptr(),
                    )
                }
                WasmJitValueRole::ReactiveJacobian {
                    stamp_index,
                    entry_index,
                } => native.run_reactive_jacobian(
                    *stamp_index as usize,
                    *entry_index as usize,
                    &native_context,
                    native_variables.as_ptr(),
                ),
                WasmJitValueRole::NoisePowerSpectralDensity { noise_index } => {
                    compared_noise_psd = true;
                    native.run_noise_psd(
                        *noise_index as usize,
                        &native_context,
                        native_variables.as_ptr(),
                    )
                }
                WasmJitValueRole::NoiseExponent { noise_index } => {
                    compared_noise_exponent = true;
                    native.run_noise_exponent(
                        *noise_index as usize,
                        &native_context,
                        native_variables.as_ptr(),
                    )
                }
                WasmJitValueRole::NoiseGain {
                    noise_index,
                    injection_index,
                } => native.run_noise_gain(
                    *noise_index as usize,
                    *injection_index as usize,
                    &native_context,
                    native_variables.as_ptr(),
                ),
                // The metadata publishes past the module's variables, which
                // this frame does not reserve; its own test measures it.
                WasmJitValueRole::NoiseMetadata => continue,
            }
            .expect("native manifest entry");
            let function = instance
                .get_typed_func::<i32, i32>(&store, entry.export_name())
                .expect("resolve WASM manifest entry");
            assert_eq!(
                function
                    .call(&mut store, FRAME_OFFSET as i32)
                    .expect("run WASM manifest entry"),
                super::WASM_JIT_STATUS_OK,
                "{}",
                entry.export_name()
            );
            let actual = f64::from_le_bytes(
                memory.data(&store)
                    [FRAME_RESULT_OFFSET as usize..FRAME_RESULT_OFFSET as usize + size_of::<f64>()]
                    .try_into()
                    .unwrap(),
            );
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "{} ({:?})",
                entry.export_name(),
                entry.role()
            );
        }
        assert!(compared_stamp);
        assert!(compared_jacobian);
        assert!(compared_noise_psd);
        assert!(compared_noise_exponent);
    }
}
