//! # RSpice Verilog-A/AMS Compiler
//!
//! A compiler for the Verilog-AMS Language Reference Manual (LRM) 2.4, both
//! halves of it: the supported analog subset commonly called Verilog-A, and
//! the supported discrete subset (IEEE 1364-2005 digital constructs carrying
//! four-state values ([`four_state`]) and real-valued nets), with the
//! mixed-discipline net-boundary machinery of clause 7 in [`connect`].
//!
//! ## Architecture
//!
//! Source text is lowered through a fixed front end and then fans out to
//! four independent backends:
//!
//! 1. **Preprocessing** ([`preprocessor`]) - `` `include ``/`` `define ``
//!    expansion, with the standard VAMS headers built in ([`stdlib`])
//! 2. **Lexical Analysis** ([`lexer`]) - Tokenizes Verilog-A/AMS source code
//! 3. **Parsing** ([`parser`]) - Produces an Abstract Syntax Tree ([`ast`])
//! 4. **Semantic Analysis** ([`semantic`]) - Type checking, symbol and
//!    discipline resolution
//! 5. **IR Generation** ([`ir`], [`expr_converter`]) - Device equations plus
//!    forward-mode symbolic derivatives, so Jacobians are analytic
//! 6. **Canonical IR** ([`canonical_ir`]) - The validated, content-digested
//!    HIR/MIR artifact that the backends consume
//!
//! The backends are [`codegen`], emitting a bytecode [`CompiledModel`] run by
//! [`vm`]; `native`, a JIT behind the `native` feature; `wasm_jit`, a
//! WebAssembly JIT behind the `wasm-jit` feature; and `rust_backend`, an
//! offline emitter behind `rust-codegen` that turns canonical IR into Rust source compiled directly
//! into `rspice-core`. The first three are driven in-process through
//! [`device::VerilogADevice`]; the last runs ahead of the build.
//!
//! Besides `compile`, which returns the bytecode model, [`VerilogACompiler`]
//! has three families of entry point:
//! `compile_canonical_ir*` for the canonical artifact alone, `compile_runtime`
//! / `compile_file_runtime_with_metadata_and_control` for both artifacts from a single
//! parse, and `compile_virtual_runtime*` for sealed [`VirtualSourceBundle`]s
//! that never touch the file system.
//!
//! ## Language support
//!
//! The supported subset, the constructs that are accepted but inert, and the
//! constructs that are rejected outright are enumerated in the crate README;
//! [`connect`] carries its own clause-by-clause table for the net-boundary
//! rules, including what it refuses by name. Unsupported input is always a
//! [`CompileError`] naming the construct and its span — the compiler does not
//! silently drop what it cannot lower, and [`semantic`] carries tests pinning
//! that.

#![allow(
    clippy::assertions_on_constants,
    clippy::collapsible_if,
    clippy::filter_map_bool_then,
    clippy::if_same_then_else,
    clippy::items_after_test_module,
    clippy::manual_is_multiple_of,
    clippy::map_identity,
    clippy::match_like_matches_macro,
    clippy::needless_borrow,
    clippy::needless_lifetimes,
    clippy::ptr_arg,
    clippy::question_mark,
    clippy::redundant_guards,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::unnecessary_map_or,
    clippy::unnecessary_unwrap
)]

#[doc(hidden)]
pub mod analog_occurrences;
pub mod analog_tasks;
mod array_index;
mod array_values;
pub mod ast;
mod branch_identity;
mod canonical_compat;
pub mod canonical_ir;
pub mod codegen;
mod compile_stack;
pub mod connect;
mod connection_artifact;
mod connection_configuration;
mod derivative_rules;
pub mod disciplines;
pub mod error;
pub mod expr_converter;
mod external_cells;
pub mod four_state;
pub mod generated_source;
mod integer_runtime;
pub mod ir;
pub mod json_float;
mod keyword_sets;
pub mod language_catalog;
pub mod lexer;
pub mod metrics;
mod noise_spectrum;
mod numeric_literal;
pub mod parser;
mod prepared_diagnostics;
mod prepared_source;
mod prepared_virtual_source;
pub mod preprocessor;
mod reaching_definition;
pub mod row_charge;
pub mod runtime_report;
#[cfg(feature = "rust-codegen")]
pub mod rust_backend;
pub mod semantic;
pub mod source;
mod source_diagnostics;
pub mod source_reading;
pub mod specialist;
pub mod stdlib;
pub mod time_scale;
use rspice_veriloga_runtime::timing_contract;
pub mod types;
pub mod virtual_source;

#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub(crate) mod jit;

/// Digital processes, tasks and functions compiled to machine code: what a
/// digital host runs in place of the process interpreter.
#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub mod digital_jit {
    pub use crate::jit::digital::{DigitalKernelScratch, DigitalProgram, compile};
}

/// Deterministic standard-WebAssembly JIT compiler and verifier.
///
/// The generated modules are instantiated by the browser worker. Keeping the
/// emitter host-testable lets release qualification validate every emitted
/// byte without requiring a browser process.
#[cfg(feature = "wasm-jit")]
pub mod wasm_jit;

/// SPICE behavioural expressions compiled to machine code and WebAssembly.
#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub mod spice_kernel;

/// Laplace (s-domain) filters for transient analysis
pub mod laplace;

/// Z-domain (sampled-data) filters for the zi_* operators
pub use rspice_veriloga_runtime::zfilter;

/// Virtual machine for bytecode execution
pub mod vm;

/// Small-signal linearization from the compiled model
pub mod small_signal;

/// Device interface for circuit simulation
pub mod device;

/// Native code generation and compilation (feature-gated)
#[cfg(feature = "native")]
pub mod native;

mod parameter_override;

// Re-export primary types
pub use ast::{Module, SourceFile};
pub use codegen::{CodeGenerator, CompiledModel};
pub use error::{CompileError, CompileResult};
pub use external_cells::ExternalCell;
pub use lexer::{Lexer, Token, TokenKind};
pub use metrics::{
    CfgStructureMetrics, Measured, NoPipelineControl, PhaseTiming, PipelineCancelled,
    PipelineControl, PipelineMetrics, PipelinePhase,
};
pub use parameter_override::ScalarParameterValue;
/// The paramset name and declaration ordinal (from 1) of a module compiled for
/// one of several paramsets that share a name (Verilog-AMS LRM 2.4 section
/// 6.4.2), which a simulator picks among per instance.
pub fn paramset_overload(module: &str) -> Option<(&str, usize)> {
    let (name, ordinal) = module.rsplit_once(parser::PARAMSET_OVERLOAD_MARK)?;
    Some((name, ordinal.parse().ok()?))
}
pub use parser::Parser;
pub use preprocessor::{
    FileSystemSourceProvider, PreprocessedDependency, PreprocessedInclude, Preprocessor,
    PreprocessorError, ReleasePatchError, SourceDocument, SourceDocumentOrigin, SourceProvider,
    SourceProviderLimits, SpectrumParameters, patch_shipped_source,
};
pub use runtime_report::{
    BackendQualificationError, CompileDiagnostic, CompileDiagnosticPhase,
    CompileDiagnosticSeverity, CompileDiagnosticSpan, CompileSourcePosition, DeclaredParameter,
    InterpreterFallbackPolicy, RuntimeAbiFormalPort, RuntimeAbiParameter, RuntimeAbiParameterRange,
    RuntimeAbiParameterValue, RuntimeAbiPort, RuntimeAbiRangeBound, RuntimeAbiRangeValue,
    RuntimeAbiSummary, RuntimeArtifactIntegrityError, RuntimeCompileReport,
    RuntimeIntegrationTolerance, RuntimeQualificationOptions, RuntimeTarget, RuntimeTargetMaturity,
    RuntimeTargetQualification, RuntimeTargetQualifications, RuntimeTargetReadiness,
    compile_diagnostics,
};
pub use semantic::{ParameterScope, SemanticAnalyzer};
pub use source::{SourceId, SourceMap, Span};
pub use specialist::{
    SpecialistCheckDisposition, SpecialistCheckKind, SpecialistCheckSummary, SpecialistCodeAction,
    SpecialistEvidence, SpecialistFinding, SpecialistFindingSeverity, SpecialistLocation,
    SpecialistModuleInstance, SpecialistReport, SpecialistSpan,
};
pub use types::{FunctionRegistry, ParameterRange, ValueType};
pub use virtual_source::{
    VirtualCompileLimits, VirtualRuntimeCompilation, VirtualRuntimeCompileFailure,
    VirtualSourceBundle, VirtualSourceDependency, VirtualSourceDiagnostic, VirtualSourceError,
    VirtualSourceFile, VirtualSourceInclude,
};

/// What one source file says about Verilog-AMS LRM 2.4 clause 7.
#[derive(Debug, Clone, Default)]
pub struct ConnectSpecification {
    /// Identity of the exact preprocessed closure used to interpret the rules.
    pub source_identity: String,
    /// Exact prepared source for executable connect-body elaboration. No later
    /// file read or preprocessing pass may replace the selected closure.
    pub source: Option<std::sync::Arc<str>>,
    /// Declarations token-equivalent to a shipped delegation signature, and
    /// which signature each matches.
    pub builtin_delegations: std::collections::BTreeMap<String, connect::library::BuiltinSignature>,
    /// Validated `connectmodule` declarations and named `connectrules` blocks.
    /// Use `rules.select_block(name)` to choose among alternative configurations.
    pub rules: connect::ConnectRuleTable,
    /// Disciplines and natures from the same active source closure as the rules.
    pub disciplines: disciplines::DisciplineDb,
    /// Whether the file declares an ordinary `module` as well.
    ///
    /// A file that declares only connect modules is a connect library: it has
    /// no device for a deck to instantiate, and asking a compiler for one
    /// would fail on a file that is perfectly well formed. Section 7.5 makes a
    /// connect module a module, but not one an instance card names — the
    /// simulator instantiates it, per section 7.8.
    pub declares_module: bool,
}

pub use connection_artifact::ConnectionLibraryArtifact;
pub use connection_configuration::ConnectionConfiguration;
pub use prepared_source::{
    MapConfig, PreparedRuntimeSource, PreparedSourceDependency, UnitFile, UnitLibraries,
};
pub use prepared_virtual_source::{
    MappedVirtualSource, PreparedVirtualSource, VirtualSourceClosure,
};
pub use source_diagnostics::SourceCompileDiagnostic;

/// Failure at the source-provider or compiler boundary.
#[derive(Debug, thiserror::Error)]
pub enum ProviderCompileError {
    #[error(transparent)]
    Source(#[from] PreprocessorError),
    #[error("{source}")]
    Compile {
        #[source]
        source: CompileError,
        diagnostics: Vec<SourceCompileDiagnostic>,
    },
}

impl From<CompileError> for ProviderCompileError {
    fn from(source: CompileError) -> Self {
        Self::Compile {
            source,
            diagnostics: Vec::new(),
        }
    }
}

/// Result of compiling a Verilog-A source file from disk.
///
/// Includes the compiled model artifact and canonical dependency paths
/// discovered during preprocessing (`include` expansion).
#[derive(Debug, Clone)]
pub struct CompiledFile {
    /// Compiled model artifact used by the simulation engine.
    pub model: CompiledModel,
    /// The selected module's public parameters as declared: typed and
    /// textual defaults and ranges the compiled model does not keep.
    pub parameters: Vec<DeclaredParameter>,
    /// The selected module's header ports as declared: direction,
    /// discipline and width, each naming its terminals in the model.
    pub ports: Vec<RuntimeAbiFormalPort>,
    /// Canonical source/include dependencies captured at compile time.
    pub dependencies: Vec<std::path::PathBuf>,
    /// Structured phase timings and work-size counters.
    pub metrics: PipelineMetrics,
    /// Nonfatal compiler diagnostics resolved against original source documents.
    pub diagnostics: Vec<SourceCompileDiagnostic>,
}

/// What [`VerilogACompiler`] compiled from one preprocessed source.
struct CompiledSource {
    model: CompiledModel,
    parameters: Vec<DeclaredParameter>,
    ports: Vec<RuntimeAbiFormalPort>,
    diagnostics: Vec<CompileDiagnostic>,
}

/// Extra work requested by a source-provider host that needs an executable
/// with the selected module's defaults. The ordinary metadata path neither
/// builds the canonical artifact nor constructs a device.
struct ProviderBackendCheck {
    backend: device::RuntimeBackend,
    package: String,
    source_map: prepared_diagnostics::PreparedSourceMap,
    failure_span: Option<Span>,
}

impl ProviderBackendCheck {
    fn construct(
        &mut self,
        model: CompiledModel,
        artifact: &canonical_ir::CanonicalIrArtifact,
        analyzed: &semantic::AnalyzedFile,
        control: &dyn PipelineControl,
    ) -> CompileResult<CompiledModel> {
        use device::{RuntimeBackend, VerilogADevice};
        use vm::VmError;

        let target = match self.backend {
            RuntimeBackend::NativeJit => RuntimeTarget::NativeJit,
            RuntimeBackend::Interpreter => RuntimeTarget::BytecodeVm,
            RuntimeBackend::WasmJit => RuntimeTarget::WasmJit,
        };
        let declared = analyzed.source.items.iter().find_map(|item| match item {
            ast::Item::Module(module) | ast::Item::ConnectModule(module)
                if module.name == model.name =>
            {
                Some(module)
            }
            _ => None,
        });
        let model = std::sync::Arc::new(model);
        let refuse = |readiness, detail: String| BackendQualificationError {
            target,
            readiness,
            detail: format!("module '{}' with default parameters: {detail}", model.name),
        };
        self.failure_span = declared.map(|module| module.span);
        if self.backend != VerilogADevice::RUNTIME_BACKEND {
            return Err(refuse(
                RuntimeTargetReadiness::Unavailable,
                "this build does not provide the requested backend".into(),
            )
            .into());
        }
        let nodes: Vec<_> = (1..=model.terminal_names.len()).collect();
        match VerilogADevice::try_new_with_canonical_ir_and_control(
            model.name.clone(),
            model.clone(),
            artifact,
            &nodes,
            control,
        ) {
            Ok(device)
                if self.backend == RuntimeBackend::NativeJit && !device.is_using_native() =>
            {
                return Err(refuse(
                    RuntimeTargetReadiness::Rejected,
                    "construction returned no native executable".into(),
                )
                .into());
            }
            Ok(_) => {}
            Err(VmError::CompilationCancelled | VmError::Aborted) => {
                return Err(PipelineCancelled {
                    phase: PipelinePhase::RuntimeQualification,
                }
                .into());
            }
            Err(error) => {
                // Construction errors carry the failing parameter name or
                // canonical expression id. Resolve only an exact match.
                let site = match &error {
                    VmError::ParameterValue(message) => declared.and_then(|module| {
                        let (name, _) = message.strip_prefix("parameter '")?.split_once('\'')?;
                        module
                            .parameters
                            .iter()
                            .find(|p| p.name == name)
                            .map(|p| p.span)
                    }),
                    VmError::NativeJit(message) => {
                        message.split_once("ExprId(").and_then(|(_, tail)| {
                            let index = tail.split_once(')')?.0.parse::<usize>().ok()?;
                            let expr = artifact.hir.expressions.get(index)?;
                            (usize::from(expr.id) == index).then(|| {
                                Span::new(
                                    SourceId::new(expr.span.source_file_id),
                                    expr.span.start,
                                    expr.span.end,
                                )
                            })
                        })
                    }
                    _ => None,
                };
                self.failure_span = site.or(self.failure_span);
                return Err(refuse(RuntimeTargetReadiness::Rejected, error.to_string()).into());
            }
        }
        Ok(std::sync::Arc::unwrap_or_clone(model))
    }
}

/// Result of compiling a Verilog-A source file to canonical IR from disk.
///
/// Includes the canonical HIR/MIR artifact and canonical dependency
/// paths discovered during preprocessing (`include` expansion).
#[derive(Debug, Clone)]
pub struct CanonicalIrFile {
    /// Canonical HIR/MIR artifact for the selected module.
    pub artifact: canonical_ir::CanonicalIrArtifact,
    /// Canonical source/include dependencies captured at compile time.
    pub dependencies: Vec<std::path::PathBuf>,
    /// Structured phase timings and work-size counters.
    pub metrics: PipelineMetrics,
}

/// Result of compiling a Verilog-A source file for the runtime from disk.
///
/// Includes the bytecode-era compiled model, the canonical HIR/MIR
/// artifact that native JIT backends consume, and canonical dependency paths
/// discovered during preprocessing (`include` expansion).
#[derive(Debug, Clone)]
pub struct CompiledRuntimeFile {
    /// Compiled model artifact used by existing simulation metadata paths.
    pub model: CompiledModel,
    /// Canonical HIR/MIR artifact for the selected module.
    pub canonical_ir: canonical_ir::CanonicalIrArtifact,
    /// Canonical source/include dependencies captured at compile time.
    pub dependencies: Vec<std::path::PathBuf>,
    /// Captured document identities, independent of later filesystem changes.
    pub source_dependencies: Vec<PreparedSourceDependency>,
    /// Structured phase timings and work-size counters.
    pub metrics: PipelineMetrics,
    /// Nonfatal findings mapped to original source documents.
    pub diagnostics: Vec<SourceCompileDiagnostic>,
}

/// Main compiler entry point
pub struct VerilogACompiler {
    options: CompilerOptions,
}

/// A single preprocessing of a digital testbench for both root discovery
/// and elaboration. Each selected root sees the very same include contents.
#[doc(hidden)]
pub struct TestbenchUnit<'a> {
    compiler: &'a VerilogACompiler,
    expanded: preprocessor::PreprocessedSource,
}

