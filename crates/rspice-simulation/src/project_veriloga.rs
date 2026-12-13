//! Project source compilation with typed failures for host diagnostic adapters.

use rspice_core::veriloga_store::{
    CompiledModuleKey, StoredModule, remembered_compiled_module, store_compiled_module,
    stored_compiled_module,
};
use rspice_design::project_sources::ProjectSourceBundle;
use rspice_veriloga::canonical_ir::digital::DigitalDelaySelect;
use rspice_veriloga::{
    ExternalCell, NoPipelineControl, PipelineControl, RuntimeCompileReport,
    RuntimeQualificationOptions, VerilogACompiler,
};
use sha2::{Digest as _, Sha256};
use std::sync::Arc;

use crate::veriloga::{PreparedRuntimeError, PreparedVerilogARuntime, PreparedVerilogARuntimeSet};

pub mod build_profile;
pub mod compile_service;
pub mod diagnostics;
pub mod external_runtimes;
pub mod live_check;
pub mod preparation;
pub mod receipt;
pub mod worker;

/// Compilation failures before projection into editor or worker diagnostics.
#[derive(Debug)]
pub enum ProjectVerilogACompileError {
    BuildProfile(String),
    SourceClosure(String),
    RootModuleRequired,
    Compile(Box<rspice_veriloga::CompileError>),
    Virtual(Box<rspice_veriloga::VirtualRuntimeCompileFailure>),
}

/// Compile the selected source closure using its authored build policy,
/// offering the design `cells` as leaves
/// (`rspice_veriloga::CompilerOptions::external_cells`) and keeping the
/// `delay_select` value of each min:typ:max expression
/// (`rspice_veriloga::CompilerOptions::delay_select`): the cells and the
/// selection of the deck that runs it.
pub fn compile_project_bundle_source_against(
    bundle: &ProjectSourceBundle,
    selected_module: Option<&str>,
    cells: Option<&[ExternalCell]>,
    delay_select: DigitalDelaySelect,
) -> Result<Box<RuntimeCompileReport>, ProjectVerilogACompileError> {
    compile_project_bundle_source_with_control(
        bundle,
        selected_module,
        cells,
        delay_select,
        &NoPipelineControl,
    )
}

/// As [`compile_project_bundle_source_against`], and stopped between its
/// steps by `control`.
///
/// The module compiled is filed in the compiled-module store, so the run
/// that follows compiles nothing. A compile that asks for no product beyond
/// what a run executes reads a module the store already holds back from it.
pub fn compile_project_bundle_source_with_control(
    bundle: &ProjectSourceBundle,
    selected_module: Option<&str>,
    cells: Option<&[ExternalCell]>,
    delay_select: DigitalDelaySelect,
    control: &dyn PipelineControl,
) -> Result<Box<RuntimeCompileReport>, ProjectVerilogACompileError> {
    let compile = ProjectCompile::of(bundle, selected_module, cells, delay_select)?;
    let qualifications = compile.profile.qualification_options();
    let memory = compiled_module_memory();
    if qualifications == RuntimeQualificationOptions::NONE
        && !control.is_cancelled()
        && let Some(stored) = stored_compiled_module(compile.key, cells, memory)
        && let Ok(report) = stored.report()
    {
        return successful_compile_outcome(report, &compile.profile);
    }
    let report = compile.compile(qualifications, control)?;
    build_profile::validate_profile_cell_bindings(
        &report.specialist,
        report.abi.module_name.as_str(),
        &compile.profile,
    )
    .map_err(ProjectVerilogACompileError::BuildProfile)?;
    if let Err(error) = store_compiled_module(compile.key, cells, &report, memory) {
        log::debug!("{error}");
    }
    Ok(Box::new(report))
}

fn successful_compile_outcome(
    report: RuntimeCompileReport,
    profile: &build_profile::VerilogABuildProfile,
) -> Result<Box<RuntimeCompileReport>, ProjectVerilogACompileError> {
    build_profile::validate_profile_cell_bindings(
        &report.specialist,
        report.abi.module_name.as_str(),
        profile,
    )
    .map_err(ProjectVerilogACompileError::BuildProfile)?;
    Ok(Box::new(report))
}

