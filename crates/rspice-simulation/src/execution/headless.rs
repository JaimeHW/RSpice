//! Capture literal circuit sources and prepare an explicit headless task graph.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rspice_core::abort_signal::AbortSignal;
use rspice_core::netlist::{
    IncludeProcessor, NetlistParseOptions, ParseError, ParseWithAbortError,
    ResolvedIncludeDependency, SealedSourceBundle, SealedSourceEdge, StatisticalParamMode,
};
use rspice_core::{ResourceKind, ResourceLimitError, ResourceLimits};
use rspice_simulation_contract::saved_output::SavedOutput;
use rspice_vocabulary::product::ObjectRevision;

use super::{
    ExecutionTargetCapabilities, HeadlessTaskRequest, PreparedRunSnapshot, PreparedTask,
    RunSourceReceipt, SavePolicy, SimulationRunIntent, SnapshotParts, TaskSourcePolicy,
    TouchstoneExportPolicy,
};
use crate::data_files::PreparedDataFiles;
use crate::error::ServiceRunError;
use crate::execution_identity::{manual_source_receipt_digest, sealed_dependency_closure_digest};
use crate::measurement_references::PreparedMeasurementReferences;
#[cfg(not(target_arch = "wasm32"))]
use crate::netlist_preparation::IncludeSearchChain;
use crate::netlist_preparation::{
    STARTS_PROGRAMS, reject_deferred_external_sources_for_host,
    validated_parsed_hierarchy_with_limits_and_abort,
};
use crate::preparation::{PreparationError, PreparationStage};
use crate::veriloga::PreparedVerilogARuntimeSet;

/// Where preparation may resolve include/library contents. Workers always
/// receive the captured closure, never this resolver or a host source path.
#[derive(Debug, Clone)]
pub enum HeadlessSourceResolver {
    /// Resolve only through the supplied portable source bundle.
    Sealed(SealedSourceBundle),
    /// Read native dependencies once during preparation. Relative search paths
    /// are interpreted against the root circuit's directory.
    #[cfg(not(target_arch = "wasm32"))]
    Native { include_search_paths: Vec<PathBuf> },
}

/// Inputs for a headless run over circuit text and explicit analysis requests.
///
/// The circuit may contain models, options, measurements and save directives.
/// Analysis cards and control scripts belong to their own authored-deck route;
/// they are rejected here so a study cannot accidentally execute or inherit a
/// second, conflicting analysis plan. No editor or fabricated schematic is used.
pub struct HeadlessRunInput<'a> {
    pub source: &'a str,
    pub origin: &'a Path,
    pub resolver: HeadlessSourceResolver,
    pub source_revision: ObjectRevision,
    pub tasks: Vec<HeadlessTaskRequest>,
    pub reference_temperature_celsius: f64,
    pub veriloga_runtimes: PreparedVerilogARuntimeSet,
    /// The sealed directive for each HDL source line an included file
    /// writes, by that file's canonical path and the line's 1-based number
    /// there ([`crate::netlist_preparation::SealedDeckHdl::included`]). The
    /// expansion writes each in place of its line, as the prepared
    /// manual-deck route does, so the line names its sealed runtime.
    pub included_hdl_lines: BTreeMap<(PathBuf, usize), String>,
    /// Whether the host the run is prepared for starts the program a
    /// `d_process` instance names. The browser worker does not, so a run
    /// prepared here for it refuses each such instance by name, as the
    /// browser does; by default, whether this host does.
    pub starts_programs: bool,
    pub measurement_references: PreparedMeasurementReferences,
    pub saved_outputs: Vec<SavedOutput>,
    pub save_policy: SavePolicy,
    pub touchstone_export: TouchstoneExportPolicy,
    /// Input expansion/parsing and graph limits. Execution policy is a separate
    /// contract; this field does not claim to configure a worker's solver limits.
    pub preparation_limits: ResourceLimits,
    /// Solver and materialized-data limits carried into each worker.
    pub execution_limits: ResourceLimits,
}