impl TestbenchUnit<'_> {
    /// Implicit root candidates in source order and all syntactically
    /// instantiated module names. Skip modules that need parameter values.
    /// Count even empty wrappers and unselected generate arms.
    /// Neither an elaborated scope table nor an identifier search can do that.
    pub fn declared_modules(
        &self,
    ) -> CompileResult<(Vec<String>, std::collections::BTreeSet<String>)> {
        let tokens = Lexer::new(self.source(), SourceId::new(0)).collect_tokens()?;
        let unit = self
            .compiler
            .parse_unit(Parser::new(&tokens).reading_syntax_only())?;
        let mut declared = Vec::new();
        let mut instantiated = std::collections::BTreeSet::new();
        instantiated.extend(
            unit.binds
                .iter()
                .map(|bind| bind.checker.module.to_string()),
        );
        for item in &unit.items {
            let ast::Item::Module(module) = item else {
                continue;
            };
            if !module.is_interface && module.missing_parameter_value().is_none() {
                declared.push(module.name.to_string());
            }
            let generated = module
                .generates
                .iter()
                .flat_map(ast::GenerateConstruct::written_blocks)
                .flat_map(|block| &block.items.instances);
            instantiated.extend(
                module
                    .instances
                    .iter()
                    .chain(generated)
                    .map(|instance| instance.module.to_string()),
            );
        }
        Ok((declared, instantiated))
    }

    pub fn source(&self) -> &str {
        &self.expanded.source
    }

    pub fn origin(&self, offset: usize) -> Option<(&std::path::Path, usize)> {
        let lines = &self.expanded.segments;
        let segment = lines.get(lines.partition_point(|line| line.expanded_end <= offset))?;
        (segment.expanded_start <= offset).then(|| {
            self.expanded
                .locations
                .locate(offset, &segment.logical_path, segment.source_line)
        })
    }

    pub fn compile(
        &self,
        module: Option<&str>,
    ) -> CompileResult<canonical_ir::CanonicalIrArtifact> {
        self.compiler
            .compile_canonical_ir_preprocessed_with_metadata_measured(
                "<input>",
                "<input>",
                self.source(),
                module,
                &mut metrics::MetricsRecorder::with_control(
                    self.source().len(),
                    &NoPipelineControl,
                ),
            )
    }
}

pub use rspice_veriloga_runtime::LimexpMode;

impl VerilogACompiler {
    fn parse_unit(&self, parser: Parser<'_>) -> CompileResult<ast::SourceFile> {
        parser
            .selecting_delays(self.options.delay_select)
            .with_default_time_scale(self.options.default_time_scale)
            .allowing_icarus_extensions(self.options.icarus_extensions)
            .allowing_icarus_real_wire(self.options.icarus_real_wire)
            .parse_all()
            .map(|mut file| {
                if self.options.icarus_parameter_widths {
                    for item in &mut file.items {
                        if let ast::Item::Module(module) = item {
                            module.icarus_parameter_widths = true;
                        }
                    }
                }
                file
            })
            .map_err(|errors| {
                CompileError::multiple(errors.into_iter().map(CompileError::Parser).collect())
            })
    }
}

/// Compiler configuration options.
///
/// The preprocessor fields ([`include_paths`](Self::include_paths),
/// [`defines`](Self::defines), [`undefines`](Self::undefines)) change generated
/// artifacts. [`enable_ams`](Self::enable_ams) enables mixed runtime reports
/// for hosts that execute both domains.
#[derive(Debug, Clone, Default)]
pub struct CompilerOptions {
    /// Allow runtime compilation to emit the analog bytecode half of a mixed
    /// module alongside its canonical digital plan.
    ///
    /// The default remains fail-closed. Enabling this is only sound for a host
    /// that executes `RuntimeCompileReport::canonical_ir.digital` on the event
    /// scheduler; the bytecode model alone does not execute digital behavior.
    pub enable_ams: bool,
    /// Directories searched by `` `include `` directives, in order. Consulted
    /// only by the file-system-backed entry points; the sealed in-memory paths
    /// ([`VerilogACompiler::compile_runtime`] and the virtual-bundle APIs)
    /// deliberately ignore them.
    pub include_paths: Vec<std::path::PathBuf>,
    /// Macros predefined before preprocessing, as `(name, value)`. A `None`
    /// value defines the macro as the empty string.
    pub defines: Vec<(String, Option<String>)>,
    /// Standard preprocessor macros to remove before [`Self::defines`] is
    /// applied, letting a caller replace a built-in definition rather than
    /// redefine it.
    pub undefines: Vec<String>,
    /// (Module, parameter, value) string overrides available for per-instance
    /// input files. The active provider alone supplies the referenced bytes.
    pub string_overrides: SpectrumParameters,
    /// Compile `$strobe`, `$display` and the other output tasks as warned
    /// no-ops instead of journaling them for the host to print. The built-in
    /// generator sets it: printing from the shipped compact models changes
    /// their generated code and is a separate decision.
    pub discard_output_tasks: bool,
    /// Whether `limexp` keeps its historical tangent or converges to `exp`.
    pub limexp: LimexpMode,

    /// Verilog-AMS §7.4.4 interconnect resolution before converter selection.
    /// The default is basic. Detail extends the analog region down the hierarchy.
    pub discipline_resolution: connect::ResolutionMode,
    /// The resolution a plain `wreal` net takes.
    ///
    /// [`DigitalRealResolution::Single`] by default: Verilog-AMS LRM 2.4
    /// section 6.5.3's one driver, a second refused. A host that offers
    /// Cadence's `-wreal_resolution` choice (RSpice's `.options
    /// wreal_resolution`) names another here, and every `wreal` declaration
    /// is read as the `wrealsum`, `wrealavg`, `wrealmin` or `wrealmax` it
    /// names before analysis, so each stage after it sees one declaration
    /// and the canonical IR states the resolution every net has.
    ///
    /// [`DigitalRealResolution::Single`]: canonical_ir::digital::DigitalRealResolution::Single
    pub wreal_resolution: canonical_ir::digital::DigitalRealResolution,
    /// The SPICE cells a design may instantiate as leaves, for a host that
    /// builds them from its own netlist.
    ///
    /// `None` by default: an instance of a module no source declares is
    /// refused as undefined. A SPICE host names its deck's `.subckt`s and
    /// model cards here; an instance of an undeclared module that names one,
    /// or Verilog-AMS LRM 2.4 Annex E's `resistor`, `capacitor` or
    /// `inductor`, then compiles as an external leaf, which the canonical IR
    /// lists with the nets it connects (`HirModel::external_leaves`) for the
    /// host to build.
    pub external_cells: Option<Vec<ExternalCell>>,
    /// Which value of each `min : typ : max` expression the parser keeps
    /// (IEEE 1364-2005 section 5.3), and so which delays and parameter
    /// values the design elaborates with. RSpice's `.options
    /// hdl_delay_select` and `--hdl-delay-select` name it.
    pub delay_select: canonical_ir::digital::DigitalDelaySelect,
    /// Compile each contribution statement as an equation of its own.
    ///
    /// Off by default: the current contributions to one branch under one
    /// instance-static activation compile to one equation, their sum, so a
    /// branch written in both arms of an `if` stamps each Jacobian entry once
    /// and integrates one charge. The built-in generator sets it, so the
    /// generated models keep the equations they were generated with.
    pub equation_per_statement: bool,
    /// Use the compact-model convention that a mode switch routes terminal
    /// charges across a step. Ordinary Verilog-A keeps the history of the
    /// written `ddt(q)` even when a switched coefficient multiplies its result.
    /// A module can also opt in with `(* rspice_terminal_charges *)`.
    pub terminal_charges: bool,
    /// Accept Icarus extensions for procedural variable overrides, unknown
    /// constant selectors, binary NAND/NOR and out-of-range continuous
    /// array targets. Also diagnose Icarus's possible nested comments.
    /// Verilog-AMS compilation keeps the IEEE 1364 §9.3 restrictions by default.
    pub icarus_extensions: bool,
    /// Widen untyped parameter sums, differences and products in the
    /// Icarus default dialect. Strict expression widths leave this off.
    pub icarus_parameter_widths: bool,
    /// Accept plain single-driver `wire real` in Icarus's extended
    /// SystemVerilog dialect. Independent of expression width rules.
    pub icarus_real_wire: bool,
    /// Maximum same-module ancestors allowed in digital hierarchy. An
    /// explicit limit never relaxes the ordinary cycle and resource checks.
    pub recursive_module_limit: Option<u32>,
    /// Fallback for modules without a timescale directive or time declaration.
    pub default_time_scale: Option<time_scale::ModuleTimeScale>,
}

impl CompilerOptions {
    /// Match the CLI and the engine when compiling a new external source.
    /// Use an explicit `limexp` mode when replaying a versioned model.
    pub fn for_external_source() -> Self {
        Self {
            limexp: LimexpMode::EXTERNAL_DEFAULT,
            ..Self::default()
        }
    }
}

/// Read every plain `wreal` declaration as the resolution `resolution`
/// names: the net declarations and the port declarations that carry a net
/// type. Nothing changes for [`canonical_ir::digital::DigitalRealResolution::Single`].
fn apply_wreal_resolution(
    source: &mut ast::SourceFile,
    resolution: canonical_ir::digital::DigitalRealResolution,
) {
    use canonical_ir::digital::DigitalRealResolution;
    let resolution = match resolution {
        DigitalRealResolution::Single => return,
        // `.options wreal_resolution` names one of the four Verilog-AMS
        // spellings, and no option names a nettype's resolution function.
        DigitalRealResolution::Function(_) | DigitalRealResolution::FourState => return,
        DigitalRealResolution::Sum => ast::WrealResolution::Sum,
        DigitalRealResolution::Average => ast::WrealResolution::Average,
        DigitalRealResolution::Minimum => ast::WrealResolution::Minimum,
        DigitalRealResolution::Maximum => ast::WrealResolution::Maximum,
    };
    for item in &mut source.items {
        let (ast::Item::Module(module) | ast::Item::ConnectModule(module)) = item else {
            continue;
        };
        for net in &mut module.digital_nets {
            if net.kind == ast::DigitalNetKind::Wreal(ast::WrealResolution::Single) {
                net.kind = ast::DigitalNetKind::Wreal(resolution);
            }
        }
        for port in &mut module.port_declarations {
            if port.net_type == Some(ast::PortNetType::Wreal(ast::WrealResolution::Single)) {
                port.net_type = Some(ast::PortNetType::Wreal(resolution));
            }
        }
    }
}

fn compiler_phase_trace_enabled() -> bool {
    std::env::var_os("RSPICE_VERILOGA_PHASE_TRACE").is_some()
        || std::env::var_os("RSPICE_VERILOGA_CANONICAL_IR_PHASE_TRACE").is_some()
}

fn trace_compiler_phase(
    enabled: bool,
    target: &str,
    phase: &str,
    elapsed: Option<std::time::Duration>,
    detail: Option<String>,
) {
    if !enabled {
        return;
    }
    match (elapsed, detail) {
        (Some(elapsed), Some(detail)) => {
            eprintln!("{target}: finished {phase} in {elapsed:.2?} ({detail})");
        }
        (Some(elapsed), None) => {
            eprintln!("{target}: finished {phase} in {elapsed:.2?}");
        }
        (None, Some(detail)) => {
            eprintln!("{target}: starting {phase} ({detail})");
        }
        (None, None) => {
            eprintln!("{target}: starting {phase}");
        }
    }
    use std::io::Write as _;
    let _ = std::io::stderr().flush();
}

fn trace_canonical_ir_phase(
    enabled: bool,
    module_name: &str,
    phase: &str,
    elapsed: Option<std::time::Duration>,
) {
    let target = format!("canonical IR {module_name}");
    trace_compiler_phase(enabled, &target, phase, elapsed, None);
}

impl VerilogACompiler {
    /// Create a new compiler with the given options
    pub fn new(options: CompilerOptions) -> Self {
        Self { options }
    }