/// The memory this session's compiled Verilog-A modules may keep: the share
/// of the machine the shared caches keep.
pub(crate) fn compiled_module_memory() -> usize {
    crate::execution::run_memory::deck_limits(crate::execution::run_memory::machine_memory())
        .max_shared_cache_bytes
}

/// One compile of a project source, resolved through its build profile:
/// what it compiles, and what the compiled-module store files it under.
struct ProjectCompile {
    profile: build_profile::VerilogABuildProfile,
    options: rspice_veriloga::CompilerOptions,
    subject: CompileSubject,
    key: CompiledModuleKey,
}

enum CompileSubject {
    /// A module of the bundle's closure, read through its build profile.
    Module {
        bundle: rspice_veriloga::VirtualSourceBundle,
        module_name: String,
    },
    /// The root alone, whose one module the compiler selects.
    Root { source: String },
}

impl ProjectCompile {
    /// The compile of `selected_module` of `bundle`, or of the module its
    /// build profile names, or of the root's one module when it names none,
    /// offering the design `cells` and keeping `delay_select`.
    fn of(
        bundle: &ProjectSourceBundle,
        selected_module: Option<&str>,
        cells: Option<&[ExternalCell]>,
        delay_select: DigitalDelaySelect,
    ) -> Result<Self, ProjectVerilogACompileError> {
        let resolved = build_profile::resolve_veriloga_build_profile(bundle)
            .map_err(ProjectVerilogACompileError::BuildProfile)?;
        let options = rspice_veriloga::CompilerOptions {
            external_cells: cells.map(<[_]>::to_vec),
            delay_select,
            ..resolved.profile.compiler_options()
        };
        let selected_module = selected_module.map(str::to_owned).or_else(|| {
            match resolved.profile.entry_modules.as_slice() {
                [module] => Some(module.clone()),
                _ => None,
            }
        });
        if let Some(module_name) = selected_module.as_deref() {
            resolved
                .profile
                .validate_selected_module(module_name)
                .map_err(ProjectVerilogACompileError::BuildProfile)?;
            let virtual_bundle =
                build_profile::project_bundle_as_virtual_with_profile(bundle, &resolved.profile)
                    .map_err(ProjectVerilogACompileError::SourceClosure)?;
            // The files a compile reads are the preprocessor's to say, and it
            // says so without parsing a module.
            let closure = VerilogACompiler::new(options.clone())
                .virtual_source_closure(&virtual_bundle, project_virtual_compile_limits())
                .map_err(|failure| ProjectVerilogACompileError::Virtual(Box::new(failure)))?;
            let key = CompiledModuleKey::new(
                virtual_bundle.root_path(),
                closure
                    .dependency_closure
                    .iter()
                    .map(|document| (document.logical_path.as_str(), document.source.as_str())),
                virtual_bundle.include_paths(),
                module_name,
                &options,
            );
            return Ok(Self {
                profile: resolved.profile,
                options,
                subject: CompileSubject::Module {
                    bundle: virtual_bundle,
                    module_name: module_name.to_owned(),
                },
                key,
            });
        }
        let has_source_dependencies = bundle
            .files()
            .iter()
            .any(|file| !bundle.is_build_profile(file.logical_path()));
        if has_source_dependencies || resolved.profile.entry_modules.len() > 1 {
            return Err(ProjectVerilogACompileError::RootModuleRequired);
        }
        let root = bundle.root();
        // No module is named: the compiler's own selection, which no
        // module name can spell.
        let key = CompiledModuleKey::new(
            root.logical_path(),
            [(root.logical_path(), root.content())],
            &[],
            "",
            &options,
        );
        Ok(Self {
            profile: resolved.profile,
            options,
            subject: CompileSubject::Root {
                source: root.content().to_owned(),
            },
            key,
        })
    }