impl<'a> HeadlessRunInput<'a> {
    /// Start with a self-contained circuit and the shared nominal environment.
    /// An include requires an explicit sealed bundle or native resolver.
    pub fn new(source: &'a str, origin: &'a Path, tasks: Vec<HeadlessTaskRequest>) -> Self {
        Self {
            source,
            origin,
            resolver: HeadlessSourceResolver::Sealed(SealedSourceBundle::default()),
            source_revision: ObjectRevision::INITIAL,
            tasks,
            reference_temperature_celsius: 27.0,
            veriloga_runtimes: PreparedVerilogARuntimeSet::default(),
            included_hdl_lines: BTreeMap::new(),
            starts_programs: STARTS_PROGRAMS,
            measurement_references: PreparedMeasurementReferences::default(),
            saved_outputs: Vec::new(),
            save_policy: SavePolicy::RetainEngineProducedResults,
            touchstone_export: TouchstoneExportPolicy::disabled(),
            preparation_limits: ResourceLimits::default(),
            execution_limits: ResourceLimits::default(),
        }
    }
}

/// Headless preparation retains parser locations and typed abort/budget failures.
#[derive(Debug, thiserror::Error)]
pub enum HeadlessPreparationError {
    #[error("Headless preparation aborted")]
    Aborted,
    #[error(transparent)]
    ResourceLimit(#[from] ResourceLimitError),
    #[error(transparent)]
    Parse(ParseError),
    #[error("{0}")]
    Preparation(PreparationError),
    #[error(transparent)]
    TaskGraph(ServiceRunError),
}

impl From<PreparationError> for HeadlessPreparationError {
    fn from(error: PreparationError) -> Self {
        if error.is_aborted() {
            Self::Aborted
        } else if let Some(limit) = error.resource_limit() {
            Self::ResourceLimit(*limit)
        } else {
            Self::Preparation(error)
        }
    }
}

impl From<ParseWithAbortError> for HeadlessPreparationError {
    fn from(error: ParseWithAbortError) -> Self {
        match error {
            ParseWithAbortError::Aborted => Self::Aborted,
            ParseWithAbortError::Parse(ParseError::ResourceLimit(error)) => {
                Self::ResourceLimit(error)
            }
            ParseWithAbortError::Parse(error) => Self::Parse(error),
        }
    }
}

impl From<ParseError> for HeadlessPreparationError {
    fn from(error: ParseError) -> Self {
        Self::from(ParseWithAbortError::Parse(error))
    }
}

impl From<ServiceRunError> for HeadlessPreparationError {
    fn from(error: ServiceRunError) -> Self {
        match error {
            ServiceRunError::Aborted => Self::Aborted,
            ServiceRunError::ResourceLimit(error) => Self::ResourceLimit(error),
            other => Self::TaskGraph(other),
        }
    }
}

/// Capture sources, bind tasks and validate the same immutable snapshot used
/// by application dispatch. The result still needs one-use authorization.
pub fn prepare_headless_run(
    input: HeadlessRunInput<'_>,
    abort: &dyn AbortSignal,
) -> Result<PreparedRunSnapshot, HeadlessPreparationError> {
    prepare_headless_run_with_search_policy(input, false, abort)
}

/// Prepare a native study using the declaring file's directory and the
/// study's explicit include roots only. The existing entry point retains
/// normal resolver behavior. Sealed sources never consult host paths.
pub fn prepare_headless_run_with_search_policy(
    input: HeadlessRunInput<'_>,
    explicit_search_paths_only: bool,
    abort: &dyn AbortSignal,
) -> Result<PreparedRunSnapshot, HeadlessPreparationError> {
    prepare_headless_run_with_circuit(input, explicit_search_paths_only, abort)
        .map(|(snapshot, _)| snapshot)
}

/// Retain the exact parsed circuit long enough for an axis host to validate
/// bindings and enumerate required checks. Reopening paths at that point
/// could admit a different circuit than the one the snapshot actually seals.
pub fn prepare_headless_run_with_circuit(
    input: HeadlessRunInput<'_>,
    explicit_search_paths_only: bool,
    abort: &dyn AbortSignal,
) -> Result<(PreparedRunSnapshot, rspice_core::Netlist), HeadlessPreparationError> {
    check_abort(abort)?;
    let limits = input.preparation_limits;
    if input.source.len() > limits.max_netlist_bytes {
        return Err(ResourceLimitError {
            resource: ResourceKind::NetlistBytes,
            requested: input.source.len(),
            limit: limits.max_netlist_bytes,
        }
        .into());
    }
    if input.source.trim().is_empty() {
        return Err(source_error("Headless circuit source is empty"));
    }
    if !input.reference_temperature_celsius.is_finite()
        || input.reference_temperature_celsius <= -273.15
    {
        return Err(source_error(
            "Reference temperature must be finite and above absolute zero",
        ));
    }
    #[cfg(not(target_arch = "wasm32"))]
    let reads_files = matches!(input.resolver, HeadlessSourceResolver::Native { .. });
    #[cfg(target_arch = "wasm32")]
    let reads_files = false;
    let (origin, mut processor) = source_processor(input.origin, input.resolver)?;
    processor = processor
        .with_explicit_search(explicit_search_paths_only)
        .with_resource_limits(limits);
    let included = &input.included_hdl_lines;
    let (expanded, source_lines) = processor.expand_content_rewriting_with_line_map_and_abort(
        input.source,
        &origin,
        &mut |location, _| crate::netlist_preparation::included_hdl_line(included, location),
        abort,
    )?;
    // Kept with the text it maps, to read each task's reported locations
    // back to the included files that wrote them.
    let source_lines =
        super::included_line_map(source_lines).map(|lines| (lines, expanded.clone()));
    let sealed_source_dependencies = processor.resolved_dependencies().to_vec();
    // A `d_process` program starts from the root deck's directory, as the
    // CLI starts it. A sealed bundle has no directory to start one from.
    let expanded = crate::netlist_preparation::resolve_process_programs(
        expanded,
        if reads_files { origin.parent() } else { None },
    );
    check_abort(abort)?;
    // Root admission happened before expansion. The captured closure is now
    // an executable deck governed by the expanded-source budget.
    let mut expanded_limits = limits;
    expanded_limits.max_netlist_bytes = limits.max_expanded_source_bytes;
    // Validate the authored file boundaries and source locations using only
    // captured bytes. Parsing the rendered expansion loses include ownership
    // and can even allow a scope opened in one file to close in another.
    let sources =
        captured_source_bundle(input.source, &origin, &sealed_source_dependencies, abort)?;
    let parsed = rspice_core::Netlist::parse_with_path_and_sealed_sources_and_options_and_abort(
        input.source,
        &origin,
        sources,
        NetlistParseOptions {
            retain_control_script: true,
            statistical_mode: StatisticalParamMode::Nominal,
            resource_limits: expanded_limits,
            ..Default::default()
        },
        abort,
    )?;
    parsed.require_supported_analyses()?;
    if !parsed.analyses.is_empty()
        || !parsed.fft_analyses.is_empty()
        || parsed.lin_analysis.is_some()
        || parsed.control_script.is_some()
    {
        return Err(source_error(
            "Headless explicit studies require circuit-only source; move analysis cards into the task graph and run control scripts through their authored-deck host",
        ));
    }
    // A `.WAVE` file lands beside the root deck; a sealed bundle has no folder to write it to.
    crate::netlist_preparation::wave_files::refuse_unwritable(
        &parsed,
        if reads_files {
            super::preparation::source_directory(Some(&origin))
        } else {
            None
        }
        .as_deref(),
    )?;
    // Reject hierarchy amplification under the caller's policy before any
    // compatibility check can repeat flattening under default limits.
    let flattened =
        validated_parsed_hierarchy_with_limits_and_abort(&parsed, expanded_limits, abort)?;
    super::preparation::reject_unresolved_models_in(&parsed, &flattened)?;
    // Released before the snapshot reads the deck again.
    drop(flattened);
    if let Some(refusal) = crate::netlist_preparation::included_hdl_source_refusal(
        &expanded,
        &sealed_source_dependencies,
        &crate::netlist_preparation::UnreadLines::new(&expanded, expanded_limits),
    ) {
        return Err(refusal.into());
    }
    reject_deferred_external_sources_for_host(
        &expanded,
        &input.veriloga_runtimes,
        &input.measurement_references,
        input.starts_programs,
        expanded_limits,
    )?;
    // The files the deck's code models read, from beside the root deck. A
    // sealed bundle carries no data file, so its deck can name none.
    let data_files = PreparedDataFiles::capture_with_hdl(
        &expanded,
        if reads_files { origin.parent() } else { None },
        [&input.veriloga_runtimes],
        limits,
        abort,
    )?;
    check_abort(abort)?;

    for request in &input.tasks {
        check_abort(abort)?;
        let bytes = expanded
            .len()
            .saturating_add(request.analysis.analysis_line.len());
        if bytes > limits.max_expanded_source_bytes {
            return Err(ResourceLimitError {
                resource: ResourceKind::ExpandedSourceBytes,
                requested: bytes,
                limit: limits.max_expanded_source_bytes,
            }
            .into());
        }
        for (_, line) in
            crate::netlist_preparation::executable_logical_lines(&request.analysis.analysis_line)
        {
            let word = line.split_whitespace().next().unwrap_or_default();
            if [".end", ".control", ".endc", ".alter"]
                .iter()
                .any(|blocked| word.eq_ignore_ascii_case(blocked))
            {
                return Err(source_error(format!(
                    "Analysis {} contains a source/session boundary card: {word}",
                    request.instance_id
                )));
            }
        }
    }

    let read_checkpoint = |name: &str| read_state_checkpoint(&origin, name, reads_files, limits);
    let tasks = super::headless_tasks::prepare_headless_tasks_reading_checkpoints(
        input.tasks,
        input.source_revision,
        limits,
        &read_checkpoint,
        abort,
    )?;
    let tasks =
        super::task_preparation::attach_saved_output_contracts(tasks, &input.saved_outputs)?;
    crate::preparation::validate_prepared_periodic_sources(
        tasks
            .iter()
            .map(|task| (task.label(), &task.queued_analysis().spec)),
        &expanded,
        &input.veriloga_runtimes,
        &data_files,
        input.execution_limits,
    )?;
    let source_digest = crate::sealed_source::manual_executable_source_digest(&expanded);
    let config_digests = tasks
        .iter()
        .map(PreparedTask::config_digest)
        .collect::<Vec<_>>();
    let origin_identity = origin.to_string_lossy().replace('\\', "/");
    let receipt_digest = manual_source_receipt_digest(
        input.source,
        &expanded,
        Some(&origin_identity),
        sealed_dependency_closure_digest(&sealed_source_dependencies),
        &config_digests,
    );
    check_abort(abort)?;
    let snapshot = PreparedRunSnapshot::new_with_preparation_policy(
        SnapshotParts {
            task_source_policy: TaskSourcePolicy::PreparedAnalyses,
            execution_limits: input.execution_limits,
            // Source domain means literal netlist versus schematic generation; it
            // does not identify which frontend supplied the explicit task graph.
            intent: SimulationRunIntent::ManualDeck,
            simulation_plan_id: None,
            project_revision: input.source_revision.get(),
            topology_revision: 0,
            source_digest,
            reference_temperature_celsius: input.reference_temperature_celsius,
            run_set: None,
            tasks,
            executable_netlist: expanded,
            save_policy: input.save_policy,
            model_identities: Vec::new(),
            project_model_sources: Vec::new(),
            specifications: Vec::new(),
            specification_policy: Default::default(),
            project_veriloga_runtimes: input.veriloga_runtimes,
            corner_veriloga_runtimes: Default::default(),
            measurement_references: input.measurement_references,
            data_files,
            hdl_deck_directory: super::preparation::source_directory(Some(input.origin)),
            target: ExecutionTargetCapabilities::current(),
            receipt: RunSourceReceipt::ManualSourceCheck(receipt_digest),
            advisories: parsed
                .diagnostics
                .iter()
                .map(|diagnostic| diagnostic.message.clone())
                .collect(),
            manual_source: Some(input.source.to_owned()),
            cross_probe: None,
            touchstone_export: input.touchstone_export,
            sealed_source_dependencies,
            configuration: None,
        },
        expanded_limits,
        abort,
        &|_| {},
    )?;
    check_abort(abort)?;
    let snapshot = match source_lines {
        Some((lines, expansion)) => snapshot.with_source_lines(&expansion, Some(lines)),
        None => snapshot,
    };
    Ok((snapshot, parsed))
}

fn source_processor(
    origin: &Path,
    resolver: HeadlessSourceResolver,
) -> Result<(PathBuf, IncludeProcessor), HeadlessPreparationError> {
    match resolver {
        HeadlessSourceResolver::Sealed(bundle) => {
            if !rspice_model_library::is_portable_absolute_path(origin) {
                return Err(source_error(
                    "A bundled source needs an absolute, portable root folder",
                ));
            }
            let directory = origin.parent().unwrap_or(origin);
            Ok((
                origin.to_owned(),
                IncludeProcessor::new_sealed(directory, bundle),
            ))
        }
        #[cfg(not(target_arch = "wasm32"))]
        HeadlessSourceResolver::Native {
            include_search_paths,
        } => {
            let origin =
                crate::netlist_preparation::dependencies::absolute_source_identity(origin)?;
            let directory = origin.parent().unwrap_or(&origin);
            let mut processor = IncludeProcessor::new(directory);
            IncludeSearchChain::resolve(&include_search_paths, Some(directory))
                .apply_to(&mut processor);
            Ok((origin, processor))
        }
    }
}

fn captured_source_bundle(
    root_source: &str,
    origin: &Path,
    dependencies: &[ResolvedIncludeDependency],
    abort: &dyn AbortSignal,
) -> Result<SealedSourceBundle, HeadlessPreparationError> {
    let mut sources = BTreeMap::from([(origin.to_path_buf(), root_source.to_owned())]);
    let mut edges = Vec::with_capacity(dependencies.len());
    for dependency in dependencies {
        check_abort(abort)?;
        let path = dependency.resolved_path();
        if let Some(source) = sources.get(path) {
            if source != dependency.source() {
                return Err(source_error(format!(
                    "The file {} changed while it was read",
                    path.display()
                )));
            }
        } else {
            sources.insert(path.to_path_buf(), dependency.source().to_owned());
        }
        // Multiple library sections can share one file. Retain each edge,
        // while supplying that file's complete contents only once.
        edges.push(SealedSourceEdge {
            owner: dependency.owner_path().to_path_buf(),
            requested_path: dependency.requested_path().to_owned(),
            target: path.to_path_buf(),
        });
    }
    check_abort(abort)?;
    Ok(SealedSourceBundle::try_new_with_edges(sources, edges)?)
}

/// The bytes of the checkpoint file a `CHECKPOINT=` card names: one file in
/// the root circuit's directory, as `.OPTIONS RESTART FILE=` names one, read
/// once here so the worker receives the state sealed with its task. A sealed
/// source bundle carries circuit text only, so its caller seals the state
/// with the request instead.
fn read_state_checkpoint(
    origin: &Path,
    name: &str,
    reads_files: bool,
    limits: ResourceLimits,
) -> Result<Vec<u8>, String> {
    if !reads_files {
        return Err(format!(
            "its checkpoint file {name} is not in the sealed source bundle, which carries \
             circuit text only; seal the state with the request"
        ));
    }
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':'])
        || name.trim() != name
    {
        return Err(format!(
            "its checkpoint file '{name}' is not one file name in the circuit's directory"
        ));
    }
    let path = origin.parent().unwrap_or(origin).join(name);
    let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
        format!(
            "its checkpoint file {} cannot be read: {error}",
            path.display()
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "its checkpoint file {} is not a regular file",
            path.display()
        ));
    }
    if metadata.len() > limits.max_external_data_bytes as u64 {
        return Err(format!(
            "its checkpoint file {} holds {} bytes, over the {}-byte external data limit",
            path.display(),
            metadata.len(),
            limits.max_external_data_bytes
        ));
    }
    std::fs::read(&path).map_err(|error| {
        format!(
            "its checkpoint file {} cannot be read: {error}",
            path.display()
        )
    })
}

fn source_error(message: impl Into<String>) -> HeadlessPreparationError {
    PreparationError::new(PreparationStage::SourceChecks, message).into()
}

fn check_abort(abort: &dyn AbortSignal) -> Result<(), HeadlessPreparationError> {
    if abort.is_aborted() {
        Err(HeadlessPreparationError::Aborted)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