    #[doc(hidden)]
    pub fn prepare_testbench(&self, source: &str) -> CompileResult<TestbenchUnit<'_>> {
        self.prepare_testbench_with_provider(source, false, None)
    }

    /// Standalone digital testbench using IEEE 1364-2005 reserved words.
    pub fn prepare_verilog_testbench(&self, source: &str) -> CompileResult<TestbenchUnit<'_>> {
        self.prepare_testbench_with_provider(source, true, None)
    }

    /// Preprocess an ordered digital unit with the host's source controls.
    pub fn prepare_testbench_with_provider(
        &self,
        source: &str,
        verilog: bool,
        provider: Option<&dyn preprocessor::SourceProvider>,
    ) -> CompileResult<TestbenchUnit<'_>> {
        let provider = provider.unwrap_or(&preprocessor::FileSystemSourceProvider);
        let mut preprocessor = self.configured_preprocessor();
        let expanded = if verilog {
            preprocessor.preprocess_verilog_testbench(source, provider)
        } else {
            preprocessor.preprocess_mapped_with_provider(source, provider)
        };
        expanded
            .map(|expanded| TestbenchUnit {
                compiler: self,
                expanded,
            })
            .map_err(CompileError::preprocess)
    }

    /// Prepare an ordered testbench without rereading its already loaded
    /// roots. Each name selects its own keyword region. Macros and timing
    /// directives survive file boundaries within this compilation unit.
    pub fn prepare_testbench_roots(
        &self,
        sources: &[(std::path::PathBuf, String)],
        language: ast::SourceLanguage,
        provider: Option<&dyn preprocessor::SourceProvider>,
    ) -> CompileResult<TestbenchUnit<'_>> {
        let expanded = self
            .configured_preprocessor()
            .preprocess_testbench_roots(
                sources,
                language,
                provider.unwrap_or(&preprocessor::FileSystemSourceProvider),
            )
            .map_err(CompileError::preprocess)?;
        Ok(TestbenchUnit {
            compiler: self,
            expanded,
        })
    }

    /// Build a preprocessor configured from the compiler options.
    fn configured_preprocessor(&self) -> Preprocessor {
        let mut pp = Preprocessor::new();
        pp.icarus_extensions = self.options.icarus_extensions;
        pp.set_string_overrides(&self.options.string_overrides);

        for inc_path in &self.options.include_paths {
            pp.add_include_path(inc_path);
        }

        for name in &self.options.undefines {
            pp.undefine(name);
        }

        for (name, value) in &self.options.defines {
            let def = preprocessor::MacroDef::simple(value.as_deref().unwrap_or(""));
            pp.define(name, def);
        }

        pp
    }

    /// Build the deterministic preprocessor used by source-only APIs.
    ///
    /// Project callers resolve their own virtual include graph before calling
    /// [`Self::compile_runtime`]. Standard built-in VAMS headers remain
    /// available, while configured disk include paths are intentionally not
    /// consulted.
    fn configured_in_memory_preprocessor(&self) -> Preprocessor {
        let mut pp = Preprocessor::new();
        pp.icarus_extensions = self.options.icarus_extensions;
        pp.set_string_overrides(&self.options.string_overrides);

        for name in &self.options.undefines {
            pp.undefine(name);
        }

        for (name, value) in &self.options.defines {
            let def = preprocessor::MacroDef::simple(value.as_deref().unwrap_or(""));
            pp.define(name, def);
        }

        pp
    }

    /// Return the portable logical identity stored in file-backed canonical
    /// artifacts.
    ///
    /// Physical paths remain available through the file API's dependency list
    /// and are still used while compiling for diagnostics. Artifact identity,
    /// however, must not depend on the checkout or temporary directory that
    /// contains a model. The first configured include root containing the root
    /// source file defines its logical package root. Standalone files fall back
    /// to their file name because no caller-supplied package root exists.
    fn logical_file_source_package(&self, canonical_source_path: &std::path::Path) -> String {
        for include_root in &self.options.include_paths {
            let canonical_include_root = include_root
                .canonicalize()
                .unwrap_or_else(|_| include_root.to_path_buf());
            if let Ok(relative_path) = canonical_source_path.strip_prefix(canonical_include_root)
                && !relative_path.as_os_str().is_empty()
            {
                return relative_path.to_string_lossy().replace('\\', "/");
            }
        }

        canonical_source_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "<file>".to_string())
    }

    /// Compile Verilog-A source code to a device model
    ///
    /// The source is preprocessed first, so `include/`define/`ifdef work
    /// identically whether compiling from a string or from a file. The
    /// source must contain exactly one module; multi-module sources
    /// require [`Self::compile_module`].
    ///
    /// # The model's state slots are numbered per emission
    ///
    /// Normally this entry produces the bytecode model alone, with no canonical
    /// artifact — and the canonical HIR is what defines the per-*site* state
    /// numbering the runtimes address records by, so there is nothing here to
    /// renumber against. The model that comes back therefore keeps the
    /// generator's per-*emission* numbering, in which one source operator can
    /// own several records. It runs correctly, but its slot indices are not
    /// the ones a checkpoint written by the engine uses, and it is not
    /// interchangeable with a model from [`Self::compile_runtime`] or
    /// [`Self::compile_file_runtime_with_metadata_and_control`]. Use one of those for
    /// anything a simulation will resume, cache, or check point. A module
    /// opting into terminal charge routing also needs the canonical graph
    /// to plan its histories and therefore uses per-site numbering here.
    pub fn compile(&self, source: &str) -> CompileResult<CompiledModel> {
        self.compile_module(source, None)
    }

    /// Compile one module of a (possibly multi-module) Verilog-A source
    ///
    /// Foundry releases ship several modules per file; `module_name`
    /// selects which one to compile. With `None` the source must contain
    /// exactly one module - anything else is an error listing the
    /// declared module names.
    pub fn compile_module(
        &self,
        source: &str,
        module_name: Option<&str>,
    ) -> CompileResult<CompiledModel> {
        self.compile_module_measured(source, module_name)
            .map(|compiled| compiled.output)
    }

    /// Compile one module and retain structured phase measurements.
    pub fn compile_module_measured(
        &self,
        source: &str,
        module_name: Option<&str>,
    ) -> CompileResult<Measured<CompiledModel>> {
        self.compile_module_measured_with_control(source, module_name, &NoPipelineControl)
    }

    /// Cancellable, progress-observable form of [`Self::compile_module_measured`].
    pub fn compile_module_measured_with_control(
        &self,
        source: &str,
        module_name: Option<&str>,
        control: &dyn PipelineControl,
    ) -> CompileResult<Measured<CompiledModel>> {
        let mut measurements = metrics::MetricsRecorder::with_control(source.len(), control);
        let mut pp = self.configured_preprocessor();
        measurements.checkpoint(PipelinePhase::Preprocess)?;
        let phase_started = web_time::Instant::now();
        let preprocessed = pp
            .preprocess_source_mapped(source)
            .map_err(CompileError::preprocess)?;
        measurements.record(PipelinePhase::Preprocess, phase_started.elapsed());
        measurements.metrics_mut().preprocessed_bytes =
            metrics::usize_to_u64(preprocessed.source.len());
        let compiled =
            self.compile_preprocessed_measured(&preprocessed, module_name, &mut measurements)?;
        Ok(Measured {
            output: compiled.model,
            metrics: measurements.finish(),
        })
    }

    /// Compile source text once for every simulator runtime surface.
    ///
    /// Preprocessing, lexing, parsing, and semantic analysis each run once.
    /// The compiled bytecode model and canonical IR are then emitted from the
    /// same analyzed module, cross-validated, and qualified against the
    /// available runtime backends. No source or generated artifact is written
    /// to the file system.
    pub fn compile_runtime(
        &self,
        source: &str,
        module_name: Option<&str>,
    ) -> CompileResult<RuntimeCompileReport> {
        self.compile_runtime_with_qualifications(
            source,
            module_name,
            RuntimeQualificationOptions::NONE,
        )
    }

    /// Compile source text and explicitly request optional, expensive backend
    /// qualification products.
    ///
    /// Ordinary runtime/editor compilation should use [`Self::compile_runtime`].
    /// Generated Rust and native qualification are intended for offline
    /// validation and are never produced unless selected here.
    pub fn compile_runtime_with_qualifications(
        &self,
        source: &str,
        module_name: Option<&str>,
        qualifications: RuntimeQualificationOptions,
    ) -> CompileResult<RuntimeCompileReport> {
        self.compile_runtime_with_qualifications_and_control(
            source,
            module_name,
            qualifications,
            &NoPipelineControl,
        )
    }

    /// Cancellable, progress-observable runtime compilation.
    pub fn compile_runtime_with_qualifications_and_control(
        &self,
        source: &str,
        module_name: Option<&str>,
        qualifications: RuntimeQualificationOptions,
        control: &dyn PipelineControl,
    ) -> CompileResult<RuntimeCompileReport> {
        let mut measurements = metrics::MetricsRecorder::with_control(source.len(), control);
        let mut pp = self.configured_in_memory_preprocessor();
        measurements.checkpoint(PipelinePhase::Preprocess)?;
        let phase_started = web_time::Instant::now();
        let preprocessed = pp
            .preprocess_source_mapped(source)
            .map_err(CompileError::preprocess)?;
        measurements.record(PipelinePhase::Preprocess, phase_started.elapsed());
        measurements.metrics_mut().preprocessed_bytes =
            metrics::usize_to_u64(preprocessed.source.len());
        // The processes, system calls and analog tasks of the text, and of
        // every file it includes, report the file and line they were written
        // on, as a prepared compile's do, not a line of the expanded text.
        let source_map = prepared_diagnostics::PreparedSourceMap::new(&preprocessed, |path| {
            if path == std::path::Path::new("<input>") {
                return Some(source);
            }
            pp.dependency_documents()
                .iter()
                .find(|document| document.logical_path == path)
                .map(|document| document.source.as_str())
        });
        self.compile_runtime_preprocessed_measured(
            "<input>",
            &preprocessed,
            module_name,
            qualifications,
            &mut measurements,
            Some(&source_map),
        )
    }

    /// Compile one explicitly selected module from a sealed virtual source
    /// bundle without consulting the file system.
    ///
    /// The result retains the exact active dependency closure, portable
    /// BLAKE3 identities for the source/compiler/runtime contracts, and the
    /// compiler-derived ABI evidence exposed by [`RuntimeCompileReport`].
    pub fn compile_virtual_runtime(
        &self,
        bundle: &VirtualSourceBundle,
        module_name: &str,
        limits: VirtualCompileLimits,
    ) -> CompileResult<VirtualRuntimeCompilation> {
        self.compile_virtual_runtime_with_qualifications(
            bundle,
            module_name,
            limits,
            RuntimeQualificationOptions::NONE,
        )
    }

    /// Compile a sealed virtual source bundle with explicit optional backend
    /// qualifications.
    pub fn compile_virtual_runtime_with_qualifications(
        &self,
        bundle: &VirtualSourceBundle,
        module_name: &str,
        limits: VirtualCompileLimits,
        qualifications: RuntimeQualificationOptions,
    ) -> CompileResult<VirtualRuntimeCompilation> {
        self.compile_virtual_runtime_diagnosed_with_qualifications(
            bundle,
            module_name,
            limits,
            qualifications,
        )
        .map_err(|failure| failure.error)
    }

    /// Compile a sealed virtual source bundle with explicit optional backend
    /// qualifications, retaining source-authentic diagnostics when
    /// preprocessing or a later compiler phase fails.
    pub fn compile_virtual_runtime_diagnosed_with_qualifications(
        &self,
        bundle: &VirtualSourceBundle,
        module_name: &str,
        limits: VirtualCompileLimits,
        qualifications: RuntimeQualificationOptions,
    ) -> Result<VirtualRuntimeCompilation, VirtualRuntimeCompileFailure> {
        virtual_source::validate_compile_request(bundle, module_name, limits)
            .map_err(CompileError::from)
            .map_err(VirtualRuntimeCompileFailure::unmapped)?;
        self.prepare_virtual_runtime_source(bundle, limits)?
            .compile_runtime_with_qualifications_and_control(
                module_name,
                qualifications,
                &NoPipelineControl,
            )
    }
    fn compile_runtime_preprocessed_measured(
        &self,
        source_package: &str,
        preprocessed: &preprocessor::PreprocessedSource,
        module_name: Option<&str>,
        qualifications: RuntimeQualificationOptions,
        measurements: &mut metrics::MetricsRecorder,
        source_map: Option<&prepared_diagnostics::PreparedSourceMap>,
    ) -> CompileResult<RuntimeCompileReport> {
        self.compile_runtime_specialized_measured(
            source_package,
            &preprocessed.source,
            preprocessed,
            module_name,
            &[],
            qualifications,
            measurements,
            source_map,
        )
    }

    pub fn compile_connect_runtime_with_configuration(
        &self,
        source_package: &str,
        preprocessed: &str,
        module: &str,
        parameters: &[(&str, f64)],
        configuration: &ConnectionConfiguration,
        control: &dyn PipelineControl,
    ) -> CompileResult<RuntimeCompileReport> {
        let parameters: Vec<_> = parameters
            .iter()
            .map(|&(name, value)| (name, ScalarParameterValue::Real(value)))
            .collect();
        self.compile_connect_runtime_with_typed_parameters(
            source_package,
            preprocessed,
            module,
            &parameters,
            configuration,
            control,
        )
    }

    /// Specialize an inserted body with the same closed HDL values as an
    /// ordinary instance. In particular, keep the width of untyped parameters.
    pub fn compile_connect_runtime_with_typed_parameters(
        &self,
        source_package: &str,
        preprocessed: &str,
        module: &str,
        parameters: &[(&str, ScalarParameterValue)],
        configuration: &ConnectionConfiguration,
        control: &dyn PipelineControl,
    ) -> CompileResult<RuntimeCompileReport> {
        let mut measurements = metrics::MetricsRecorder::with_control(preprocessed.len(), control);
        let analyzed = self.analyze_preprocessed_with_parameters(
            source_package,
            preprocessed,
            Some(module),
            parameters,
            None,
            &mut measurements,
        )?;
        let analyzed = configuration.apply(preprocessed, &analyzed, &mut measurements)?;
        if !analyzed
            .source
            .items
            .iter()
            .any(|item| matches!(item, ast::Item::ConnectModule(body) if body.name == module))
        {
            return Err(CompileError::ModuleSelection(format!(
                "'{module}' does not name a connect module"
            )));
        }
        self.compile_runtime_analyzed_measured(
            source_package,
            preprocessed,
            &runtime_report::ExpandedLines(preprocessed),
            &analyzed,
            Some(module),
            RuntimeQualificationOptions::default(),
            &mut measurements,
            None,
            None,
        )
    }

    /// Specialize scalar parameters without routing integral values through
    /// binary64. The declaration determines assignment conversion; implicit
    /// parameters retain the supplied value's type, width and signedness.
    pub fn specialize_mixed_runtime_typed(
        &self,
        artifact: &canonical_ir::CanonicalIrArtifact,
        parameters: &[(&str, ScalarParameterValue)],
        control: &dyn PipelineControl,
    ) -> CompileResult<RuntimeCompileReport> {
        artifact.validate().map_err(Self::canonical_ir_error)?;
        let source = artifact
            .parameter_source
            .as_deref()
            .or_else(|| artifact.connections.source())
            .ok_or_else(|| {
                CompileError::ModuleSelection(
                    "mixed artifact has no parameter elaboration source; recompile it with the current compiler"
                        .into(),
                )
            })?;
        let mut measurements = metrics::MetricsRecorder::with_control(source.len(), control);
        let mut effective = artifact.source_specialization.clone();
        let mut assigned = std::collections::HashSet::new();
        for (name, value) in parameters {
            let canonical = artifact
                .hir
                .parameters
                .iter()
                .find(|parameter| {
                    parameter.name == *name || parameter.aliases.iter().any(|alias| alias == *name)
                })
                .map(|parameter| parameter.name.as_str())
                .or_else(|| {
                    artifact
                        .digital
                        .elaboration_parameters
                        .iter()
                        .find(|parameter| {
                            parameter.name == *name
                                || parameter.aliases.iter().any(|alias| alias == *name)
                        })
                        .map(|parameter| parameter.name.as_str())
                })
                .unwrap_or(name);
            if !assigned.insert(canonical) {
                return Err(CompileError::ModuleSelection(format!(
                    "parameter override `{name}` must be unique, including aliases"
                )));
            }
            effective.retain(|(previous, _)| previous != canonical);
            effective.push((canonical.into(), value.clone()));
        }
        let parameters: Vec<_> = effective
            .iter()
            .map(|(name, value)| (name.as_str(), value.clone()))
            .collect();
        let mut analyzed = self.analyze_preprocessed_with_parameters(
            &artifact.metadata.source_package,
            source,
            Some(&artifact.hir.module_name),
            &parameters,
            Some(&artifact.metadata),
            &mut measurements,
        )?;
        if let Some(configuration) = artifact.connections.configuration() {
            analyzed = configuration.apply(source, &analyzed, &mut measurements)?;
        }
        // The source is the artifact's retained expanded text, so a process,
        // a system call or an analog read of a discrete value is placed where
        // the artifact placed it, in the file and on the line it was written,
        // as a replay places it.
        self.compile_runtime_analyzed_measured(
            &artifact.metadata.source_package,
            source,
            &runtime_report::ExpandedLines(source),
            &analyzed,
            Some(&artifact.hir.module_name),
            RuntimeQualificationOptions::default(),
            &mut measurements,
            None,
            Some(
                &canonical_ir::digital::DigitalSourceOrigins::of(&artifact.digital)
                    .with_reads(&artifact.hir.discrete_reads),
            ),
        )
    }

    fn compile_runtime_specialized_measured(
        &self,
        source_package: &str,
        preprocessed: &str,
        lines: &dyn runtime_report::SiteLines,
        module_name: Option<&str>,
        parameters: &[(&str, ScalarParameterValue)],
        qualifications: RuntimeQualificationOptions,
        measurements: &mut metrics::MetricsRecorder,
        source_map: Option<&prepared_diagnostics::PreparedSourceMap>,
    ) -> CompileResult<RuntimeCompileReport> {
        let analyzed = self.analyze_preprocessed_with_parameters(
            source_package,
            preprocessed,
            module_name,
            parameters,
            None,
            measurements,
        )?;
        self.compile_runtime_analyzed_measured(
            source_package,
            preprocessed,
            lines,
            &analyzed,
            module_name,
            qualifications,
            measurements,
            source_map,
            None,
        )
    }

    fn compile_runtime_analyzed_measured(
        &self,
        source_package: &str,
        preprocessed: &str,
        lines: &dyn runtime_report::SiteLines,
        analyzed: &semantic::AnalyzedFile,
        module_name: Option<&str>,
        qualifications: RuntimeQualificationOptions,
        measurements: &mut metrics::MetricsRecorder,
        source_map: Option<&prepared_diagnostics::PreparedSourceMap>,
        replay_origins: Option<&canonical_ir::digital::DigitalSourceOrigins>,
    ) -> CompileResult<RuntimeCompileReport> {
        compile_stack::run(preprocessed, || {
            self.compile_runtime_analyzed_measured_inline(
                source_package,
                preprocessed,
                lines,
                analyzed,
                module_name,
                qualifications,
                measurements,
                source_map,
                replay_origins,
            )
        })
    }

    /// `source_map` places the processes, system calls and analog tasks of a
    /// compile whose `preprocessed` text was expanded from the files it maps,
    /// in those files. `replay_origins` places the processes and system calls
    /// of a compile whose `preprocessed` text is an artifact's retained text;
    /// see [`canonical_ir::digital::DigitalSourceOrigins`].
    fn compile_runtime_analyzed_measured_inline(
        &self,
        source_package: &str,
        preprocessed: &str,
        lines: &dyn runtime_report::SiteLines,
        analyzed: &semantic::AnalyzedFile,
        module_name: Option<&str>,
        qualifications: RuntimeQualificationOptions,
        measurements: &mut metrics::MetricsRecorder,
        source_map: Option<&prepared_diagnostics::PreparedSourceMap>,
        replay_origins: Option<&canonical_ir::digital::DigitalSourceOrigins>,
    ) -> CompileResult<RuntimeCompileReport> {
        measurements.checkpoint(PipelinePhase::BytecodeGeneration)?;
        let executable = self.select_executable_module(&analyzed, module_name)?;
        let source_digest = canonical_ir::StableDigest::from_text(&preprocessed).as_hex();
        measurements.checkpoint(PipelinePhase::BytecodeGeneration)?;
        let phase_started = web_time::Instant::now();
        let generator = CodeGenerator::new();
        let model = if self.options.enable_ams {
            generator.generate_mixed_analog_half_with_source_digest(
                &executable,
                source_digest,
                measurements.control(),
            )?
        } else {
            generator.generate_analyzed_module_with_source_digest(
                &executable,
                source_digest,
                measurements.control(),
            )?
        };
        measurements.record(PipelinePhase::BytecodeGeneration, phase_started.elapsed());
        let canonical_ir = self.build_canonical_ir_artifact_from_module(
            source_package,
            preprocessed,
            &analyzed,
            &executable,
            measurements,
            source_map,
            replay_origins,
        )?;
        let mut model = model;
        model.limexp = analyzed.limexp;
        Self::finish_runtime_model(
            &mut model,
            &executable,
            &canonical_ir,
            source_package,
            preprocessed,
            source_map,
            measurements,
        )?;
        measurements.checkpoint(PipelinePhase::RuntimeQualification)?;
        let phase_started = web_time::Instant::now();
        let mut report = RuntimeCompileReport::from_artifacts(model, canonical_ir, qualifications);
        report.specialist = specialist::analyze(
            &analyzed,
            report.abi.module_name.as_str(),
            preprocessed,
            source_map,
            &report.targets,
            qualifications,
        );
        report.diagnostics = analyzed
            .warnings
            .iter()
            .chain(&executable.elaboration_warnings)
            .flat_map(|warning| {
                let library = analyzed
                    .connection_configuration
                    .as_deref()
                    .filter(|_| warning.span.source.raw() == 1)
                    .map(|configuration| configuration.library().preprocessed_source());
                let source = library.unwrap_or(preprocessed);
                let library_lines = library.map(runtime_report::ExpandedLines);
                let lines = library_lines
                    .as_ref()
                    .map_or(lines, |library| library as &dyn runtime_report::SiteLines);
                runtime_report::semantic_warning_diagnostics(
                    source,
                    std::slice::from_ref(warning),
                    lines,
                )
            })
            .collect();
        measurements.record(PipelinePhase::RuntimeQualification, phase_started.elapsed());
        report.enforce_fallback_policy(qualifications)?;
        measurements.checkpoint(PipelinePhase::IntegrityValidation)?;
        let phase_started = web_time::Instant::now();
        report.validate_integrity().map_err(|error| {
            CompileError::CodeGen(error::CodeGenError::new(error::CodeGenErrorKind::Internal(
                format!("runtime artifact integrity validation failed: {error}"),
            )))
        })?;
        measurements.record(PipelinePhase::IntegrityValidation, phase_started.elapsed());
        report.metrics = measurements.metrics().clone();
        Ok(report)
    }

    fn derivative_slot(
        canonical_ir: &canonical_ir::CanonicalIrArtifact,
        layout: &canonical_ir::CanonicalStateLayout,
        operator: canonical_ir::ExprId,
    ) -> Option<u32> {
        let executed = canonical_ir
            .hir
            .executed_correspondence
            .executed(operator)?;
        let site = layout.site(executed)?;
        (site.kind == canonical_ir::state::CanonicalStateOperator::Ddt).then_some(site.slot)
    }

    /// The `ddt` records harmonic balance carries as unknowns of their own,
    /// by the slot the renumbered state layout gives the executed site each
    /// body-copy operator names.
    fn derivative_slots(
        canonical_ir: &canonical_ir::CanonicalIrArtifact,
        layout: &canonical_ir::CanonicalStateLayout,
        operators: Vec<canonical_ir::ExprId>,
    ) -> Option<Vec<u32>> {
        operators
            .into_iter()
            .map(|operator| Self::derivative_slot(canonical_ir, layout, operator))
            .collect()
    }

    /// Where the module takes rates to and from, read from its lowered body
    /// `cfg`; `None` where a `ddt` has no record.
    fn rate_flow(
        model: &CompiledModel,
        canonical_ir: &canonical_ir::CanonicalIrArtifact,
        layout: &canonical_ir::CanonicalStateLayout,
        cfg: &canonical_ir::CfgModel,
    ) -> Option<codegen::RateFlow> {
        let potentials: Vec<usize> = (model.stamp_programs.iter().enumerate())
            .filter(|(_, program)| {
                program
                    .branch_ordinal
                    .is_some_and(|ordinal| !model.branch_sources[ordinal].indirect)
            })
            .map(|(index, _)| index)
            .collect();
        let stamp_index = |node| {
            let node = usize::from(node);
            node.checked_sub(model.num_terminals).map_or(
                codegen::StampIndex::Terminal(node),
                codegen::StampIndex::Internal,
            )
        };
        let formed = |found: canonical_ir::charge::FormedFrom| {
            Some(codegen::FormedFrom {
                nodes: found.nodes.into_iter().map(stamp_index).collect(),
                rates: Self::derivative_slots(canonical_ir, layout, found.rates)?,
            })
        };
        let (operands, voltages) = canonical_ir::charge::rate_flow(cfg, &potentials);
        Some(codegen::RateFlow {
            operands: (operands.into_iter())
                .map(|(operator, found)| {
                    let slot = Self::derivative_slot(canonical_ir, layout, operator)?;
                    Some((slot, formed(found)?))
                })
                .collect::<Option<_>>()?,
            voltages: (voltages.into_iter())
                .map(|(program, found)| Some((program, formed(found)?)))
                .collect::<Option<_>>()?,
        })
    }

    /// The analog operators with state the module's noise depends on, by the
    /// record each owns, read from the lowered body `cfg`. Where the body did
    /// not lower, or names an operator with no record, every operator of the
    /// module counts, in every way. With them, whether the noise can move while
    /// the bias stands still.
    fn noise_operators(
        model: &CompiledModel,
        canonical_ir: &canonical_ir::CanonicalIrArtifact,
        layout: &canonical_ir::CanonicalStateLayout,
        cfg: Option<&canonical_ir::CfgModel>,
    ) -> (Vec<codegen::NoiseOperatorSite>, bool) {
        use canonical_ir::state::CanonicalStateOperator as Operator;
        if model.noise_sources.is_empty() {
            return (Vec::new(), false);
        }
        let hir = &canonical_ir.hir;
        let read = || {
            let operators = canonical_ir::noise_operators::NoiseOperators::of(cfg?);
            let mut sites = std::collections::BTreeMap::new();
            for (family, mark) in [
                (&operators.power, 0),
                (&operators.gain, 1),
                (&operators.routing, 2),
            ] {
                for (&operator, kind) in family {
                    let site = layout.site(hir.executed_correspondence.executed(operator)?)?;
                    let marks = (site.kind == *kind)
                        .then(|| sites.entry((kind.index(), site.slot)).or_insert([false; 4]))?;
                    marks[mark] = true;
                    marks[3] = operators.equations.contains_key(&operator);
                }
            }
            Some((sites, operators.moves))
        };
        let (sites, moves) = read().unwrap_or_else(|| {
            let sites = layout
                .sites()
                .iter()
                .filter(|site| !matches!(site.kind, Operator::Limit | Operator::TableLookup))
                .map(|site| ((site.kind.index(), site.slot), [true; 4]))
                .collect();
            (sites, true)
        });
        let sites = sites
            .into_iter()
            .map(|((operator, slot), [power, gain, routing, equations])| {
                codegen::NoiseOperatorSite {
                    operator: Operator::ALL[operator].name().into(),
                    slot,
                    power,
                    gain,
                    routing,
                    equations,
                }
            })
            .collect();
        (sites, moves)
    }

    /// Finish the runtime model identically for file, source and backend
    /// compilation. Keep one observed graph and one layout for every analysis
    /// after renumbering, including the per-operator rate lookups.
    fn finish_runtime_model(
        model: &mut CompiledModel,
        executable: &semantic::AnalyzedModule,
        canonical_ir: &canonical_ir::CanonicalIrArtifact,
        source_package: &str,
        source: &str,
        source_map: Option<&prepared_diagnostics::PreparedSourceMap>,
        measurements: &mut metrics::MetricsRecorder,
    ) -> CompileResult<()> {
        measurements.checkpoint(PipelinePhase::StateRenumbering)?;
        let started = web_time::Instant::now();
        Self::renumber_state_slots(model, canonical_ir, measurements.control())?;
        measurements.record(PipelinePhase::StateRenumbering, started.elapsed());

        Self::plan_charges(model, canonical_ir, measurements, |model, layout| {
            Self::locate_analog_tasks(
                model,
                executable,
                canonical_ir,
                layout,
                source_package,
                source,
                source_map,
            )
        })
    }

    /// The contributions that integrate their own charges (see
    /// [`row_charge`]), compiled into the model's programs, and the `ddt`
    /// records harmonic balance carries. A model whose contributions
    /// integrate reads a coefficient that routes a charge by operating mode
    /// as the generated route does; any other keeps each site's own history,
    /// and harmonic balance carries such a site.
    ///
    /// Publish the layout to the location pass while it is still available.
    /// A bytecode replay already has locations.
    fn plan_charges(
        model: &mut CompiledModel,
        canonical_ir: &canonical_ir::CanonicalIrArtifact,
        measurements: &mut metrics::MetricsRecorder,
        locate: impl FnOnce(&mut CompiledModel, &canonical_ir::CanonicalStateLayout),
    ) -> CompileResult<()> {
        use canonical_ir::charge::{MergeReading, lowered_periodic_derivative_operators};
        measurements.checkpoint(PipelinePhase::ObservedCfgLowering)?;
        let started = web_time::Instant::now();
        let cfg = canonical_ir::CfgModel::from_hir_with_observations(
            &canonical_ir.hir,
            &canonical_ir.mir,
        )
        .ok();
        measurements.record(PipelinePhase::ObservedCfgLowering, started.elapsed());

        measurements.checkpoint(PipelinePhase::RowChargePlanning)?;
        let started = web_time::Instant::now();
        let layout = canonical_ir::CanonicalStateLayout::from_hir(&canonical_ir.hir);
        let carried = |reading| {
            let cfg = cfg.as_ref()?;
            lowered_periodic_derivative_operators(canonical_ir, cfg, reading).ok()
        };
        (model.noise_operators, model.noise_moves_at_fixed_bias) =
            Self::noise_operators(model, canonical_ir, &layout, cfg.as_ref());
        // A switch between constant gains is still a time-varying gain.
        // Only a compact model can opt into moving it under the derivative.
        let routing = canonical_ir
            .metadata
            .terminal_charges()
            .then(|| carried(MergeReading::Routing))
            .flatten();
        model.row_charges = None;
        let candidate = routing.as_ref().and_then(|carried| {
            // A tolerance constrains the individual ddt output. Its charge
            // history must survive even if two signed row terms cancel.
            if model
                .integration_tolerances
                .iter()
                .any(|site| site.operator == canonical_ir::CanonicalStateOperator::Ddt)
            {
                return None;
            }
            row_charge::RowChargePlan::from_observed_graph(
                model,
                canonical_ir,
                cfg.as_ref()?,
                &layout,
                carried,
            )
        });
        measurements.record(PipelinePhase::RowChargePlanning, started.elapsed());

        // A compiled backend preflights the rewritten model here. Keep that
        // cost separate from computing the candidate, including on refusal.
        measurements.checkpoint(PipelinePhase::RowChargeIntegration)?;
        let started = web_time::Instant::now();
        if let Some((plan, code)) = candidate {
            Self::integrate_row_charges(model, canonical_ir, plan, code);
        }
        measurements.record(PipelinePhase::RowChargeIntegration, started.elapsed());

        measurements.checkpoint(PipelinePhase::RuntimeModelFinalization)?;
        let started = web_time::Instant::now();
        // Only a model that integrates its own rows can treat a coefficient
        // routing charge by operating mode as fixed for harmonic balance.
        let carried = if model.row_charges.is_some() {
            routing
        } else {
            carried(MergeReading::Chosen)
        };
        model.periodic_derivative_slots =
            carried.and_then(|carried| Self::derivative_slots(canonical_ir, &layout, carried));
        model.nested_derivatives = cfg.as_ref().and_then(|cfg| {
            canonical_ir::charge::nested_derivatives(cfg)
                .into_iter()
                .map(|(operator, rates)| {
                    let slot = Self::derivative_slot(canonical_ir, &layout, operator)?;
                    let rates = Self::derivative_slots(canonical_ir, &layout, rates)?;
                    Some(codegen::NestedDerivative { slot, rates })
                })
                .collect()
        });
        model.rate_flow = cfg
            .as_ref()
            .and_then(|cfg| Self::rate_flow(model, canonical_ir, &layout, cfg))
            .unwrap_or_default();
        // Consume the observed graph only after all other analyses have read it.
        model.one_step_proof =
            cfg.map(|graph| canonical_ir::OneStepProof::from_observed_graph(canonical_ir, graph));
        locate(model, &layout);
        measurements.record(PipelinePhase::RuntimeModelFinalization, started.elapsed());
        Ok(())
    }

    /// Put `plan`'s row integration into `model`'s programs. A compiled
    /// backend lowers the same rewrite from the canonical CFG, and has no
    /// other route for a model that carries it. Where that lowering refuses
    /// the rewritten model, the model keeps each `ddt` site's own history and
    /// loads, rather than carrying a rewrite no compiled backend can run.
    fn integrate_row_charges(
        model: &mut CompiledModel,
        canonical_ir: &canonical_ir::CanonicalIrArtifact,
        mut plan: row_charge::RowChargePlan,
        code: row_charge::RowIntegrationCode,
    ) {
        let mut rewritten = model.clone();
        plan.integrate_into(&mut rewritten, code);
        rewritten.row_charges = Some(plan);
        #[cfg(any(feature = "native", feature = "wasm-jit"))]
        if jit::cfg_plan_builder::build_model_plan_from_canonical_cfg(&rewritten, canonical_ir)
            .is_err()
        {
            return;
        }
        #[cfg(not(any(feature = "native", feature = "wasm-jit")))]
        let _ = canonical_ir;
        *model = rewritten;
    }

    /// Record the file and line of every analog task call, the way a digital
    /// system call is located: through the prepared source map when there is
    /// one, else by counting the compiled text's lines.
    ///
    /// Contributions are located the same way, with their text, so a run-time
    /// refusal of one can say which line of the model it was, and so is every
    /// analog operator with state, by the record it owns, so an analysis that
    /// cannot carry one can say where it was written.
    fn locate_analog_tasks(
        model: &mut CompiledModel,
        executable: &semantic::AnalyzedModule,
        canonical_ir: &canonical_ir::CanonicalIrArtifact,
        layout: &canonical_ir::CanonicalStateLayout,
        source_package: &str,
        source: &str,
        source_map: Option<&prepared_diagnostics::PreparedSourceMap>,
    ) {
        use smol_str::SmolStr;
        let locate = |span: canonical_ir::SourceSpanRef| -> Option<(SmolStr, u32)> {
            // Only the compiled document's own text is indexed here.
            if span.source_file_id != 0 {
                return None;
            }
            let offset = span.start as usize;
            if let Some(map) = source_map {
                return map
                    .locate(offset)
                    .map(|(path, line)| (crate::source::display_path(path).into(), line as u32));
            }
            let prefix = source.get(..offset)?;
            Some((
                source_package.into(),
                prefix.bytes().filter(|byte| *byte == b'\n').count() as u32 + 1,
            ))
        };
        model.locate_analog_tasks(locate);
        let contributions = executable
            .contributions
            .iter()
            .map(|contribution| {
                let span = canonical_ir::SourceSpanRef::from(contribution.span);
                let Some((file, line)) = locate(span) else {
                    return SmolStr::default();
                };
                let text = source
                    .get(span.start as usize..span.end as usize)
                    .unwrap_or_default()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let text = text.trim_end_matches(';').trim_end().to_string();
                let text = match text.char_indices().nth(120) {
                    Some((cut, _)) => format!("{}...", &text[..cut]),
                    None => text,
                };
                let file = std::path::Path::new(file.as_str())
                    .file_name()
                    .map_or(file.to_string(), |name| name.to_string_lossy().into_owned());
                SmolStr::from(format!("{file}:{line}: {text}"))
            })
            .collect();
        model.locate_contributions(contributions);
        let base_name = |file: SmolStr| -> SmolStr {
            std::path::Path::new(file.as_str())
                .file_name()
                .map_or(file.clone(), |name| name.to_string_lossy().as_ref().into())
        };
        let hir = &canonical_ir.hir;
        let expression = |id: canonical_ir::ExprId| {
            hir.expressions
                .get(id.index() as usize)
                .filter(|expression| expression.id == id)
                .or_else(|| {
                    hir.expressions
                        .iter()
                        .find(|expression| expression.id == id)
                })
        };
        let operators = layout
            .sites()
            .iter()
            .filter_map(|site| {
                let written = expression(site.operator)?;
                let name = match &written.kind {
                    canonical_ir::HirExprKind::SystemFunction { name, .. }
                    | canonical_ir::HirExprKind::Call { name, .. } => name,
                    _ => return None,
                };
                // Keep the actual state family and slot, but report the
                // operator as written before the coupled-state lowering.
                let span = written.span;
                let name = if name == "ddt" {
                    executable
                        .coupled_laplace_sites
                        .get(&(span.source_file_id, span.start, span.end))
                        .unwrap_or(name)
                } else {
                    name
                };
                let location = locate(span).map(|(file, line)| (base_name(file), line));
                Some(codegen::AnalogOperatorOrigin {
                    operator: name
                        .strip_prefix('$')
                        .unwrap_or(name)
                        .to_ascii_lowercase()
                        .into(),
                    family: site.kind.name().into(),
                    slot: site.slot,
                    location,
                })
            })
            .collect();
        model.locate_analog_operators(operators);
    }

    /// Put the compiled model's state slots into the canonical per-site
    /// numbering.
    ///
    /// Both runtime entry points build the bytecode model and the canonical
    /// artifact from one analyzed module, and this is the seam between them:
    /// the generator numbers an analog operator's record once per *emission*,
    /// the runtimes address one record per *site*, and
    /// [`codegen::state_renumbering`] rewrites the first into the second. It
    /// runs here rather than inside the generator because the canonical HIR —
    /// which defines the site numbering — does not exist until this point.
    ///
    /// It runs for every runtime, not only the JIT: the VM and the JIT read the
    /// same `state_values` array through the same programs, so a model
    /// renumbered for one is renumbered for both, and a model renumbered for
    /// neither would have the CFG route and the MIR-lowered assignments
    /// integrating separate histories of the same operator.
    fn renumber_state_slots(
        model: &mut CompiledModel,
        canonical_ir: &canonical_ir::CanonicalIrArtifact,
        control: &dyn PipelineControl,
    ) -> CompileResult<()> {
        codegen::state_renumbering::renumber_state_slots_with_control(
            model,
            &canonical_ir.hir,
            &canonical_ir.mir,
            control,
        )
        .map(drop)
        .map_err(|error| match error {
            codegen::state_renumbering::StateRenumberingError::Cancelled(cancelled) => {
                CompileError::Cancelled(cancelled)
            }
            error => CompileError::CodeGen(error::CodeGenError::new(
                error::CodeGenErrorKind::StateRenumbering(error),
            )),
        })
    }

    /// Compile Verilog-A source code to the canonical HIR/MIR artifact.
    ///
    /// The source is preprocessed first, so `include/`define/`ifdef work
    /// identically to [`Self::compile`]. The source must contain exactly one
    /// module; multi-module sources require
    /// [`Self::compile_canonical_ir_module`].
    pub fn compile_canonical_ir(
        &self,
        source: &str,
    ) -> CompileResult<canonical_ir::CanonicalIrArtifact> {
        self.compile_canonical_ir_module(source, None)
    }

    /// Compile one module of a Verilog-A source to canonical HIR/MIR.
    ///
    /// See [`Self::compile_module`] for module selection rules.
    pub fn compile_canonical_ir_module(
        &self,
        source: &str,
        module_name: Option<&str>,
    ) -> CompileResult<canonical_ir::CanonicalIrArtifact> {
        self.compile_canonical_ir_module_measured(source, module_name)
            .map(|compiled| compiled.output)
    }

    /// Compile one selected module to canonical IR and retain measurements.
    pub fn compile_canonical_ir_module_measured(
        &self,
        source: &str,
        module_name: Option<&str>,
    ) -> CompileResult<Measured<canonical_ir::CanonicalIrArtifact>> {
        self.compile_canonical_ir_module_measured_with_control(
            source,
            module_name,
            &NoPipelineControl,
        )
    }

    /// Cancellable, progress-observable canonical-IR compilation.
    pub fn compile_canonical_ir_module_measured_with_control(
        &self,
        source: &str,
        module_name: Option<&str>,
        control: &dyn PipelineControl,
    ) -> CompileResult<Measured<canonical_ir::CanonicalIrArtifact>> {
        let mut measurements = metrics::MetricsRecorder::with_control(source.len(), control);
        let mut pp = self.configured_preprocessor();
        measurements.checkpoint(PipelinePhase::Preprocess)?;
        let phase_started = web_time::Instant::now();
        let preprocessed = pp
            .preprocess_source(source)
            .map_err(CompileError::preprocess)?;
        measurements.record(PipelinePhase::Preprocess, phase_started.elapsed());
        measurements.metrics_mut().preprocessed_bytes = metrics::usize_to_u64(preprocessed.len());
        let output = self.compile_canonical_ir_preprocessed_with_metadata_measured(
            "<input>",
            "<input>",
            &preprocessed,
            module_name,
            &mut measurements,
        )?;
        Ok(Measured {
            output,
            metrics: measurements.finish(),
        })
    }

    fn compile_preprocessed_measured(
        &self,
        preprocessed: &preprocessor::PreprocessedSource,
        module_name: Option<&str>,
        measurements: &mut metrics::MetricsRecorder,
    ) -> CompileResult<CompiledSource> {
        compile_stack::run(&preprocessed.source, || {
            self.compile_preprocessed_measured_inline(preprocessed, module_name, measurements, None)
        })
    }

    fn compile_preprocessed_measured_inline(
        &self,
        preprocessed: &preprocessor::PreprocessedSource,
        module_name: Option<&str>,
        measurements: &mut metrics::MetricsRecorder,
        backend: Option<&mut ProviderBackendCheck>,
    ) -> CompileResult<CompiledSource> {
        let source = preprocessed.source.as_str();
        let analyzed = self.analyze_preprocessed("<input>", source, module_name, measurements)?;
        let executable = self.select_executable_module(&analyzed, module_name)?;

        // Phase 4 & 5: IR generation and code generation
        let source_digest = canonical_ir::StableDigest::from_text(source).as_hex();
        measurements.checkpoint(PipelinePhase::BytecodeGeneration)?;
        let phase_started = web_time::Instant::now();
        // The branch the runtime entries take: with AMS enabled a module's
        // digital half belongs to the mixed host, and only its analog half is
        // generated here.
        let generator = CodeGenerator::new();
        let model = if self.options.enable_ams {
            generator.generate_mixed_analog_half_with_source_digest(
                &executable,
                source_digest,
                measurements.control(),
            )?
        } else {
            generator.generate_analyzed_module_with_source_digest(
                &executable,
                source_digest,
                measurements.control(),
            )?
        };
        measurements.record(PipelinePhase::BytecodeGeneration, phase_started.elapsed());

        let mut model = model;
        model.limexp = analyzed.limexp;
        if backend.is_some() || analyzed.terminal_charges_for(&executable.name) {
            let (package, source_map) = backend.as_ref().map_or(("<input>", None), |check| {
                (check.package.as_str(), Some(&check.source_map))
            });
            let artifact = self.build_canonical_ir_artifact_from_module(
                package,
                source,
                &analyzed,
                &executable,
                measurements,
                source_map,
                None,
            )?;
            Self::finish_runtime_model(
                &mut model,
                &executable,
                &artifact,
                package,
                source,
                source_map,
                measurements,
            )?;
            if let Some(check) = backend {
                measurements.checkpoint(PipelinePhase::RuntimeQualification)?;
                let started = web_time::Instant::now();
                model = check.construct(model, &artifact, &analyzed, measurements.control())?;
                measurements.record(PipelinePhase::RuntimeQualification, started.elapsed());
            }
        }
        Ok(CompiledSource {
            model,
            parameters: DeclaredParameter::of_module(&executable, source),
            ports: RuntimeAbiFormalPort::of_module(&executable),
            diagnostics: runtime_report::semantic_warning_diagnostics(
                source,
                &analyzed.warnings,
                preprocessed,
            )
            .into_iter()
            .chain(runtime_report::semantic_warning_diagnostics(
                source,
                &executable.elaboration_warnings,
                preprocessed,
            ))
            .collect(),
        })
    }

    fn analyze_preprocessed(
        &self,
        source_package: &str,
        source: &str,
        module_name: Option<&str>,
        measurements: &mut metrics::MetricsRecorder,
    ) -> CompileResult<semantic::AnalyzedFile> {
        self.analyze_preprocessed_with_parameters(
            source_package,
            source,
            module_name,
            &[],
            None,
            measurements,
        )
    }

    fn analyze_preprocessed_with_parameters(
        &self,
        source_package: &str,
        source: &str,
        module_name: Option<&str>,
        parameters: &[(&str, ScalarParameterValue)],
        replay: Option<&canonical_ir::CanonicalMetadata>,
        measurements: &mut metrics::MetricsRecorder,
    ) -> CompileResult<semantic::AnalyzedFile> {
        compile_stack::run(source, || {
            self.analyze_preprocessed_with_parameters_inline(
                source_package,
                source,
                module_name,
                parameters,
                replay,
                measurements,
            )
        })
    }

    fn analyze_preprocessed_with_parameters_inline(
        &self,
        source_package: &str,
        source: &str,
        module_name: Option<&str>,
        parameters: &[(&str, ScalarParameterValue)],
        replay: Option<&canonical_ir::CanonicalMetadata>,
        measurements: &mut metrics::MetricsRecorder,
    ) -> CompileResult<semantic::AnalyzedFile> {
        let trace = compiler_phase_trace_enabled();
        let target = format!("Verilog-A compiler {source_package}");

        // Phase 1: Lexical analysis
        measurements.checkpoint(PipelinePhase::Lex)?;
        trace_compiler_phase(
            trace,
            &target,
            "lex",
            None,
            Some(format!("{} bytes", source.len())),
        );
        let phase_started = web_time::Instant::now();
        // This parse contains one preprocessed document. The caller retains
        // the text for diagnostics; a source-map copy is unnecessary here.
        let source_id = SourceId::new(0);
        let tokens = Lexer::new(source, source_id).collect_tokens()?;
        measurements.record(PipelinePhase::Lex, phase_started.elapsed());
        measurements.metrics_mut().token_count = metrics::usize_to_u64(tokens.len());
        trace_compiler_phase(
            trace,
            &target,
            "lex",
            Some(phase_started.elapsed()),
            Some(format!("{} tokens", tokens.len())),
        );

        // Phase 2: Parsing
        measurements.checkpoint(PipelinePhase::Parse)?;
        trace_compiler_phase(trace, &target, "parse", None, None);
        let phase_started = web_time::Instant::now();
        let mut source_file = self.parse_unit(Parser::new(&tokens))?;
        // Packages, imports and nettypes (IEEE 1800-2017 clause 26), once the
        // whole unit is read, so a package may follow its importer.
        semantic::packages::resolve(&mut source_file, module_name)?;
        semantic::packages::type_parameters::require_root_defaults(&source_file, module_name)?;
        // Library maps and configurations (IEEE 1364-2005 clause 13) leave an
        // ordinary module set, which a configuration's name selects from.
        semantic::library_binding::bind(&mut source_file)?;
        // Directives the parser read past without effect are reported where
        // they stand, ahead of defparam's and the analyzer's findings.
        let mut front_end_warnings: Vec<_> = source_file
            .ignored_directives
            .iter()
            .map(|(name, span)| semantic::SemanticWarning {
                code: "VA-PARSE-IGNORED-DIRECTIVE",
                message: format!(
                    "compiler directive `{name} has no effect in this compiler and is ignored"
                ),
                span: *span,
                sites: Vec::new(),
            })
            .collect();
        // `defparam` (section 12.2.1) over the whole unit, before a root's
        // specialization reads its instances.
        let root_defparams = semantic::defparam::apply(&mut source_file, &mut front_end_warnings)?;
        let mut source_specialization = Vec::new();
        if !parameters.is_empty() {
            let selected = source_file
                .items
                .iter_mut()
                .find_map(|item| match item {
                    ast::Item::Module(module) | ast::Item::ConnectModule(module)
                        if Some(module.name.as_str()) == module_name =>
                    {
                        Some(module)
                    }
                    _ => None,
                })
                .ok_or_else(|| {
                    CompileError::ModuleSelection(
                        "parameter specialization requires a selected module".into(),
                    )
                })?;
            selected.unspecialized_parameters = Some(selected.parameters.clone());
            let mut seen = std::collections::HashSet::new();
            for (name, value) in parameters {
                let canonical = selected
                    .aliasparams
                    .iter()
                    .find(|alias| alias.alias == *name)
                    .map_or(*name, |alias| alias.target.as_str());
                let parameter = selected
                    .parameters
                    .iter_mut()
                    .find(|parameter| parameter.name == canonical)
                    .ok_or_else(|| {
                        CompileError::ModuleSelection(format!(
                            "unknown parameter `{name}` in module `{}`",
                            selected.name
                        ))
                    })?;
                if !seen.insert(parameter.name.clone()) {
                    return Err(CompileError::ModuleSelection(format!(
                        "parameter override `{name}` must be unique, including aliases"
                    )));
                }
                if let Some(defparam) = root_defparams.iter().find(|defparam| {
                    defparam.module == selected.name && defparam.parameter == parameter.name
                }) {
                    front_end_warnings
                        .push(semantic::defparam::instance_value_replaced(defparam, name));
                    continue;
                }
                parameter.default =
                    Some(value.assigned_expression(parameter, selected.time_scale)?);
                parameter.is_given = true;
                source_specialization.push((parameter.name.clone(), value.clone()));
            }
            SemanticAnalyzer::validate_root_array_replacements(selected)?;
            parser::expand_specialized_generates(selected)?;
        }
        semantic::defparam::apply_to_roots(&mut source_file, &root_defparams)?;
        apply_wreal_resolution(&mut source_file, self.options.wreal_resolution);
        external_cells::extract(&mut source_file, self.options.external_cells.as_deref())?;
        measurements.record(PipelinePhase::Parse, phase_started.elapsed());
        measurements.metrics_mut().top_level_item_count =
            metrics::usize_to_u64(source_file.items.len());
        trace_compiler_phase(
            trace,
            &target,
            "parse",
            Some(phase_started.elapsed()),
            Some(format!("{} top-level items", source_file.items.len())),
        );

        // Phase 3: Semantic analysis
        measurements.checkpoint(PipelinePhase::Semantic)?;
        trace_compiler_phase(trace, &target, "semantic", None, None);
        let phase_started = web_time::Instant::now();
        // A retained runtime owns its equation even when replayed by a
        // compiler whose defaults have changed.
        let mut analyzer = SemanticAnalyzer::new()
            .discarding_output_tasks(self.options.discard_output_tasks)
            .allowing_icarus_extensions(self.options.icarus_extensions)
            .with_recursive_module_limit(self.options.recursive_module_limit)
            .with_limexp(replay.map_or(self.options.limexp, |meta| meta.limexp_mode()));
        let mut analyzed = if module_name.is_some() {
            analyzer.analyze_selected(&source_file, module_name)?
        } else {
            analyzer.prepare_source(&source_file)?
        };
        analyzed.discipline_resolution = replay
            .map_or(self.options.discipline_resolution, |meta| {
                meta.discipline_resolution()
            });
        analyzed.terminal_charges = replay.map_or(self.options.terminal_charges, |meta| {
            meta.terminal_charges()
        });
        analyzed.source_specialization = source_specialization;
        if !front_end_warnings.is_empty() {
            front_end_warnings.append(&mut analyzed.warnings);
            analyzed.warnings = front_end_warnings;
        }
        measurements.record(PipelinePhase::Semantic, phase_started.elapsed());
        measurements.metrics_mut().module_count = metrics::usize_to_u64(analyzed.modules.len());
        trace_compiler_phase(
            trace,
            &target,
            "semantic",
            Some(phase_started.elapsed()),
            Some(format!("{} modules", analyzed.modules.len())),
        );
        Ok(analyzed)
    }

    /// Compile already-preprocessed Verilog-A source to canonical IR with
    /// caller-provided source package metadata.
    fn compile_canonical_ir_preprocessed_with_metadata_measured(
        &self,
        diagnostic_source: &str,
        source_package: &str,
        source: &str,
        module_name: Option<&str>,
        measurements: &mut metrics::MetricsRecorder,
    ) -> CompileResult<canonical_ir::CanonicalIrArtifact> {
        // Both phases recurse over the same preprocessed text. Size its stack
        // once and keep the analyzed tree there through lowering and drop.
        compile_stack::run(source, || {
            let analyzed = self.analyze_preprocessed_with_parameters_inline(
                diagnostic_source,
                source,
                module_name,
                &[],
                None,
                measurements,
            )?;
            let module = self.select_executable_module(&analyzed, module_name)?;
            self.build_canonical_ir_artifact_from_module(
                source_package,
                source,
                &analyzed,
                &module,
                measurements,
                None,
                None,
            )
        })
    }

    /// `replay_origins` places the sites of a replay, whose `source` is an
    /// artifact's retained text; see [`canonical_ir::digital::DigitalSourceOrigins`].
    #[allow(clippy::too_many_arguments)]
    fn build_canonical_ir_artifact_from_module(
        &self,
        source_package: &str,
        source: &str,
        analyzed: &semantic::AnalyzedFile,
        module: &semantic::AnalyzedModule,
        measurements: &mut metrics::MetricsRecorder,
        source_map: Option<&prepared_diagnostics::PreparedSourceMap>,
        replay_origins: Option<&canonical_ir::digital::DigitalSourceOrigins>,
    ) -> CompileResult<canonical_ir::CanonicalIrArtifact> {
        // Processes now have a canonical form, so this level no longer refuses
        // them: it lowers them, and the refusal moves outward to the backends
        // that would have to *run* one. What is refused here is what still has
        // no lowered form at all — a continuous assignment — because an
        // artifact that silently omitted a driver would describe a different
        // circuit, which is the failure the old blanket refusal existed to
        // prevent.
        // The source's other top-level modules, which a scope argument may
        // name (IEEE 1364-2005 section 12.5).
        let mut top_levels = std::collections::HashMap::new();
        if !module.digital.is_empty() {
            let declared: Vec<&ast::Module> = analyzed
                .source
                .items
                .iter()
                .filter_map(|item| match item {
                    ast::Item::Module(declared) if !declared.is_interface => Some(declared),
                    _ => None,
                })
                .collect();
            let mut instantiated = std::collections::HashSet::new();
            for declared in &declared {
                declared.instantiated_modules(&mut instantiated);
            }
            instantiated.extend(
                analyzed
                    .source
                    .binds
                    .iter()
                    .map(|bind| bind.checker.module.clone()),
            );
            top_levels.extend(
                declared
                    .iter()
                    .filter(|candidate| {
                        candidate.name != module.name && !instantiated.contains(&candidate.name)
                    })
                    .map(|candidate| (candidate.name.clone(), candidate.time_scale)),
            );
        }
        let digital = canonical_ir::digital_lower::lower_module(
            module,
            top_levels,
            self.options.icarus_extensions,
        )
        .map_err(Self::digital_lowering_error)?;
        // A signal reports the file and line it was declared on, and a
        // process, a system call and an analog read of a discrete value the
        // ones they were written on. A replay keeps where its artifact placed
        // them. The prepared source map knows the original document behind
        // each expanded line; without one, the line is the preprocessed
        // text's, counted from its newlines once.
        let newlines = std::cell::OnceCell::new();
        let locate = |span: canonical_ir::SourceSpanRef| {
            // Only the compiled document's own text is indexed here; a
            // span in a connection library has no line in it.
            if span.source_file_id != 0 {
                return None;
            }
            if let Some(origin) = replay_origins.and_then(|origins| origins.get(span)) {
                return origin;
            }
            let offset = span.start as usize;
            if let Some(map) = source_map {
                return map.locate(offset).map(|(path, line)| {
                    canonical_ir::digital::DigitalSourceLine {
                        file: crate::source::display_path(path).into(),
                        line: line as u32,
                    }
                });
            }
            source.get(..offset)?;
            let newlines: &Vec<usize> = newlines.get_or_init(|| {
                source
                    .bytes()
                    .enumerate()
                    .filter(|(_, byte)| *byte == b'\n')
                    .map(|(at, _)| at)
                    .collect()
            });
            Some(canonical_ir::digital::DigitalSourceLine {
                file: source_package.into(),
                line: newlines.partition_point(|at| *at < offset) as u32 + 1,
            })
        };
        let digital = digital
            .locate_sources(locate)
            .map_err(Self::canonical_ir_error)?;
        let trace = compiler_phase_trace_enabled();
        let mut metadata = canonical_ir::CanonicalMetadata::for_source(source_package, source);
        if analyzed.limexp == LimexpMode::Strict {
            metadata.feature_flags.push("limexp-strict-v1".into());
        }
        if analyzed.terminal_charges_for(&module.name) {
            metadata
                .feature_flags
                .push(canonical_ir::CanonicalMetadata::TERMINAL_CHARGES.into());
        }
        if analyzed.discipline_resolution == connect::ResolutionMode::Detail {
            metadata
                .feature_flags
                .push(connect::ResolutionMode::DETAIL_FLAG.into());
        }
        measurements.checkpoint(PipelinePhase::HirLowering)?;
        trace_canonical_ir_phase(trace, &module.name, "hir", None);
        let phase_started = web_time::Instant::now();
        let mut hir = canonical_ir::HirModel::from_analyzed_module(&metadata, module);
        hir.record_parameter_source_text(source);
        hir.record_nature_units(&analyzed.disciplines);
        hir.discrete_reads = module
            .discrete_reads
            .iter()
            .filter_map(|(signal, span)| {
                let span = canonical_ir::SourceSpanRef::from(*span);
                Some(canonical_ir::HirDiscreteRead {
                    signal: signal.clone(),
                    span,
                    origin: locate(span)?,
                })
            })
            .collect();
        hir.digital_observations = digital
            .analog_probes
            .iter()
            .filter_map(|probe| {
                if let canonical_ir::digital::DigitalAnalogProbeTarget::Variable { name } =
                    &probe.target
                {
                    Some(name.clone())
                } else {
                    None
                }
            })
            .collect();
        hir.digital_observations.sort();
        hir.digital_observations.dedup();
        measurements.record(PipelinePhase::HirLowering, phase_started.elapsed());
        trace_canonical_ir_phase(trace, &module.name, "hir", Some(phase_started.elapsed()));
        measurements.checkpoint(PipelinePhase::MirLowering)?;
        trace_canonical_ir_phase(trace, &module.name, "mir", None);
        let phase_started = web_time::Instant::now();
        let mut mir = canonical_ir::MirModel::from_hir(&hir).map_err(Self::canonical_ir_error)?;
        measurements.record(PipelinePhase::MirLowering, phase_started.elapsed());
        trace_canonical_ir_phase(trace, &module.name, "mir", Some(phase_started.elapsed()));
        measurements.checkpoint(PipelinePhase::CanonicalNoisePlanning)?;
        let phase_started = web_time::Instant::now();
        let noise_sources =
            canonical_ir::CanonicalNoiseSourcePlan::from_fresh_mir(&mut hir, &mut mir)
                .map_err(Self::canonical_ir_error)?;
        measurements.record(
            PipelinePhase::CanonicalNoisePlanning,
            phase_started.elapsed(),
        );
        measurements.checkpoint(PipelinePhase::IntegrityValidation)?;
        let phase_started = web_time::Instant::now();
        let mut artifact = canonical_ir::CanonicalIrArtifact::from_parts_with_noise_plan(
            metadata,
            hir,
            mir,
            noise_sources,
        )
        .map_err(Self::canonical_ir_error)?
        .with_digital(digital);
        artifact.source_specialization = analyzed.source_specialization.clone();
        artifact.source_specialization_identity =
            parameter_override::specialization_identity(&artifact.source_specialization);
        if let Some(configuration) = analyzed.connection_configuration.as_deref() {
            artifact = artifact.with_connection_configuration(
                source,
                configuration,
                module.hierarchical_connections,
            );
        } else if analyzed.source.items.iter().any(|item| {
            matches!(
                item,
                ast::Item::ConnectModule(_) | ast::Item::ConnectRules(_)
            ) || matches!(item, ast::Item::Module(module) if !module.instances.is_empty() || module.generate_template.is_some())
        }) {
            artifact = if module.hierarchical_connections {
                artifact.with_elaborated_connection_source(source)
            } else {
                artifact.with_connection_source(source)
            };
        } else if !artifact.source_specialization.is_empty() || (!artifact.digital.is_empty()
            && (!artifact.hir.parameters.is_empty()
                || !artifact.digital.elaboration_parameters.is_empty()))
            || artifact.hir.parameters.iter().any(|parameter| {
                parameter.elaboration_value.is_some()
                    || parameter.elaboration_given.is_some()
                    // A string value or a parameter array reaches its reads
                    // only by specialization.
                    || parameter.value_type == canonical_ir::CanonicalValueType::String
                    || !parameter.dimensions.is_empty()
            })
        {
            artifact.parameter_source = Some(source.into());
        }
        measurements.record(PipelinePhase::IntegrityValidation, phase_started.elapsed());
        Ok(artifact)
    }

    /// Resolve which analyzed module to compile.
    fn select_analyzed_module<'a>(
        &self,
        analyzed: &'a semantic::AnalyzedFile,
        module_name: Option<&str>,
    ) -> CompileResult<&'a semantic::AnalyzedModule> {
        // The modules map iterates in arbitrary order; list candidates in
        // declaration order so diagnostics are deterministic.
        let declared: Vec<&str> = analyzed
            .source
            .items
            .iter()
            .filter_map(|item| match item {
                ast::Item::Module(module) if !module.is_interface => Some(module.name.as_str()),
                _ => None,
            })
            .collect();

        match module_name {
            Some(name) => analyzed.modules.get(name).ok_or_else(|| {
                let candidates = if declared.is_empty() {
                    "none".to_string()
                } else {
                    declared.join(", ")
                };
                CompileError::ModuleSelection(format!(
                    "module '{}' not found; the file declares: {}",
                    name, candidates
                ))
            }),
            None => match declared.as_slice() {
                [] => Err(CompileError::ModuleSelection(
                    "the file declares no module".into(),
                )),
                [name] => analyzed.modules.get(*name).ok_or_else(|| {
                    error::CodeGenError::new(error::CodeGenErrorKind::Internal(format!(
                        "module '{}' was parsed but not analyzed",
                        name
                    )))
                    .into()
                }),
                names => Err(CompileError::unselected_module(names)),
            },
        }
    }

    /// Select and faithfully elaborate one executable module. Leaf modules are
    /// borrowed; structural hierarchy returns an owned flattened model shared
    /// by downstream lowering.
    fn select_executable_module<'a>(
        &self,
        analyzed: &'a semantic::AnalyzedFile,
        module_name: Option<&str>,
    ) -> CompileResult<std::borrow::Cow<'a, semantic::AnalyzedModule>> {
        // Connect declarations participate in selection without executing every
        // library body. Promote only the selected AST into the ordinary module
        // pipeline, preserving its exact source, timing directives and helpers.
        if let Some(name) = module_name
            && let Some((index, module)) =
                analyzed
                    .source
                    .items
                    .iter()
                    .enumerate()
                    .find_map(|(index, item)| match item {
                        ast::Item::ConnectModule(module) if module.name == name => {
                            Some((index, module))
                        }
                        _ => None,
                    })
        {
            if analyzed.modules.contains_key(name) {
                return Err(CompileError::ModuleSelection(format!(
                    "'{name}' names both an ordinary module and a connect module"
                )));
            }
            let mut source = analyzed.source.clone();
            source
                .items
                .insert(index + 1, ast::Item::Module(module.clone()));
            let mut promoted = analyzed
                .reanalysis()
                .analyze_selected(&source, Some(name))?;
            promoted.discipline_resolution = analyzed.discipline_resolution;
            promoted.terminal_charges = analyzed.terminal_charges;
            promoted.connection_configuration = analyzed.connection_configuration.clone();
            promoted.source_specialization = analyzed.source_specialization.clone();
            let selected = self.select_analyzed_module(&promoted, Some(name))?;
            return semantic::retain_packed_parameters(semantic::lower_flow_probes(
                semantic::tie_unreached_nodes(semantic::elaborate_executable_module(
                    &promoted, selected,
                )?)?,
            )?)
            .map(|module| self.branch_equations(module))
            .map(|module| std::borrow::Cow::Owned(module.into_owned()));
        }
        let selected = self.select_analyzed_module(analyzed, module_name)?;
        semantic::retain_packed_parameters(semantic::lower_flow_probes(
            semantic::tie_unreached_nodes(semantic::elaborate_executable_module(
                analyzed, selected,
            )?)?,
        )?)
        .map(|module| self.branch_equations(module))
    }

    /// The executable module with each branch's current contributions summed
    /// into one equation, unless [`CompilerOptions::equation_per_statement`]
    /// keeps one per statement. Last, so every rewrite before it sees the
    /// statements as written and both lowerings read the merged list.
    fn branch_equations<'a>(
        &self,
        module: std::borrow::Cow<'a, semantic::AnalyzedModule>,
    ) -> std::borrow::Cow<'a, semantic::AnalyzedModule> {
        if self.options.equation_per_statement {
            module
        } else {
            semantic::merge_branch_contributions(module)
        }
    }

    /// Report what the discrete-domain lowering refused.
    ///
    /// A construct the lowering has no form for is the author's to fix, so it
    /// is reported the way every other refused construct is: a semantic error
    /// naming the construct at its offset, through an existing
    /// [`error::SemanticErrorKind`] and nothing new. Telling an author that
    /// their `string` declaration is an "internal error" tells them the
    /// compiler is broken and leaves them nothing to do about it; Spectre and
    /// Virtuoso reserve that phrasing for invariant violations and so does
    /// this.
    ///
    /// Which kind is the refusal's own
    /// ([`DigitalRefusalKind`](canonical_ir::digital_lower::DigitalRefusalKind)),
    /// because "illegal" and "not built yet" are different news. It is the kind
    /// the analyzer would have used for the same construct, so a program does
    /// not change its error class according to which pass caught it.
    ///
    /// Several refusals are reported together the way the analyzer reports
    /// collected errors. A single invariant violation anywhere in the batch
    /// puts the whole batch back on the `Internal error` path: at that point
    /// the compiler *is* broken, and hiding that behind a construct's name
    /// would lose the one diagnostic worth keeping.
    fn digital_lowering_error(
        diagnostics: Vec<canonical_ir::digital_lower::DigitalLoweringDiagnostic>,
    ) -> CompileError {
        use canonical_ir::digital_lower::{DigitalLoweringClass, DigitalRefusalKind};
        if diagnostics
            .iter()
            .any(|entry| entry.class == DigitalLoweringClass::Invariant)
        {
            return Self::canonical_ir_error(
                diagnostics
                    .into_iter()
                    .map(|entry| entry.diagnostic)
                    .collect(),
            );
        }
        let mut refusals: Vec<CompileError> = diagnostics
            .into_iter()
            .map(|entry| {
                let span = entry.diagnostic.span.map_or_else(Span::dummy, |span| {
                    Span::new(SourceId::new(span.source_file_id), span.start, span.end)
                });
                let kind = match entry.class {
                    DigitalLoweringClass::Refusal(DigitalRefusalKind::InvalidContribution) => {
                        error::SemanticErrorKind::InvalidContribution(entry.diagnostic.message)
                    }
                    DigitalLoweringClass::Refusal(DigitalRefusalKind::InvalidExpression) => {
                        error::SemanticErrorKind::InvalidExpression(entry.diagnostic.message)
                    }
                    DigitalLoweringClass::Refusal(DigitalRefusalKind::Elaboration { fatal }) => {
                        error::SemanticErrorKind::Elaboration {
                            fatal,
                            message: entry.diagnostic.message,
                        }
                    }
                    // Every other refusal is a construct this lowering does not
                    // build. An invariant cannot arrive here — the check above
                    // returned — and reads the same way if one ever does.
                    _ => error::SemanticErrorKind::UnsupportedFeature(entry.diagnostic.message),
                };
                CompileError::Semantic(error::SemanticError::new(kind, span))
            })
            .collect();
        match refusals.len() {
            1 => refusals.remove(0),
            // An empty batch cannot happen — the lowering returns `Ok` when it
            // collected nothing — but a compiler that reported "no errors" as
            // a failure would be worse than one that says what it did.
            0 => {
                CompileError::CodeGen(error::CodeGenError::new(error::CodeGenErrorKind::Internal(
                    "the discrete-domain lowering failed without a diagnostic".into(),
                )))
            }
            _ => CompileError::Multiple(refusals),
        }
    }

    fn canonical_ir_error(diagnostics: Vec<canonical_ir::IrDiagnostic>) -> CompileError {
        let details = diagnostics
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ");
        CompileError::CodeGen(error::CodeGenError::new(error::CodeGenErrorKind::Internal(
            format!("canonical IR validation failed: {details}"),
        )))
    }

    /// Read a preprocessed source's clause 7 connect specification without
    /// compiling any module from it.
    ///
    /// The engine needs a design's [`connect::ConnectRuleTable`] to decide
    /// which connect module bridges a mixed node, and it needs it whether or
    /// not the file also declares a device. Compiling would answer a question
    /// nobody asked and would fail on a file that declares only connect
    /// modules, which is exactly the shape a connect library has.
    ///
    /// The table is built by semantic analysis rather than beside it, because
    /// a `connect` statement is checked against the disciplines the *file*
    /// declares and only the analyzer knows those.
    pub fn connect_specification_from_preprocessed(
        &self,
        source: &str,
    ) -> CompileResult<ConnectSpecification> {
        let source_id = SourceId::new(0);
        let tokens = Lexer::new(source, source_id).collect_tokens()?;
        let source_file = Parser::new(&tokens).parse()?;
        if !source_file.items.iter().any(|item| {
            matches!(
                item,
                ast::Item::ConnectModule(_) | ast::Item::ConnectRules(_)
            )
        }) {
            return Ok(ConnectSpecification {
                source_identity: canonical_ir::source_identity(source),
                source: None,
                builtin_delegations: Default::default(),
                declares_module: source_file
                    .items
                    .iter()
                    .any(|item| matches!(item, ast::Item::Module(_))),
                rules: Default::default(),
                disciplines: SemanticAnalyzer::new().physical_definitions(&source_file)?,
            });
        }
        let (disciplines, rules) = SemanticAnalyzer::new().connection_definitions(&source_file)?;
        Ok(ConnectSpecification {
            source_identity: canonical_ir::source_identity(source),
            source: Some(std::sync::Arc::from(source)),
            builtin_delegations: connect::library::equivalent_declarations(
                source,
                &source_file,
                &rules,
            ),
            declares_module: source_file
                .items
                .iter()
                .any(|item| matches!(item, ast::Item::Module(_))),
            rules,
            disciplines,
        })
    }

    /// Cancellable, progress-observable file compilation.
    pub fn compile_file_module_with_metadata_and_control(
        &self,
        path: &std::path::Path,
        module_name: Option<&str>,
        control: &dyn PipelineControl,
    ) -> CompileResult<CompiledFile> {
        let input_bytes = std::fs::metadata(path)
            .ok()
            .and_then(|metadata| usize::try_from(metadata.len()).ok())
            .unwrap_or(0);
        let mut measurements = metrics::MetricsRecorder::with_control(input_bytes, control);
        let mut pp = self.configured_preprocessor();

        // Preprocess the file (handles `include, `define, `ifdef, etc.)
        measurements.checkpoint(PipelinePhase::Preprocess)?;
        let phase_started = web_time::Instant::now();
        let preprocessed = pp
            .preprocess_provider_root_mapped(&preprocessor::FileSystemSourceProvider, path)
            .map_err(CompileError::preprocess)?;
        let dependencies = pp.take_dependencies();
        measurements.record(PipelinePhase::Preprocess, phase_started.elapsed());
        measurements.metrics_mut().preprocessed_bytes =
            metrics::usize_to_u64(preprocessed.source.len());
        measurements.metrics_mut().dependency_count = metrics::usize_to_u64(dependencies.len());

        // DEBUG: Dump preprocessed content to file for debugging
        if std::env::var("RSPICE_DEBUG_PP").is_ok() {
            let debug_path = path.with_extension("pp.va");
            let _ = std::fs::write(&debug_path, &preprocessed.source);
            eprintln!(
                "DEBUG: Preprocessed output written to {}",
                debug_path.display()
            );
        }

        // Compile the preprocessed source
        let compiled =
            self.compile_preprocessed_measured(&preprocessed, module_name, &mut measurements)?;
        Ok(CompiledFile {
            model: compiled.model,
            parameters: compiled.parameters,
            ports: compiled.ports,
            dependencies,
            metrics: measurements.finish(),
            diagnostics: source_diagnostics::map_diagnostics(
                compiled.diagnostics,
                &preprocessed,
                pp.dependency_documents(),
            ),
        })
    }

    /// Discover the active provider-backed source closure without parsing or
    /// compiling a module. Uses the compiler's include paths and macro options;
    /// the provider supplies admission limits and cancellation checkpoints.
    /// Built-in headers have no provider path and are excluded from the result.
    pub fn provider_source_dependencies(
        &self,
        provider: &dyn SourceProvider,
        root: &std::path::Path,
    ) -> Result<Vec<std::path::PathBuf>, PreprocessorError> {
        let mut pp = self.configured_preprocessor();
        pp.preprocess_provider_root(provider, root)?;
        Ok(pp.take_dependencies())
    }

    /// Discover active files in one ordered compilation unit with the same
    /// directive environment and library mapping as the compiler.
    pub fn provider_unit_dependencies(
        &self,
        provider: &dyn SourceProvider,
        roots: &[&std::path::Path],
        libraries: Option<&UnitLibraries>,
    ) -> Result<Vec<std::path::PathBuf>, PreprocessorError> {
        let mut pp = self.configured_preprocessor();
        pp.preprocess_provider_unit(provider, roots, libraries)?;
        Ok(pp.take_dependencies())
    }

    /// Compile an admitted source closure, retaining typed loader failures and
    /// compiler diagnostics mapped to the original source documents.
    /// The provider owns bounded reads and preprocessing cancellation; `control`
    /// supplies cancellation checkpoints in the subsequent compiler phases.
    pub fn compile_provider_module_with_metadata_and_control(
        &self,
        provider: &dyn SourceProvider,
        root: &std::path::Path,
        module_name: Option<&str>,
        control: &dyn PipelineControl,
    ) -> Result<CompiledFile, ProviderCompileError> {
        self.compile_provider_module_for_backend_and_control(
            provider,
            root,
            module_name,
            None,
            control,
        )
    }

    /// Compile metadata, optionally requiring the requested execution backend
    /// to construct the same model with the module's default parameters.
    /// Qualification uses only the admitted documents and never falls back.
    pub fn compile_provider_module_for_backend_and_control(
        &self,
        provider: &dyn SourceProvider,
        root: &std::path::Path,
        module_name: Option<&str>,
        backend: Option<device::RuntimeBackend>,
        control: &dyn PipelineControl,
    ) -> Result<CompiledFile, ProviderCompileError> {
        let mut measurements = metrics::MetricsRecorder::with_control(0, control);
        measurements
            .checkpoint(PipelinePhase::Preprocess)
            .map_err(CompileError::from)?;
        let mut pp = self.configured_preprocessor();
        let started = web_time::Instant::now();
        let preprocessed = pp.preprocess_provider_root_mapped(provider, root)?;
        let dependencies = pp.dependencies();
        measurements.record(PipelinePhase::Preprocess, started.elapsed());
        measurements.metrics_mut().preprocessed_bytes =
            metrics::usize_to_u64(preprocessed.source.len());
        measurements.metrics_mut().dependency_count = metrics::usize_to_u64(dependencies.len());
        let documents = pp.dependency_documents();
        let mut check = backend.map(|backend| ProviderBackendCheck {
            backend,
            package: root
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            source_map: prepared_diagnostics::PreparedSourceMap::new(&preprocessed, |path| {
                documents
                    .iter()
                    .find(|document| document.logical_path == path)
                    .map(|document| document.source.as_str())
            }),
            failure_span: None,
        });
        let compiled = compile_stack::run(&preprocessed.source, || {
            self.compile_preprocessed_measured_inline(
                &preprocessed,
                module_name,
                &mut measurements,
                check.as_mut(),
            )
        })
        .map_err(|source| {
            let diagnostics = if let Some(span) =
                check.as_ref().and_then(|check| check.failure_span)
                && matches!(&source, CompileError::BackendQualification(_))
            {
                let mut diagnostics = compile_diagnostics(&preprocessed.source, &source);
                for diagnostic in &mut diagnostics {
                    diagnostic.span = Some(CompileDiagnosticSpan {
                        source_id: span.source.raw(),
                        byte_start: span.start,
                        byte_end: span.end,
                        start: None,
                        end: None,
                    });
                }
                source_diagnostics::map_diagnostics(diagnostics, &preprocessed, documents)
            } else {
                source_diagnostics::provider_diagnostics(&source, &preprocessed, documents)
            };
            ProviderCompileError::Compile {
                source,
                diagnostics,
            }
        })?;
        Ok(CompiledFile {
            model: compiled.model,
            parameters: compiled.parameters,
            ports: compiled.ports,
            dependencies,
            metrics: measurements.finish(),
            diagnostics: source_diagnostics::map_diagnostics(
                compiled.diagnostics,
                &preprocessed,
                pp.dependency_documents(),
            ),
        })
    }

    /// Compile one module of a source file from disk to canonical IR with
    /// preprocessing and dependency metadata.
    ///
    /// See [`Self::compile_module`] for the module selection rules.
    pub fn compile_file_canonical_ir_with_metadata(
        &self,
        path: &std::path::Path,
        module_name: Option<&str>,
    ) -> CompileResult<CanonicalIrFile> {
        self.compile_file_canonical_ir_with_metadata_and_control(
            path,
            module_name,
            &NoPipelineControl,
        )
    }

    /// Cancellable, progress-observable canonical-IR file compilation.
    pub fn compile_file_canonical_ir_with_metadata_and_control(
        &self,
        path: &std::path::Path,
        module_name: Option<&str>,
        control: &dyn PipelineControl,
    ) -> CompileResult<CanonicalIrFile> {
        let trace = compiler_phase_trace_enabled();
        let trace_target = format!("Verilog-A compiler {}", path.display());
        let input_bytes = std::fs::metadata(path)
            .ok()
            .and_then(|metadata| usize::try_from(metadata.len()).ok())
            .unwrap_or(0);
        let mut measurements = metrics::MetricsRecorder::with_control(input_bytes, control);
        let mut pp = self.configured_preprocessor();

        measurements.checkpoint(PipelinePhase::Preprocess)?;
        trace_compiler_phase(trace, &trace_target, "preprocess", None, None);
        let phase_started = web_time::Instant::now();
        let preprocessed = pp.preprocess_file(path).map_err(CompileError::preprocess)?;
        let dependencies = pp.take_dependencies();
        measurements.record(PipelinePhase::Preprocess, phase_started.elapsed());
        measurements.metrics_mut().preprocessed_bytes = metrics::usize_to_u64(preprocessed.len());
        measurements.metrics_mut().dependency_count = metrics::usize_to_u64(dependencies.len());
        trace_compiler_phase(
            trace,
            &trace_target,
            "preprocess",
            Some(phase_started.elapsed()),
            Some(format!(
                "{} bytes, {} dependencies",
                preprocessed.len(),
                dependencies.len()
            )),
        );
        let source_package_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());

        if std::env::var("RSPICE_DEBUG_PP").is_ok() {
            let debug_path = path.with_extension("pp.va");
            let _ = std::fs::write(&debug_path, &preprocessed);
            eprintln!(
                "DEBUG: Preprocessed output written to {}",
                debug_path.display()
            );
        }

        // Keep canonical IR metadata aligned with the root file, not the
        // lexicographic dependency order used by the preprocessor. The
        // absolute path remains diagnostic-only so moving an otherwise
        // identical source package does not change the canonical artifact.
        let diagnostic_source = crate::source::display_path(&source_package_path);
        let source_package = self.logical_file_source_package(&source_package_path);
        let artifact = self.compile_canonical_ir_preprocessed_with_metadata_measured(
            &diagnostic_source,
            &source_package,
            &preprocessed,
            module_name,
            &mut measurements,
        )?;

        Ok(CanonicalIrFile {
            artifact,
            dependencies,
            metrics: measurements.finish(),
        })
    }

    /// Cancellable, progress-observable file compilation of both runtime
    /// artifacts from one front-end pass.
    pub fn compile_file_runtime_with_metadata_and_control(
        &self,
        path: &std::path::Path,
        module_name: Option<&str>,
        control: &dyn PipelineControl,
    ) -> CompileResult<CompiledRuntimeFile> {
        self.prepare_file_runtime_source_with_limits_and_control(
            path,
            preprocessor::SourceProviderLimits::UNBOUNDED,
            control,
        )?
        .compile_runtime_with_control(module_name, control)
    }

    /// Prepare one complete active source closure without selecting a module,
    /// with bounded preprocessing, retaining exactly the document bytes used.
    /// Standalone connect libraries and multi-module files share this path.
    pub fn prepare_file_runtime_source_with_limits_and_control(
        &self,
        path: &std::path::Path,
        limits: preprocessor::SourceProviderLimits,
        control: &dyn PipelineControl,
    ) -> CompileResult<PreparedRuntimeSource> {
        self.prepare_file_runtime_source_with_diagnostics(path, limits, control)
            .map_err(|error| match error {
                ProviderCompileError::Compile { source, .. } => source,
                ProviderCompileError::Source(error) if error.cancelled => {
                    CompileError::Cancelled(metrics::PipelineCancelled {
                        phase: PipelinePhase::Preprocess,
                    })
                }
                ProviderCompileError::Source(error) => CompileError::preprocess(error),
            })
    }

    /// Prepare a filesystem source closure with bounded, cancellable reads.
    /// Unlike the compatibility preparation API, this retains typed source
    /// admission failures and compiler findings in the original documents.
    pub fn prepare_file_runtime_source_with_diagnostics(
        &self,
        path: &std::path::Path,
        limits: preprocessor::SourceProviderLimits,
        control: &dyn PipelineControl,
    ) -> Result<PreparedRuntimeSource, ProviderCompileError> {
        self.prepare_files_runtime_source(&[path], None, limits, control)
    }

    /// Prepare the compilation unit a library map arranged (IEEE 1364-2005
    /// clause 13): [`Self::prepare_unit_runtime_source_with_diagnostics`],
    /// with each file's modules the cells of the library `libraries` puts it
    /// in. A module name is declared once per library rather than once per
    /// unit, an instance binds to the first library in the map's declaration
    /// order that declares its cell, and each `config` of the sources and of
    /// the map is selectable by its name. Even one file is a unit here.
    pub fn prepare_library_unit_runtime_source_with_diagnostics(
        &self,
        paths: &[&std::path::Path],
        libraries: &UnitLibraries,
        limits: preprocessor::SourceProviderLimits,
        control: &dyn PipelineControl,
    ) -> Result<PreparedRuntimeSource, ProviderCompileError> {
        if paths.is_empty() || libraries.files.len() != paths.len() {
            return Err(CompileError::io_error(
                "a library unit names one library for each of its files, and has a file",
            )
            .into());
        }
        if let Some(name) = libraries
            .files
            .iter()
            .chain(&libraries.declared)
            .find(|name| !UnitLibraries::is_library_name(name))
        {
            return Err(CompileError::ModuleSelection(format!(
                "'{name}' is not a library name: a library is named by a simple identifier"
            ))
            .into());
        }
        self.prepare_files_runtime_source(paths, Some(libraries), limits, control)
    }

    /// Prepare several filesystem sources as one compilation unit, the
    /// library `work` of IEEE 1364-2005 clause 19: the files are read in the
    /// order given, macros and `timescale` carry from one file into the next
    /// (sections 19.3 and 19.8), and a module of any file may instantiate a
    /// module of another. [`PreparedRuntimeSource::unit_files`] says which
    /// file declared which module. A later file that declares a module
    /// without a `timescale` of its own inherits the one in force, with a
    /// warning. Duplicate module names are the caller's to refuse: the files
    /// that declare each are reported, so the refusal can name them.
    pub fn prepare_unit_runtime_source_with_diagnostics(
        &self,
        paths: &[&std::path::Path],
        limits: preprocessor::SourceProviderLimits,
        control: &dyn PipelineControl,
    ) -> Result<PreparedRuntimeSource, ProviderCompileError> {
        if paths.is_empty() {
            return Err(
                CompileError::io_error("a compilation unit needs at least one file").into(),
            );
        }
        self.prepare_files_runtime_source(paths, None, limits, control)
    }

    fn prepare_files_runtime_source(
        &self,
        paths: &[&std::path::Path],
        libraries: Option<&UnitLibraries>,
        limits: preprocessor::SourceProviderLimits,
        control: &dyn PipelineControl,
    ) -> Result<PreparedRuntimeSource, ProviderCompileError> {
        let path = paths[0];
        let input_bytes = paths
            .iter()
            .map(|path| {
                std::fs::metadata(path)
                    .ok()
                    .and_then(|metadata| usize::try_from(metadata.len()).ok())
                    .unwrap_or(0)
            })
            .fold(0_usize, usize::saturating_add);
        let mut measurements = metrics::MetricsRecorder::with_control(input_bytes, control);
        let mut pp = self.configured_preprocessor();

        measurements
            .checkpoint(PipelinePhase::Preprocess)
            .map_err(CompileError::from)?;
        let phase_started = web_time::Instant::now();
        let provider = preprocessor::BoundedFileSystemSourceProvider::new(
            limits,
            limits.max_total_source_bytes,
            usize::MAX,
            control,
        );
        let (preprocessed, unit_ranges) = if paths.len() == 1 && libraries.is_none() {
            (
                pp.preprocess_provider_root_mapped(&provider, path)?,
                Vec::new(),
            )
        } else {
            pp.preprocess_provider_roots_mapped(&provider, paths, libraries)?
        };
        let dependencies: Vec<_> = pp
            .dependency_documents()
            .iter()
            .filter(|document| document.origin == SourceDocumentOrigin::Provider)
            .map(|document| PreparedSourceDependency {
                path: document.logical_path.clone(),
                byte_len: document.source.len(),
                content_identity: *blake3::hash(document.source.as_bytes()).as_bytes(),
            })
            .collect();
        measurements.record(PipelinePhase::Preprocess, phase_started.elapsed());
        measurements.metrics_mut().preprocessed_bytes =
            metrics::usize_to_u64(preprocessed.source.len());
        measurements.metrics_mut().dependency_count = metrics::usize_to_u64(dependencies.len());
        let source_package_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());

        if std::env::var("RSPICE_DEBUG_PP").is_ok() {
            let debug_path = path.with_extension("pp.va");
            let _ = std::fs::write(&debug_path, &preprocessed.source);
            eprintln!(
                "DEBUG: Preprocessed output written to {}",
                debug_path.display()
            );
        }

        if let Some((message, diagnostic)) =
            prepared_source::unit_duplicate_module(paths, &unit_ranges, &preprocessed)
        {
            return Err(ProviderCompileError::Compile {
                source: CompileError::ModuleSelection(message),
                diagnostics: vec![diagnostic],
            });
        }
        let diagnostic_source = crate::source::display_path(&source_package_path);
        let source_package = self.logical_file_source_package(&source_package_path);
        let analyzed = self
            .analyze_preprocessed(
                &diagnostic_source,
                &preprocessed.source,
                None,
                &mut measurements,
            )
            .map_err(|source| ProviderCompileError::Compile {
                diagnostics: source_diagnostics::provider_diagnostics(
                    &source,
                    &preprocessed,
                    pp.dependency_documents(),
                ),
                source,
            })?;
        let (unit_files, unit_warnings) =
            prepared_source::unit_layout(paths, &unit_ranges, &preprocessed.source, &analyzed);
        let diagnostics = source_diagnostics::map_diagnostics(
            runtime_report::semantic_warning_diagnostics(
                &preprocessed.source,
                &[unit_warnings.as_slice(), analyzed.warnings.as_slice()].concat(),
                &preprocessed,
            ),
            &preprocessed,
            pp.dependency_documents(),
        );
        Ok(PreparedRuntimeSource {
            source_map: prepared_diagnostics::PreparedSourceMap::new(&preprocessed, |path| {
                pp.dependency_documents()
                    .iter()
                    .find(|document| document.logical_path == path)
                    .map(|document| document.source.as_str())
            }),
            diagnostics,
            unit_files,
            source_package,
            replay_module: None,
            replay_configuration: None,
            source: preprocessed.source,
            analyzed,
            dependencies,
            missing_headers: provider.missing_headers(),
            compiler_options: self.options.clone(),
            metrics: measurements.finish(),
            replay_origins: Default::default(),
        })
    }

    fn compile_prepared_runtime_with_control(
        &self,
        prepared: &PreparedRuntimeSource,
        module_name: Option<&str>,
        configuration: Option<&ConnectionConfiguration>,
        control: &dyn PipelineControl,
    ) -> CompileResult<CompiledRuntimeFile> {
        compile_stack::run(prepared.preprocessed_source(), || {
            self.compile_prepared_runtime_inline(prepared, module_name, configuration, control)
        })
    }

    fn compile_prepared_runtime_inline(
        &self,
        prepared: &PreparedRuntimeSource,
        module_name: Option<&str>,
        configuration: Option<&ConnectionConfiguration>,
        control: &dyn PipelineControl,
    ) -> CompileResult<CompiledRuntimeFile> {
        let mut measurements =
            metrics::MetricsRecorder::with_control(prepared.source.len(), control);
        *measurements.metrics_mut() = prepared.metrics.clone();
        measurements.checkpoint(PipelinePhase::BytecodeGeneration)?;
        // External libraries may add helper modules. Resolve an implicit root
        // against the device closure before those helpers enter its namespace.
        let resolved_module = prepared.resolved_module(module_name)?;
        let selected = prepared.analysis_for_module(resolved_module, &mut measurements)?;
        let module_name = Some(resolved_module);
        let analyzed = match configuration {
            Some(configuration) => std::borrow::Cow::Owned(configuration.apply(
                &prepared.source,
                &selected,
                &mut measurements,
            )?),
            None => selected,
        };
        let executable = self.select_executable_module(&analyzed, module_name)?;
        let source_digest = canonical_ir::StableDigest::from_text(&prepared.source).as_hex();
        measurements.checkpoint(PipelinePhase::BytecodeGeneration)?;
        let phase_started = web_time::Instant::now();
        // The same `enable_ams` branch the in-memory runtime entry takes. It
        // used to be missing here, so a caller that opted in to mixed
        // compilation got it for a source string and not for a file — and the
        // engine's `.VERILOGA` cache reads files. Both entries produce a
        // `RuntimeCompileReport`-shaped pair whose canonical half carries the
        // discrete plan, so both have to lower the analog half the same way or
        // the option means two different things depending on where the source
        // came from.
        let generator = CodeGenerator::new();
        let model = if self.options.enable_ams {
            generator.generate_mixed_analog_half_with_source_digest(
                &executable,
                source_digest,
                measurements.control(),
            )?
        } else {
            generator.generate_analyzed_module_with_source_digest(
                &executable,
                source_digest,
                measurements.control(),
            )?
        };
        measurements.record(PipelinePhase::BytecodeGeneration, phase_started.elapsed());
        let canonical_ir = self.build_canonical_ir_artifact_from_module(
            &prepared.source_package,
            &prepared.source,
            &analyzed,
            &executable,
            &mut measurements,
            Some(&prepared.source_map),
            Some(&prepared.replay_origins),
        )?;
        let mut model = model;
        model.limexp = analyzed.limexp;
        Self::finish_runtime_model(
            &mut model,
            &executable,
            &canonical_ir,
            &prepared.source_package,
            &prepared.source,
            Some(&prepared.source_map),
            &mut measurements,
        )?;

        let mut diagnostics = prepared.diagnostics.clone();
        let source_warnings: Vec<_> = executable
            .elaboration_warnings
            .iter()
            .filter(|warning| configuration.is_none() || warning.span.source.raw() != 1)
            .cloned()
            .collect();
        diagnostics.extend(
            prepared
                .source_map
                .warnings(&prepared.source, &source_warnings),
        );
        if let Some(configuration) = configuration {
            for warning in analyzed
                .warnings
                .iter()
                .chain(&executable.elaboration_warnings)
                .filter(|warning| warning.span.source.raw() == 1)
            {
                diagnostics.extend(
                    runtime_report::semantic_warning_diagnostics(
                        configuration.library().preprocessed_source(),
                        std::slice::from_ref(warning),
                        &runtime_report::ExpandedLines(
                            configuration.library().preprocessed_source(),
                        ),
                    )
                    .into_iter()
                    .map(|diagnostic| {
                        connection_configuration::library_diagnostic(configuration, diagnostic)
                    }),
                );
            }
        }
        Ok(CompiledRuntimeFile {
            diagnostics,
            model,
            canonical_ir,
            dependencies: prepared
                .dependencies
                .iter()
                .map(|entry| entry.path.clone())
                .collect(),
            source_dependencies: prepared.dependencies.clone(),
            metrics: measurements.finish(),
        })
    }
}

impl Default for VerilogACompiler {
    fn default() -> Self {
        Self::new(CompilerOptions::default())
    }
}