    /// Compile it, building `qualifications` beside what a run executes.
    fn compile(
        &self,
        qualifications: RuntimeQualificationOptions,
        control: &dyn PipelineControl,
    ) -> Result<RuntimeCompileReport, ProjectVerilogACompileError> {
        let compiler = VerilogACompiler::new(self.options.clone());
        match &self.subject {
            CompileSubject::Module {
                bundle,
                module_name,
            } => compiler
                .prepare_virtual_runtime_source_with_control(
                    bundle,
                    project_virtual_compile_limits(),
                    control,
                )
                .and_then(|prepared| {
                    prepared.compile_runtime_with_qualifications_and_control(
                        module_name,
                        qualifications,
                        control,
                    )
                })
                .map_err(|failure| ProjectVerilogACompileError::Virtual(Box::new(failure)))
                .and_then(|compilation| {
                    compilation
                        .validate_integrity()
                        .map_err(|error| {
                            ProjectVerilogACompileError::SourceClosure(format!(
                                "Compiled Verilog-A bundle is invalid: {error}"
                            ))
                        })
                        .map(|()| compilation.runtime)
                }),
            CompileSubject::Root { source } => compiler
                .compile_runtime_with_qualifications_and_control(
                    source,
                    None,
                    qualifications,
                    control,
                )
                .map_err(|error| ProjectVerilogACompileError::Compile(Box::new(error))),
        }
    }

    /// The module as a run executes it: from the store when it holds it,
    /// else compiled with nothing a run does not execute, and filed there.
    fn run_module(&self) -> Result<Arc<StoredModule>, ProjectVerilogACompileError> {
        let cells = self.options.external_cells.as_deref();
        let module = match remembered_compiled_module(self.key, cells) {
            Some(module) => module,
            None => {
                crate::veriloga::thread_compiles::record(self.module_label());
                let memory = compiled_module_memory();
                match stored_compiled_module(self.key, cells, memory) {
                    Some(module) => module,
                    None => {
                        let report =
                            self.compile(RuntimeQualificationOptions::NONE, &NoPipelineControl)?;
                        store_compiled_module(self.key, cells, &report, memory)
                            .map_err(ProjectVerilogACompileError::SourceClosure)?
                    }
                }
            }
        };
        build_profile::validate_profile_cell_bindings(
            module.specialist(),
            module.abi().module_name.as_str(),
            &self.profile,
        )
        .map_err(ProjectVerilogACompileError::BuildProfile)?;
        Ok(module)
    }

    fn module_label(&self) -> &str {
        match &self.subject {
            CompileSubject::Module { module_name, .. } => module_name,
            CompileSubject::Root { .. } => "",
        }
    }
}

/// The files a compile of `module_name` of `bundle` reads and the includes
/// that reach them, as [`compile_project_virtual_runtime`]'s compilation
/// names them, read through the build profile by the preprocessor alone: no
/// module is parsed or elaborated, so this is cheap and cannot be held by a
/// constant function.
pub fn project_bundle_source_closure(
    bundle: &rspice_design::project_sources::ProjectSourceBundle,
    module_name: &str,
) -> Result<rspice_veriloga::VirtualSourceClosure, PreparedRuntimeError> {
    let resolved = build_profile::resolve_veriloga_build_profile(bundle)
        .map_err(PreparedRuntimeError::SourceIdentity)?;
    resolved
        .profile
        .validate_selected_module(module_name)
        .map_err(PreparedRuntimeError::SourceIdentity)?;
    let virtual_bundle =
        build_profile::project_bundle_as_virtual_with_profile(bundle, &resolved.profile)
            .map_err(PreparedRuntimeError::SourceBundle)?;
    rspice_veriloga::VerilogACompiler::new(resolved.profile.compiler_options())
        .virtual_source_closure(&virtual_bundle, project_virtual_compile_limits())
        .map_err(|error| {
            PreparedRuntimeError::Compile(format!(
                "Could not read the Verilog-A files of module '{module_name}' from project \
                 bundle {}: {error}",
                bundle.id(),
            ))
        })
}

/// Compile `module_name` of `bundle` as a run compiles it, offering the
/// design `cells` as leaves and keeping the `delay_select` value of each
/// min:typ:max expression: building nothing a run does not execute.
pub fn compile_project_virtual_runtime(
    bundle: &rspice_design::project_sources::ProjectSourceBundle,
    module_name: &str,
    cells: Option<&[ExternalCell]>,
    delay_select: DigitalDelaySelect,
) -> Result<rspice_veriloga::VirtualRuntimeCompilation, PreparedRuntimeError> {
    let resolved = build_profile::resolve_veriloga_build_profile(bundle)
        .map_err(PreparedRuntimeError::SourceIdentity)?;
    resolved
        .profile
        .validate_selected_module(module_name)
        .map_err(PreparedRuntimeError::SourceIdentity)?;
    let virtual_bundle =
        build_profile::project_bundle_as_virtual_with_profile(bundle, &resolved.profile)
            .map_err(PreparedRuntimeError::SourceBundle)?;
    rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions {
        external_cells: cells.map(<[_]>::to_vec),
        delay_select,
        ..resolved.profile.compiler_options()
    })
    .compile_virtual_runtime_diagnosed_with_qualifications(
        &virtual_bundle,
        module_name,
        project_virtual_compile_limits(),
        RuntimeQualificationOptions::NONE,
    )
    .map_err(|error| {
        PreparedRuntimeError::Compile(format!(
            "Could not compile Verilog-A module '{module_name}': {error}"
        ))
    })
}

/// The runtime of `module_name` of `bundle` for a deck offering `cells` and
/// selecting `delay_select`, from the compiled-module store when it holds
/// the module, else compiled as a run compiles it and filed there.
pub fn compile_project_source_bundle_runtime(
    project_id: rspice_vocabulary::product::ProjectId,
    bundle: &rspice_design::project_sources::ProjectSourceBundle,
    module_name: &str,
    cells: Option<&[ExternalCell]>,
    delay_select: DigitalDelaySelect,
) -> Result<PreparedVerilogARuntime, PreparedRuntimeError> {
    project_source_bundle_runtime(project_id, bundle, module_name, cells, delay_select)
        .map(|(runtime, _)| runtime)
}

/// [`compile_project_source_bundle_runtime`], with the stored module the
/// runtime was made from.
pub(crate) fn project_source_bundle_runtime(
    project_id: rspice_vocabulary::product::ProjectId,
    bundle: &rspice_design::project_sources::ProjectSourceBundle,
    module_name: &str,
    cells: Option<&[ExternalCell]>,
    delay_select: DigitalDelaySelect,
) -> Result<(PreparedVerilogARuntime, Arc<StoredModule>), PreparedRuntimeError> {
    let source_key = rspice_design::project_sources::project_veriloga_bundle_source_key(
        project_id,
        bundle,
        module_name,
    )
    .map_err(|error| PreparedRuntimeError::SourceIdentity(error.to_string()))?;
    let netlist_alias =
        rspice_design::project_sources::project_veriloga_bundle_alias(bundle, module_name)
            .map_err(|error| PreparedRuntimeError::SourceIdentity(error.to_string()))?;
    let module = ProjectCompile::of(bundle, Some(module_name), cells, delay_select)
        .and_then(|compile| compile.run_module())
        .map_err(|error| match error {
            ProjectVerilogACompileError::BuildProfile(detail) => {
                PreparedRuntimeError::SourceIdentity(detail)
            }
            ProjectVerilogACompileError::SourceClosure(detail) => {
                PreparedRuntimeError::SourceBundle(detail)
            }
            // A compile told its module never asks for one.
            ProjectVerilogACompileError::RootModuleRequired => PreparedRuntimeError::SourceIdentity(
                "Select the root module before compiling this multi-file Verilog-A bundle."
                    .to_owned(),
            ),
            ProjectVerilogACompileError::Compile(error) => PreparedRuntimeError::Compile(format!(
                "Could not compile Verilog-A module '{module_name}' from project bundle {}: {error}",
                bundle.id(),
            )),
            ProjectVerilogACompileError::Virtual(error) => PreparedRuntimeError::Compile(format!(
                "Could not compile Verilog-A module '{module_name}' from project bundle {}: {error}",
                bundle.id(),
            )),
        })?;
    let runtime = PreparedVerilogARuntime::from_stored(
        source_key,
        bundle.closure_digest(),
        netlist_alias,
        &module,
        cells,
        delay_select,
    )?;
    Ok((runtime, module))
}

/// The runtime of the module a project bundle's compile selects (as
/// [`compile_project_bundle_source_against`] selects it, with no module
/// named) for a deck offering `cells` and selecting `delay_select`, under
/// the module's own name: from the compiled-module store when it holds the
/// module, else compiled as a run compiles it and filed there.
pub(crate) fn project_bundle_runtime(
    project_id: rspice_vocabulary::product::ProjectId,
    bundle: &ProjectSourceBundle,
    cells: &[ExternalCell],
    delay_select: DigitalDelaySelect,
) -> Result<PreparedVerilogARuntime, ProjectVerilogACompileError> {
    let module = ProjectCompile::of(bundle, None, Some(cells), delay_select)?.run_module()?;
    let module_name = module.abi().module_name.to_string();
    let source_key = rspice_design::project_sources::project_veriloga_bundle_source_key(
        project_id,
        bundle,
        &module_name,
    )
    .map_err(|error| ProjectVerilogACompileError::SourceClosure(error.to_string()))?;
    PreparedVerilogARuntime::from_stored(
        source_key,
        bundle.closure_digest(),
        module_name,
        &module,
        Some(cells),
        delay_select,
    )
    .map_err(|error| ProjectVerilogACompileError::SourceClosure(error.to_string()))
}

pub fn project_virtual_compile_limits() -> rspice_veriloga::VirtualCompileLimits {
    rspice_veriloga::VirtualCompileLimits {
        max_files: rspice_design::project_sources::MAX_PROJECT_SOURCE_FILES,
        max_path_bytes: rspice_design::project_sources::MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES,
        max_file_bytes: rspice_design::project_sources::MAX_PROJECT_CODE_SOURCE_BYTES,
        max_total_source_bytes: rspice_design::project_sources::MAX_PROJECT_SOURCE_BUNDLE_BYTES,
        max_include_depth: rspice_design::project_sources::MAX_PROJECT_SOURCE_DEPENDENCY_DEPTH,
        // Macro expansion is intentionally bounded separately from retained
        // source bytes. Keep this identical to the prepared-runtime path so a
        // bundle accepted by the editor cannot be rejected only at execution.
        max_expanded_bytes: rspice_design::project_sources::MAX_PROJECT_SOURCE_BUNDLE_BYTES
            .saturating_mul(2),
        ..rspice_veriloga::VirtualCompileLimits::default()
    }
}

/// Exact project-owned Verilog-A closure captured when compilation starts.
///
/// Unlike automation's single-document token, this identity includes the
/// stable bundle owner and the digest of every file in its sealed dependency
/// closure. A result can therefore never cross-publish between two cell views
/// that happen to contain identical root text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerilogASourceOperationToken {
    pub project_id: rspice_vocabulary::product::ProjectId,
    pub bundle_id: rspice_design::project_sources::ProjectSourceId,
    pub revision: u64,
    pub closure_digest: rspice_vocabulary::product::ContentDigest,
    /// Exact explicit module selection requested by a cell-view contract.
    /// `None` keeps the project-wide source's compiler-selected module mode.
    pub requested_module_digest: Option<rspice_vocabulary::product::ContentDigest>,
}

impl VerilogASourceOperationToken {
    pub fn capture(
        project_id: rspice_vocabulary::product::ProjectId,
        bundle: &ProjectSourceBundle,
        selected_module: Option<&str>,
    ) -> Self {
        Self {
            project_id,
            bundle_id: bundle.id(),
            revision: bundle.revision().get(),
            closure_digest: bundle.closure_digest(),
            requested_module_digest: selected_module.map(veriloga_selected_module_digest),
        }
    }
}

/// Bind a compile report only after checking its current project source token.
#[expect(
    clippy::too_many_arguments,
    reason = "the source, its token and the report are checked against each other, and the \
              cells and selection the report was compiled under are sealed with it"
)]
pub fn prepare_project_runtime(
    project_id: rspice_vocabulary::product::ProjectId,
    bundle: &rspice_design::project_sources::ProjectSourceBundle,
    token: &VerilogASourceOperationToken,
    module_name: &str,
    report: &rspice_veriloga::RuntimeCompileReport,
    netlist_alias: impl Into<String>,
    // The cells `report` was compiled against, and the selection under.
    cells: Option<&[ExternalCell]>,
    delay_select: DigitalDelaySelect,
) -> Result<PreparedVerilogARuntime, PreparedRuntimeError> {
    if token.project_id != project_id
        || token.bundle_id != bundle.id()
        || token.revision != bundle.revision().get()
        || token.closure_digest != bundle.closure_digest()
        || token
            .requested_module_digest
            .is_some_and(|expected| expected != veriloga_selected_module_digest(module_name))
    {
        return Err(PreparedRuntimeError::SourceIdentity(
            "The retained Verilog-A runtime does not identify the exact current project source"
                .to_owned(),
        ));
    }
    let source_key = rspice_design::project_sources::project_veriloga_bundle_source_key(
        project_id,
        bundle,
        module_name,
    )
    .map_err(|error| PreparedRuntimeError::SourceIdentity(error.to_string()))?;
    PreparedVerilogARuntime::seal(
        source_key,
        bundle.closure_digest(),
        module_name,
        netlist_alias.into(),
        report,
        cells,
        delay_select,
    )
}

pub fn veriloga_selected_module_digest(
    module_name: &str,
) -> rspice_vocabulary::product::ContentDigest {
    let mut hasher = Sha256::new();
    let domain = b"rspice.veriloga-selected-module/v1";
    hasher.update((domain.len() as u64).to_be_bytes());
    hasher.update(domain);
    hasher.update((module_name.len() as u64).to_be_bytes());
    hasher.update(module_name.as_bytes());
    rspice_vocabulary::product::ContentDigest::from_bytes(hasher.finalize().into())
}

pub fn compile_model_library_source_runtimes(
    authority: &crate::model_sources::SealedModelLibraryVerilogAAuthority,
) -> Result<PreparedVerilogARuntimeSet, PreparedRuntimeError> {
    crate::veriloga::compile_model_library_source_runtimes(
        authority,
        model_library_virtual_compile_limits(),
    )
}

/// [`crate::veriloga::model_library_source_names`], under the limits
/// [`compile_model_library_source_runtimes`] compiles within.
pub fn model_library_source_names(
    authority: &crate::model_sources::SealedModelLibraryVerilogAAuthority,
) -> Result<
    (
        Vec<crate::veriloga::VerilogASourceName>,
        Vec<crate::veriloga::VerilogASourceName>,
    ),
    PreparedRuntimeError,
> {
    crate::veriloga::model_library_source_names(authority, model_library_virtual_compile_limits())
}

fn model_library_virtual_compile_limits() -> rspice_veriloga::VirtualCompileLimits {
    rspice_veriloga::VirtualCompileLimits {
        max_files: rspice_design::project_sources::MAX_PROJECT_SOURCE_FILES,
        max_path_bytes: rspice_design::project_sources::MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES,
        max_file_bytes: rspice_design::project_sources::MAX_PROJECT_CODE_SOURCE_BYTES,
        max_total_source_bytes: rspice_design::project_sources::MAX_PROJECT_SOURCE_BUNDLE_BYTES,
        max_include_depth: rspice_design::project_sources::MAX_PROJECT_SOURCE_DEPENDENCY_DEPTH,
        max_expanded_bytes: rspice_design::project_sources::MAX_PROJECT_SOURCE_BUNDLE_BYTES
            .saturating_mul(2),
        max_module_name_bytes: 128,
    }
}
