//! Checked generated-design and manual-deck preparation over borrowed inputs.

use super::run_memory;
pub use super::run_memory::{MachineMemory, memory_words};
use super::{
    ExecutionTargetCapabilities, ModelSourceIdentity, PreparationError, PreparationStage,
    PreparedRunSnapshot, PreparedTask, RunSourceReceipt, SavePolicy, SnapshotParts,
    TouchstoneExportPolicy,
};
use super::{attach_saved_output_contracts, prepare_manual_tasks, prepare_plan_tasks};
use crate::analysis_preparation::AnalysisInputs;
use crate::capture_ledger::validate_plan_saved_output_budget;
use crate::execution::SimulationRunIntent;
use crate::execution_identity::{drc_receipt_digest, manual_source_receipt_digest};
use crate::manual_deck;
use crate::model_sources::{named_model_sources, prepared_project_model_sources_of};
use crate::netlist_gen::{CrossProbeSnapshot, NetlistSourceData};
use crate::netlist_preparation::dependencies::{
    expand_generated_dependencies_mapped, expand_manual_dependencies,
};
use crate::netlist_preparation::{
    ExecutableHierarchy, contains_external_include_directive, measurements, parse_executable,
    reject_deferred_external_sources_with_project_runtimes, unparsed_executable_source,
};
use crate::output_contract::selection::{
    design_probes, effective_plan_saved_outputs, projection_occurrence_nets,
};
use crate::preparation::{QueuedAnalysis, validate_prepared_periodic_sources};
use crate::project_veriloga::preparation::{
    deck_hdl, prepared_configuration_veriloga_runtimes, prepared_corner_veriloga_runtimes,
    prepared_model_library_veriloga_runtimes, project_veriloga_runtimes_referenced_by_parsed,
};
use crate::sealed_source::{generated_executable_source_digest, manual_executable_source_digest};
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_vocabulary::canonical::content_digest;
use std::path::Path;

/// What a project keeps of its runs, which [`RunPreparationInputs`] names.
pub use rspice_simulation_contract::output_policy::RunRetention;

pub struct RunPreparationInputs<'a, R, A> {
    pub analysis: AnalysisInputs<'a, R, A>,
    pub project: &'a rspice_project_contract::ProjectDescriptor,
    /// The model catalogue the run's model files are sealed from.
    pub models: &'a rspice_model_library::ModelCatalog,
    pub libraries: &'a rspice_design::library::LibraryCatalog,
    pub project_sources: &'a rspice_design::project_sources::ProjectSourceRegistry,
    pub design_management: &'a rspice_design_model::design_management::DesignManagementCatalog,
    pub configuration_sets: &'a rspice_design::configuration_set::ConfigurationSetCatalog,
    pub source_data: NetlistSourceData<'a>,
    /// The open schematic's topology revision, which a manual deck's run is
    /// recorded against.
    pub schematic_topology_revision: u64,
    pub imported_transient_checkpoints:
        &'a rspice_results::transient_checkpoint::TransientCheckpointLibrary,
    /// Ceiling on concurrent solver workers for this run, device-local.
    /// `None` keeps the ceiling this build ships; the engine takes the
    /// smaller of whatever it ends up with and the parallelism the host
    /// reports.
    pub max_parallel_workers: Option<usize>,
    /// The memory of the machine the run is prepared on, which bounds the
    /// design it may run. `None` where the host cannot say, as in a
    /// browser: the run keeps the counts this build ships.
    pub machine_memory: Option<MachineMemory>,
    /// Folders this host searches for a deck's `.include` and `.lib` files
    /// after the project's own include search paths. Device-local like the
    /// worker ceiling: the reader's, not the project's.
    pub library_folders: &'a [std::path::PathBuf],
    pub compilation: Option<&'a crate::project_veriloga::receipt::ProjectCompileReceipt>,
    /// The configuration the project checks the configured root under — its
    /// rule deck and its waivers — which the source-check gate
    /// judges the run by. The project's to decide, so the caller passes it.
    pub design_checks: rspice_design::drc::DrcConfig,
    /// What the project keeps of its runs, which the run is prepared under.
    pub retention: RunRetention,
}

impl<R, A> RunPreparationInputs<'_, R, A> {
    /// The resource ceilings this run executes under: the reviewed shipped
    /// limits, with the counts a run materializes sized to the machine and
    /// the worker ceiling the reader chose applied over them.
    fn execution_limits(&self) -> rspice_core::ResourceLimits {
        execution_limits_for(self.max_parallel_workers, self.machine_memory)
    }

    /// The plan's save policy under the project's retention: what the run
    /// saves is the plan's, how many runs are kept and the disk one may take
    /// are the project's.
    fn save_policy(&self) -> SavePolicy {
        SavePolicy::plan_owned(self.analysis.sim_setup.save_policy, self.retention)
    }

    /// `executable_netlist` parsed and flattened once, under this run's
    /// limits, for every check the preparation makes of it and for the
    /// snapshot that seals it.
    fn executable_hierarchy(
        &self,
        executable_netlist: &str,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Result<ExecutableHierarchy, PreparationError> {
        self.flattened(self.parsed(executable_netlist, abort)?, abort)
    }

    /// `executable_netlist` parsed under this run's limits. A line it does
    /// not parse for is named where it was written.
    fn parsed(
        &self,
        executable_netlist: &str,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Result<rspice_core::Netlist, PreparationError> {
        parse_executable(executable_netlist, self.execution_limits(), abort).map_err(|error| {
            self.too_big(unparsed_executable_source(error).located_in(executable_netlist))
        })
    }

    /// `error` in the reader's words when it went past a limit sized to the
    /// machine this run prepares on, as the Netlist page's check says it.
    fn too_big(&self, error: PreparationError) -> PreparationError {
        run_memory::too_big_for(error, self.machine_memory)
    }

    /// `parsed`, which [`parse_executable`] made under this run's limits,
    /// flattened; a design the machine cannot hold is refused in the
    /// reader's words, saying what it needs and what there is.
    fn flattened(
        &self,
        parsed: rspice_core::Netlist,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Result<ExecutableHierarchy, PreparationError> {
        let hierarchy = ExecutableHierarchy::of_parsed(parsed, self.execution_limits(), abort)
            .map_err(|error| self.too_big(error))?;
        let Some(memory) = self.machine_memory else {
            return Ok(hierarchy);
        };
        match run_memory::check_fits(hierarchy.devices(), memory) {
            run_memory::MemoryFit::Fits => Ok(hierarchy),
            run_memory::MemoryFit::Warn(warning) => Ok(hierarchy.needing(warning)),
            run_memory::MemoryFit::Refuse(refusal) => Err(refusal),
        }
    }

    /// The chain this run's includes resolve through.
    fn include_search(&self) -> crate::netlist_preparation::IncludeSearchChain {
        crate::netlist_preparation::IncludeSearchChain::for_project(
            self.project,
            self.library_folders,
        )
    }

    fn plan_data(
        &self,
        plan_id: rspice_vocabulary::product::SimulationPlanId,
    ) -> Option<&rspice_simulation_contract::plan_payload::SimulationPlanPayload> {
        self.analysis
            .plan_payloads
            .iter()
            .find(|record| record.plan_id == plan_id)
            .map(|record| &record.payload)
    }
}

/// A deck a manual run executes: its text as written, and the file it is
/// read from, which its relative includes resolve against.
pub struct ManualSourceInputs<'a> {
    pub source: &'a str,
    pub origin: Option<&'a Path>,
    /// A deck the project keeps as text, which has no file: its include
    /// lines read the files kept with it.
    pub stored: Option<StoredDeckInputs<'a>>,
}

impl ManualSourceInputs<'_> {
    /// The file whose folder and name the run's own files take: the deck's,
    /// or, for a deck the project keeps as text, the one it would be in the
    /// project's folder. `None` for a deck with no file in a project not
    /// saved yet.
    fn output_file(
        &self,
        project: &rspice_project_contract::ProjectDescriptor,
    ) -> Option<std::path::PathBuf> {
        match (self.origin, self.stored) {
            (Some(origin), _) => Some(origin.to_path_buf()),
            (None, Some(stored)) => Some(project.data_root()?.join(stored.name)),
            (None, None) => None,
        }
    }
}

/// A deck the project keeps as text: its name, and the files kept with it by
/// their paths from it.
#[derive(Debug, Clone, Copy)]
pub struct StoredDeckInputs<'a> {
    pub name: &'a str,
    pub files: &'a [rspice_design::deck::StoredDeckFile],
}

/// The limits the reader's own deck is checked and run under where it is,
/// [`run_memory::deck_limits`], with the worker ceiling the reader chose
/// applied.
///
/// The shipped limits guard a service against input it did not write. A run
/// of the reader's own design on their own machine is bounded by that
/// machine instead, never below what ships, and the Netlist page's check of
/// the deck reads the same limits. With neither a machine nor a ceiling the
/// limits are exactly as this build ships them.
///
/// A free function so the arithmetic can be read and tested without
/// assembling a run's worth of borrowed catalogs. How deep includes and the
/// hierarchy nest stay at the shipped values.
fn execution_limits_for(
    max_parallel_workers: Option<usize>,
    machine_memory: Option<MachineMemory>,
) -> rspice_core::ResourceLimits {
    let mut limits = run_memory::deck_limits(machine_memory);
    if let Some(workers) = max_parallel_workers {
        limits.max_parallel_workers = workers;
    }
    limits
}

pub fn build_analysis_plan(
    state: &rspice_simulation_contract::setup_state::SimulationSetup,
) -> Result<rspice_simulation_contract::plan_model::FrozenSimulationPlan, Vec<String>> {
    let plan = state
        .analysis_plan
        .as_ref()
        .ok_or_else(|| vec!["No test is open".to_owned()])?;
    plan.freeze().map_err(|error| {
        vec![rspice_simulation_contract::plan_dependency::error_sentence(
            plan, &error,
        )]
    })
}

pub fn build_prepared_run_set<'a, R, A, W>(
    inputs: &RunPreparationInputs<'a, R, A>,
    execution_projection: rspice_design::projection::ConfigurationExecutionProjection,
) -> Result<PreparedRunSnapshot, PreparationError>
where
    R: AsRef<rspice_results::run::SimulationRun<A>>,
    A: AsRef<rspice_results::analysis_result::AnalysisResult<W>> + 'a,
    W: AsRef<rspice_results::waveform::RetainedWaveform> + 'a,
{
    build_prepared_run_set_reporting(inputs, execution_projection, &rspice_core::NoAbort, &|_| {})
}

/// [`build_prepared_run_set`], for a caller that runs it off the UI thread:
/// it stops between stages once `abort` is raised, and tells `progress` how
/// many of the run's points have their deck ready. What it prepares is the
/// same, byte for byte.
pub fn build_prepared_run_set_reporting<'a, R, A, W>(
    inputs: &RunPreparationInputs<'a, R, A>,
    execution_projection: rspice_design::projection::ConfigurationExecutionProjection,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
    progress: &dyn Fn(super::PreparationProgress),
) -> Result<PreparedRunSnapshot, PreparationError>
where
    R: AsRef<rspice_results::run::SimulationRun<A>>,
    A: AsRef<rspice_results::analysis_result::AnalysisResult<W>> + 'a,
    W: AsRef<rspice_results::waveform::RetainedWaveform> + 'a,
{
    prepare_run_set(inputs, execution_projection, abort, progress, None)
        .map(|(snapshot, _)| snapshot)
}

/// Additional origins retained only by a headless project export. The ordinary
/// application preparation drops its generator line map once the deck is sealed.
pub struct NetlistOrigins {
    /// One origin per generated line, before include expansion and plan cards.
    pub generated: Vec<crate::netlist_gen::WrittenLine>,
    /// Empty for a deck without includes. An in-memory line refers to the
    /// generated deck with its optional configuration heading.
    pub expansion: rspice_core::netlist::ExpandedLineMap,
    pub hierarchy: crate::netlist_gen::EmissionMap,
    pub models: rspice_model_library::ModelExecutionPlan,
    pub model_sources: Vec<(
        std::path::PathBuf,
        rspice_vocabulary::product::ContentDigest,
    )>,
    pub model_hdl: Vec<crate::veriloga::ModelLibraryVerilogAFiles>,
}

/// Prepare the exact application run and retain the source information needed
/// to publish it. No execution permit is issued, and no analysis is run.
#[cfg(not(target_arch = "wasm32"))]
pub fn prepare_project_netlist<'a, R, A, W>(
    inputs: &RunPreparationInputs<'a, R, A>,
    execution_projection: rspice_design::projection::ConfigurationExecutionProjection,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
    limits: rspice_core::ResourceLimits,
    explicit_search_paths_only: bool,
) -> Result<(PreparedRunSnapshot, NetlistOrigins), PreparationError>
where
    R: AsRef<rspice_results::run::SimulationRun<A>>,
    A: AsRef<rspice_results::analysis_result::AnalysisResult<W>> + 'a,
    W: AsRef<rspice_results::waveform::RetainedWaveform> + 'a,
{
    let (snapshot, origins) = prepare_run_set(
        inputs,
        execution_projection,
        abort,
        &|_| {},
        Some((limits, explicit_search_paths_only)),
    )?;
    Ok((snapshot, origins.expect("export requested provenance")))
}

fn prepare_run_set<'a, R, A, W>(
    inputs: &RunPreparationInputs<'a, R, A>,
    execution_projection: rspice_design::projection::ConfigurationExecutionProjection,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
    progress: &dyn Fn(super::PreparationProgress),
    export: Option<(rspice_core::ResourceLimits, bool)>,
) -> Result<(PreparedRunSnapshot, Option<NetlistOrigins>), PreparationError>
where
    R: AsRef<rspice_results::run::SimulationRun<A>>,
    A: AsRef<rspice_results::analysis_result::AnalysisResult<W>> + 'a,
    W: AsRef<rspice_results::waveform::RetainedWaveform> + 'a,
{
    let root_reference = execution_projection.root().clone();
    let configuration = run_configuration(&execution_projection, inputs.configuration_sets);
    let root_schematic = execution_projection
        .root_schematic()
        .expect("a successful execution projection has a materialized root");
    if root_schematic.document().components.is_empty() {
        return Err(PreparationError::new(
            PreparationStage::DesignChecks,
            format!(
                "'{}' has no parts yet; place one before running",
                root_reference.cell
            ),
        ));
    }
    // Where the files the test names are read from and written to.
    let design_file = inputs.project.design_file(root_schematic.current_file());
    let design_folder = design_file
        .and_then(Path::parent)
        .filter(|folder| !folder.as_os_str().is_empty());
    let hierarchy = rspice_design::hierarchy::HierarchySource::from_execution_projection(
        inputs.libraries,
        &execution_projection,
    );
    let source_data = inputs.source_data;
    let drc = crate::preparation::check_generated_design(
        root_schematic,
        &root_reference,
        &hierarchy,
        inputs.design_checks.clone(),
    )?;
    let named_sources = named_model_sources(inputs.libraries, &execution_projection)?;

    let authored = inputs.analysis.sim_setup;
    let authored_plan = authored
        .analysis_plan
        .as_ref()
        .ok_or_else(|| PreparationError::new(PreparationStage::AnalysisPlan, "No test is open"))?;
    let plan_payload = inputs.plan_data(authored_plan.id()).ok_or_else(|| {
        PreparationError::new(
            PreparationStage::AnalysisPlan,
            "The open test has no record of its variables, outputs and specifications; save and \
             reopen the project",
        )
    })?;
    // The test's variables as its run reads them: the shared variables
    // under its own. A shared one that uses a variable only this test sets
    // would mean something else in every test, so the run does not start.
    let variables = authored.variables_of(&plan_payload.design_variables);
    if let Some(reach) = variables.reach() {
        return Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            reach.sentence(authored.active_plan_name().as_str()),
        ));
    }
    // From here on the analyses' fields hold numbers: those their expressions
    // give at the test's own values. What a point gives them instead is
    // worked out below, where it gives something else.
    let parameter_cards = crate::test_values::parameter_cards(root_schematic.document());
    let celsius = authored.reference_pvt.temperature_celsius;
    let worked_out = crate::test_values::TestValues::of(&variables)
        .with_cards(&parameter_cards)
        .work_out_plan(authored_plan, celsius);
    let worked_out_setup = worked_out.as_ref().map(|worked_out| {
        let mut setup = authored.clone();
        setup.analysis_plan = Some(worked_out.plan.clone());
        setup
    });
    let analysis = crate::analysis_preparation::AnalysisInputs {
        sim_setup: worked_out_setup.as_ref().unwrap_or(authored),
        ..inputs.analysis
    };
    let refused = |errors: Vec<String>| {
        let errors = match &worked_out {
            Some(worked_out) => worked_out.explained(errors),
            None => errors,
        };
        PreparationError::new(PreparationStage::AnalysisPlan, errors.join("; "))
    };
    let plan = build_analysis_plan(analysis.sim_setup).map_err(refused)?;
    // The sources the test chooses a stimulus for on its testbench are
    // written with that stimulus; the drawing is left as it is.
    let source_data = source_data.for_test(&root_reference, &plan_payload.stimulus_choices);
    // What the test uses of each thing its rows vary, which decides the run
    // set's nominal point.
    let own = crate::own_values::own_values(
        &inputs.analysis.sim_setup.run_set,
        inputs.analysis.sim_setup.reference_pvt,
        &variables,
        inputs.models,
        &inputs.analysis.sim_setup.model_file_choices,
        Some(crate::own_values::TestDrawing {
            root: root_schematic.document(),
            root_view: &root_reference,
            hierarchy: &hierarchy,
            stimuli: &source_data.stimuli(),
        }),
    );
    let nominal = inputs.analysis.sim_setup.run_set.nominal_point(&own);
    let nominal_sections = inputs.analysis.sim_setup.run_set.nominal_sections(&own);
    // A built-in transistor whose model is a subcircuit of the files the test
    // reads is written as an instance of it.
    let model_definitions = crate::netlist_gen::ModelDefinitions::for_test(
        inputs.models,
        &inputs.analysis.sim_setup.model_file_choices,
        &inputs
            .analysis
            .sim_setup
            .run_set
            .sections_named(&nominal_sections),
    );
    let source_data = source_data
        .with_model_definitions(&model_definitions)
        .with_model_files(inputs.models)
        .for_run_of_sheet(root_schematic.current_file());
    let specifications = if plan_payload.specification_definitions.is_empty() {
        plan_payload
            .specs
            .iter()
            .cloned()
            .map(rspice_results::specification::PreparedSpecification::new)
            .collect::<Result<Vec<_>, _>>()
    } else {
        plan_payload
            .specification_definitions
            .iter()
            .cloned()
            .map(rspice_results::specification::PreparedSpecification::from_definition)
            .collect::<Result<Vec<_>, _>>()
    }
    .map_err(|error| {
        PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!("A specification of this test cannot be used: {error}"),
        )
    })?;
    let specification_policy = rspice_results::specification::PreparedSpecificationPolicy::new(
        plan_payload.specification_policy.clone(),
    )
    .map_err(|error| {
        PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!("This test's acceptance settings cannot be used: {error}"),
        )
    })?;
    PreparationError::check_abort(abort)?;
    let sealed_models = crate::model_sources::seal_plan_execution_sources(
        inputs.models,
        &inputs.analysis.sim_setup.model_file_choices,
        &nominal_sections,
        &named_sources,
    )
    .map_err(|error| PreparationError::new(PreparationStage::ModelBindings, error))?;
    PreparationError::check_abort(abort)?;
    let tasks = prepare_plan_tasks(
        analysis,
        &plan,
        inputs.imported_transient_checkpoints,
        design_file,
        None,
    )
    .map_err(refused)?;
    let point_values = crate::point_values::PointValues::of(
        authored_plan,
        &authored.run_set,
        &variables,
        &parameter_cards,
        celsius,
    );
    let point_settings = match &point_values {
        None => super::snapshot::PointSettings::default(),
        Some(values) => {
            let mut setup = authored.clone();
            super::snapshot::PointSettings::of(
                values,
                &authored.run_set,
                &tasks,
                &mut |plan, analyses| {
                    setup.analysis_plan = Some(plan);
                    prepare_plan_tasks(
                        crate::analysis_preparation::AnalysisInputs {
                            sim_setup: &setup,
                            ..inputs.analysis
                        },
                        &build_analysis_plan(&setup)?,
                        inputs.imported_transient_checkpoints,
                        design_file,
                        Some(analyses),
                    )
                },
                abort,
            )?
        }
    };
    let design_nets = std::sync::Arc::new(
        rspice_design::connectivity::summary::design_nets_with_hierarchy(
            root_schematic,
            None,
            &hierarchy,
        ),
    );
    let occurrences =
        projection_occurrence_nets(inputs.libraries, &execution_projection, design_nets);
    crate::netlist_preparation::startup_nets::check_startup_nets(
        &inputs.analysis.sim_setup.options,
        &occurrences,
        &variables,
    )?;
    let mut effective_saved_outputs = effective_plan_saved_outputs(
        inputs.analysis.sim_setup.save_policy.output_selection_mode,
        &plan_payload.saved_outputs,
        &design_probes(&execution_projection),
        &occurrences,
        plan.plan_id(),
    )
    .map_err(|error| error.about(crate::preparation::PreparationSubject::Outputs))?;
    effective_saved_outputs
        .iter_mut()
        .for_each(crate::analysis_preparation::spell_output_as_the_deck);
    validate_plan_saved_output_budget(
        inputs
            .retention
            .cap(cfg!(target_arch = "wasm32"))
            .map(|cap| cap.max(1)),
        || {
            super::snapshot::proven_results_bytes(
                &effective_saved_outputs,
                &tasks,
                &point_settings,
                authored,
                &nominal,
            )
        },
    )?;
    let tasks = attach_saved_output_contracts(tasks, &effective_saved_outputs)?;
    if tasks.is_empty() {
        return Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            "No runnable analyses were selected",
        ));
    }

    PreparationError::check_abort(abort)?;
    let run_set_config = inputs
        .analysis
        .sim_setup
        .run_set
        .to_corner_config(
            rspice_simulation_contract::corner_config::CornerBaseAnalysis::Op,
            inputs.analysis.sim_setup.reference_pvt,
        )
        .map_err(|error| PreparationError::new(PreparationStage::AnalysisPlan, error))?;
    // Every point reads the sections the single run reads, save the files
    // whose sections a model file's row of the run set names point by point.
    let run_set_contract =
        crate::analysis_preparation::corner_run_config_from_dialog(&run_set_config, &sealed_models)
            .map_err(|error| {
                PreparationError::new(
                    PreparationStage::ModelBindings,
                    format!("The model sections cannot be matched to models: {error}"),
                )
            })?;
    // Every choice of sections a deck of this run may be materialized for.
    let corner_section_sets = run_set_contract.section_sets.clone();
    let prepared_run_set = super::PreparedRunSet::new(
        inputs.analysis.sim_setup.run_set.clone(),
        run_set_contract,
        rspice_simulation_contract::run_set::RunSetTargets::of_variables(&variables),
    )
    .of_test(own)
    .in_room(super::snapshot::RunSetRoom::on(
        inputs.machine_memory,
        || {
            super::snapshot::proven_results_bytes(
                &effective_saved_outputs,
                &tasks,
                &point_settings,
                authored,
                &nominal,
            )
        },
    ));
    PreparationError::check_abort(abort)?;

    // An FFT card is excluded from the run-level deck on purpose: it is
    // spliced into the deck of the transient it is bound to, and into no
    // other, because it changes the solve it rides on.
    // Authored AC tables likewise belong only to their own task; repeated
    // default table names must not mix the rows of independent analyses.
    // So does a card around a transient state, which must be its deck's one
    // state card.
    let analysis_lines = tasks
        .iter()
        .filter(|task| task.is_carded_in_the_run_deck())
        .map(|task| task.queued_analysis().analysis_line.clone())
        .collect::<Vec<_>>();
    let external_veriloga_runtimes = prepared_model_library_veriloga_runtimes(&sealed_models)?;
    let corner_veriloga_runtimes = prepared_corner_veriloga_runtimes(
        &sealed_models,
        &external_veriloga_runtimes,
        corner_section_sets,
    )?;
    // A part the run set sweeps is written as a deck parameter of its own,
    // which each point sets; the drawing keeps its value.
    let part_sweeps =
        rspice_simulation_contract::run_set::part_sweeps(&inputs.analysis.sim_setup.run_set);
    let part_routes = if part_sweeps.is_empty() {
        None
    } else {
        Some(
            crate::netlist_gen::PartSweepRoutes::resolve(
                &part_sweeps,
                root_schematic.document(),
                &root_reference,
                &hierarchy,
                &source_data.stimuli(),
            )
            .map_err(|refusal| {
                let named = inputs
                    .analysis
                    .sim_setup
                    .run_set
                    .dimension(&refusal.dimension_id)
                    .map_or(refusal.dimension_id.as_str(), |axis| axis.name.as_str());
                PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    format!(
                        "Corners and sweeps will not run: {named}: {}",
                        refusal.message
                    ),
                )
                .about(crate::preparation::PreparationSubject::RunSet {
                    dimension_id: Some(refusal.dimension_id.clone()),
                })
            })?,
        )
    };
    if export.is_some()
        && (analysis_lines.len() != tasks.len()
            || tasks.iter().any(|t| !t.dependencies().is_empty()))
    {
        return Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            "A single exported deck cannot represent FFT, data-driven AC, or dependent analysis tasks",
        ));
    }
    let generated = crate::netlist_gen::generate_run_netlist(
        root_schematic,
        &analysis_lines,
        &hierarchy,
        &variables,
        &root_reference,
        &source_data,
        part_routes.as_ref(),
    );
    let sim_setup = inputs.analysis.sim_setup;
    let clashes = crate::netlist_gen::plan_clashes(
        root_schematic.document(),
        &root_reference,
        crate::netlist_gen::PlanStatements {
            design_variables: &variables,
            options_block: &sim_setup.options_block(),
            temperature: sim_setup.plan_states_temperature(),
            initial_conditions: &sim_setup.options.initial_conditions,
            nodesets: &sim_setup.options.nodesets,
        },
    );
    if let Some(error) = crate::netlist_gen::refusal_of(&generated.errors, &clashes) {
        return Err(error);
    }
    let generated_netlist = generated.netlist;
    // What the design states, before its libraries are read into it: the
    // plan's variables and the sheet's own cards, then the plan's options.
    let stated = super::snapshot::stated_facts(&[
        &generated_netlist,
        &inputs.analysis.sim_setup.options_block(),
    ]);

    PreparationError::check_abort(abort)?;
    let model_execution_plan = sealed_models
        .reference_model_execution_plan()
        .map_err(|error| PreparationError::new(PreparationStage::ModelBindings, error))?;
    let model_cards = model_execution_plan.model_cards();
    let generated_source = rspice_design::netlist_document::name_generated_configuration(
        inputs.configuration_sets,
        generated_netlist,
    );
    let mut netlist = crate::analysis_preparation::apply_reference_model_bindings_to_netlist(
        &generated_source,
        &model_cards,
    );
    for runtime in external_veriloga_runtimes.sources() {
        crate::netlist_preparation::append_project_veriloga_directive(
            &mut netlist,
            runtime.source_key(),
            runtime.netlist_alias(),
        );
    }
    netlist = crate::analysis_preparation::apply_simulation_options_to_netlist(
        &netlist,
        &inputs.analysis.sim_setup.options_block(),
    );
    // What the plan keeps is what the engine keeps: an analysis that honours
    // the deck's save list never stores the rest, and the others are cut to
    // the plan's outputs after they solve.
    let kept_blocks = crate::output_contract::kept_blocks::kept_level_patterns(
        &inputs.analysis.sim_setup.save_policy,
        &plan_payload.save_blocks,
        &occurrences,
    );
    if let Some(saves) = crate::output_contract::engine_saves::engine_save_list(
        &inputs.analysis.sim_setup.save_policy,
        kept_blocks.as_deref(),
        &effective_saved_outputs,
        tasks.iter().map(|task| &task.queued_analysis().spec),
    ) {
        netlist =
            crate::netlist_preparation::splice_before_terminal_end_card(&netlist, &saves.card());
    }
    if let Some(events) = crate::output_contract::engine_saves::engine_event_saves(
        &inputs.analysis.sim_setup.save_policy,
        &effective_saved_outputs,
    ) {
        netlist = crate::netlist_preparation::splice_before_terminal_end_card(&netlist, &events);
    }
    if let Some(options) = crate::output_contract::engine_saves::engine_save_options(
        &inputs.analysis.sim_setup.save_policy,
    ) {
        netlist = crate::netlist_preparation::splice_before_terminal_end_card(&netlist, options);
    }
    let mut expansion = rspice_core::netlist::ExpandedLineMap::default();
    let include_search = inputs
        .include_search()
        .with_explicit_search(export.is_some_and(|(_, explicit)| explicit));
    let (expanded_netlist, sealed_source_dependencies) = expand_generated_dependencies_mapped(
        &netlist,
        design_file,
        &include_search,
        Some(&sealed_models),
        export.map(|(limits, _)| (&mut expansion, limits)),
        abort,
    )?;
    // Read here, before the steps that read it for one thing each, so that
    // what the deck does not parse for is said of the line that wrote it.
    let parsed = inputs.parsed(&expanded_netlist, abort)?;
    netlist = measurements::materialize(
        &expanded_netlist,
        &parsed,
        &plan_payload.specification_definitions,
        &plan
            .instances()
            .iter()
            .map(|instance| (instance.id(), instance.draft()))
            .collect(),
        inputs.execution_limits(),
    )?;
    // A configured design is compiled against the cells of the deck it runs
    // in, which a design may instantiate as leaves, and under its min:typ:max
    // selection. A run that configures none reads nothing more of its deck.
    let configures_veriloga = execution_projection
        .plan()
        .distinct_bindings()
        .any(|execution| execution.project_veriloga().is_some());
    let (deck_cells, delay_select) = if configures_veriloga {
        deck_hdl(&netlist, inputs.execution_limits())
    } else {
        Default::default()
    };
    let project_veriloga_runtimes = prepared_configuration_veriloga_runtimes(
        inputs.project.id(),
        inputs.project_sources,
        &execution_projection,
        &deck_cells,
        delay_select,
    )?
    .try_merge(external_veriloga_runtimes.clone())
    .map_err(|error| PreparationError::new(PreparationStage::ModelBindings, error))?;
    let measurement_references =
        crate::measurement_references::PreparedMeasurementReferences::capture(
            &netlist,
            &plan_payload.specification_definitions,
            inputs.execution_limits(),
        )
        .map_err(|error| PreparationError::new(PreparationStage::SourceChecks, error))?;
    reject_deferred_external_sources_with_project_runtimes(
        &netlist,
        &project_veriloga_runtimes,
        &measurement_references,
        inputs.execution_limits(),
    )?;
    // The files the design's `.LOADBIAS` cards name, from its folder as the
    // operating-point form's field reads its file. A card on a block's sheet
    // sets the block's own nodes, as LTspice reads one inside a subcircuit.
    if let Some(loads) = crate::preparation::bias_files::read_loads(
        &netlist,
        &|name| crate::preparation::bias_files::read_beside(name, design_file, "design"),
        inputs.execution_limits(),
        abort,
    )? {
        if export.is_some() {
            return Err(PreparationError::new(
                PreparationStage::SourceChecks,
                "Exporting saved bias loads is unsupported",
            ));
        }
        netlist = loads.joined(&netlist);
    }
    // One parse and one flattening of the deck serve every check below and
    // the snapshot that seals it: a million devices take seconds to flatten.
    let hierarchy = if netlist == expanded_netlist {
        inputs.flattened(parsed, abort)?
    } else {
        inputs.executable_hierarchy(&netlist, abort)?
    };
    // The files the design's code models read, from the design's folder.
    let data_files = crate::data_files::PreparedDataFiles::capture_with_hdl(
        &netlist,
        design_folder,
        std::iter::once(&project_veriloga_runtimes).chain(corner_veriloga_runtimes.sets()),
        inputs.execution_limits(),
        abort,
    )
    .map_err(|error| inputs.too_big(error))?;
    validate_prepared_periodic_sources(
        tasks
            .iter()
            .map(|task| (task.label(), &task.queued_analysis().spec)),
        &hierarchy.parsed,
        &project_veriloga_runtimes,
        &data_files,
        inputs.execution_limits(),
    )?;
    PreparationError::check_abort(abort)?;
    reject_unresolved_models_in(&hierarchy.parsed, &hierarchy.flattened)?;
    // A `.WAVE` file lands in the design's folder, which a run in the browser does not have.
    let output_folder = source_directory(design_file);
    crate::netlist_preparation::wave_files::refuse_unwritable(
        &hierarchy.parsed,
        output_folder.as_deref(),
    )?;
    PreparationError::check_abort(abort)?;
    let project_model_sources = prepared_project_model_sources_of(inputs.models, &hierarchy)?;

    let source_digest = generated_executable_source_digest(&netlist);
    let receipt =
        RunSourceReceipt::SchematicDrc(drc_receipt_digest(root_schematic.topology_version(), &drc));
    let mut model_identities = model_cards
        .iter()
        .enumerate()
        .map(|(index, cards)| {
            ModelSourceIdentity::new(
                format!("reference-model-source-{index}"),
                content_digest("rspice.materialized-model-cards/v1", cards.as_bytes()),
            )
        })
        .collect::<Vec<_>>();
    append_model_execution_plan_identity(&model_execution_plan, &mut model_identities);

    let mut advisories = generated.warnings;
    advisories.extend(crate::data_files::bridge_file_advice(
        &netlist,
        design_folder,
        inputs.execution_limits(),
        abort,
    )?);
    advisories.extend(sealed_models.changed_model_files().iter().map(|path| {
        format!(
            "Model file {} changed since it was added; the run reads it as it is now.",
            rspice_core::display_source_path(path)
        )
    }));
    advisories.extend(
        drc.warnings()
            .into_iter()
            .map(|violation| format!("{} · {}", violation.message, violation.location.display())),
    );
    let run_set = &inputs.analysis.sim_setup.run_set;
    let monte_carlo = run_set.mode == rspice_simulation_contract::run_set::RunMode::MonteCarlo;
    // A circuit whose spreads cannot be read is the trials' own to refuse.
    if monte_carlo
        && let Ok(Some(nothing)) = crate::monte_carlo::nothing_varies(
            &run_set.monte_carlo,
            &hierarchy.parsed,
            inputs.execution_limits(),
            abort,
        )
    {
        advisories.push(nothing.to_owned());
    }
    PreparationError::check_abort(abort)?;
    let touchstone_export = touchstone_export_policy(
        &plan_sparameter_draft(analysis.sim_setup),
        inputs.analysis.testbench,
        tasks.iter().map(PreparedTask::queued_analysis),
        design_file,
    )?;
    let reference_temperature_celsius =
        crate::netlist_preparation::stated_temperature_celsius(&hierarchy.parsed);

    let origins = if export.is_some() {
        if !measurement_references.is_empty() || !data_files.host_paths().is_empty() {
            return Err(PreparationError::new(
                PreparationStage::SourceChecks,
                "A standalone deck cannot carry project measurement references or external data tables",
            ));
        }
        let model_hdl = sealed_models
            .reference_model_library_veriloga_authority()
            .map_err(|error| PreparationError::new(PreparationStage::ModelBindings, error))?
            .map(|authority| crate::veriloga::model_library_veriloga_files(&authority))
            .transpose()
            .map_err(|error| {
                PreparationError::new(PreparationStage::ModelBindings, error.to_string())
            })?
            .unwrap_or_default();
        let model_sources = sealed_models
            .export_sources()
            .iter()
            .map(|(path, text)| {
                (
                    path.clone(),
                    content_digest("rspice.model-source/v1", text.as_bytes()),
                )
            })
            .collect();
        Some(NetlistOrigins {
            generated: generated.line_map,
            expansion,
            hierarchy: generated.emission_map.clone(),
            models: model_execution_plan,
            model_sources,
            model_hdl,
        })
    } else {
        None
    };

    // The campaign a Monte Carlo run that retains its trials keeps them for.
    let campaign = (monte_carlo && run_set.monte_carlo.retain_trials).then(|| {
        (
            &run_set.monte_carlo,
            super::snapshot::settings_digest(&tasks),
        )
    });

    PreparedRunSnapshot::new_with_hierarchy(
        SnapshotParts {
            task_source_policy: super::snapshot::TaskSourcePolicy::PreparedObservations,
            execution_limits: inputs.execution_limits(),
            measurement_references,
            data_files,
            hdl_deck_directory: output_folder,
            intent: SimulationRunIntent::SimulateRunSet,
            simulation_plan_id: Some(plan.plan_id()),
            project_revision: inputs.project.revision().get(),
            topology_revision: root_schematic.topology_version(),
            source_digest,
            reference_temperature_celsius,
            run_set: Some(prepared_run_set),
            tasks,
            point_settings,
            executable_netlist: netlist,
            save_policy: inputs.save_policy(),
            model_identities,
            project_model_sources,
            specifications,
            specification_policy,
            project_veriloga_runtimes,
            corner_veriloga_runtimes,
            target: ExecutionTargetCapabilities::current(),
            receipt,
            advisories,
            manual_source: None,
            cross_probe: Some(CrossProbeSnapshot {
                // The generator read the projected document; every point
                // goes home to the sheet that draws it before the canvas
                // compares it with anything it draws.
                sheets: crate::netlist_gen::net_geometry_by_sheet(
                    inputs
                        .design_management
                        .sheet_catalog(&root_reference.key()),
                    generated.point_to_net,
                    generated.nets,
                    generated.net_segments,
                ),
                source_reference: root_reference,
                topology_version: root_schematic.topology_version(),
                emission_map: generated.emission_map,
                // Each master's nets on its own drawing, with the revision
                // of the buffer the run read, so a descended block probes
                // and annotates against its own geometry.
                masters: generated
                    .master_geometry
                    .into_iter()
                    .filter_map(|master| {
                        let key = master.reference.key();
                        let topology_version = execution_projection
                            .schematic_buffers()
                            .iter()
                            .find(|(buffer, _)| buffer.eq_ignore_ascii_case(&key))?
                            .1
                            .topology_version();
                        Some(crate::netlist_gen::MasterCrossProbe {
                            sheets: crate::netlist_gen::net_geometry_by_sheet(
                                inputs.design_management.sheet_catalog(&key),
                                master.point_to_net,
                                master.net_to_points,
                                master.net_segments,
                            ),
                            reference: master.reference,
                            topology_version,
                        })
                    })
                    .collect(),
            }),
            touchstone_export,
            sealed_source_dependencies,
            configuration: Some(configuration),
        },
        hierarchy,
        abort,
        progress,
    )
    .map(|snapshot| {
        let snapshot = snapshot.with_facts(stated, reference_temperature_celsius);
        let snapshot = match campaign {
            Some((setup, settings)) => snapshot.with_campaign(setup, settings),
            None => snapshot,
        };
        (snapshot, origins)
    })
}

/// The configuration `projection` was elaborated under, named as `catalog`
/// names it now: the run records it by identity, its name and its revision.
fn run_configuration(
    projection: &rspice_design::projection::DesignProjection,
    catalog: &rspice_design::configuration_set::ConfigurationSetCatalog,
) -> rspice_results::run_receipt::RunConfiguration {
    let plan = projection.plan();
    let id = plan.configuration_id();
    rspice_results::run_receipt::RunConfiguration {
        id,
        name: id.and_then(|id| catalog.find(id)).map_or_else(
            || "Default".to_owned(),
            |configuration| configuration.name().to_owned(),
        ),
        revision: plan.configuration_revision(),
    }
}

/// A manual deck composed and expanded as its run executes it, before the
/// project Verilog-A designs it names are prepared.
struct ExpandedManualDeck {
    expanded: String,
    canonical_origin: Option<String>,
    sealed_source_dependencies: Vec<rspice_core::netlist::ResolvedIncludeDependency>,
    external_veriloga_runtimes: crate::veriloga::PreparedVerilogARuntimeSet,
    /// The runtimes sealed from the Verilog-A sources the deck's own lines
    /// name, and those sources as they were read.
    deck_hdl_runtimes: crate::veriloga::PreparedVerilogARuntimeSet,
    deck_hdl_dependencies: Vec<rspice_core::netlist::ResolvedIncludeDependency>,
    /// The include expansion's line map and the text it maps, when the deck
    /// included a file.
    source_lines: Option<(
        std::sync::Arc<rspice_core::netlist::ExpandedLineMap>,
        String,
    )>,
}

/// The cells the manual deck `manual` offers its project's HDL designs as
/// leaves, and the min:typ:max selection it keeps in them: those of the deck
/// as its run expands it, which the run compiles each design it names
/// against and under. The editor compiles a design against and under them.
/// Stopped once `abort` is raised.
pub fn manual_deck_hdl<R, A>(
    inputs: &RunPreparationInputs<'_, R, A>,
    manual: ManualSourceInputs<'_>,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<
    (
        Vec<rspice_veriloga::ExternalCell>,
        rspice_veriloga::canonical_ir::digital::DigitalDelaySelect,
    ),
    PreparationError,
> {
    expand_manual_deck(inputs, &manual, false, Vec::new(), abort)
        .map(|deck| deck_hdl(&deck.expanded, inputs.execution_limits()))
}

/// Expand the manual deck `manual` as its run executes it. With
/// `seal_hdl`, the Verilog-A sources its own lines name are read and sealed
/// first, and their lines name the sealed runtimes; without, they are left
/// as written, for a caller that only reads the deck's cells.
fn expand_manual_deck<R, A>(
    inputs: &RunPreparationInputs<'_, R, A>,
    manual: &ManualSourceInputs<'_>,
    seal_hdl: bool,
    editor_sources: Vec<(std::path::PathBuf, std::sync::Arc<str>)>,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<ExpandedManualDeck, PreparationError> {
    let source = manual.source;
    if source.trim().is_empty() {
        return Err(PreparationError::new(
            PreparationStage::SourceChecks,
            "the deck is empty",
        ));
    }

    // The deck is its own circuit, so the rows of the test's run set take
    // nothing from the drawing: only its choice of sections bears on it.
    let own = crate::own_values::own_values(
        &inputs.analysis.sim_setup.run_set,
        inputs.analysis.sim_setup.reference_pvt,
        &Default::default(),
        inputs.models,
        &inputs.analysis.sim_setup.model_file_choices,
        None,
    );
    let sealed_models = crate::model_sources::seal_plan_execution_sources(
        inputs.models,
        &inputs.analysis.sim_setup.model_file_choices,
        &inputs.analysis.sim_setup.run_set.nominal_sections(&own),
        &crate::model_sources::PartNamedSources::default(),
    )
    .map_err(|error| PreparationError::new(PreparationStage::ModelBindings, error))?;
    let mut composed = manual_deck::compose_manual_deck_file_source(source, manual.origin);
    PreparationError::check_abort(abort)?;
    let external_veriloga_runtimes = prepared_model_library_veriloga_runtimes(&sealed_models)?;
    for runtime in external_veriloga_runtimes.sources() {
        crate::netlist_preparation::append_project_veriloga_directive(
            &mut composed,
            runtime.source_key(),
            runtime.netlist_alias(),
        );
    }
    let origin = manual.origin;
    // An include resolves against the deck's folder; with no file there is
    // no folder, and the process's working directory is never read instead.
    // A deck the project keeps as text reads the files kept with it.
    if origin.is_none() && manual.stored.is_none() && contains_external_include_directive(&composed)
    {
        return Err(PreparationError::new(
            PreparationStage::SourceChecks,
            "The deck has no file, so its .include and .lib lines have no folder to be read from.",
        ));
    }
    PreparationError::check_abort(abort)?;
    let include_search = inputs.include_search().with_editor_sources(editor_sources);
    let sealed_hdl = if seal_hdl {
        crate::netlist_preparation::seal_deck_hdl_sources(
            &composed,
            origin,
            &include_search,
            inputs.execution_limits(),
        )?
    } else {
        crate::netlist_preparation::SealedDeckHdl {
            source: composed,
            ..Default::default()
        }
    };
    PreparationError::check_abort(abort)?;
    // A source line an included file writes is sealed where the expansion
    // puts it, by the file and line that wrote it.
    let crate::netlist_preparation::dependencies::ExpandedManualDependencies {
        expanded,
        canonical_origin,
        dependencies: sealed_source_dependencies,
        source_lines,
    } = expand_manual_dependencies(
        &sealed_hdl.source,
        origin,
        manual.stored,
        &include_search,
        &sealed_models,
        &|location| sealed_hdl.included_line(location),
        inputs.execution_limits(),
    )
    .map_err(|error| inputs.too_big(error))?;
    PreparationError::check_abort(abort)?;
    let source_lines = source_lines.map(|lines| (lines, expanded.clone()));
    let crate::netlist_preparation::SealedDeckHdl {
        runtimes: deck_hdl_runtimes,
        dependencies: deck_hdl_dependencies,
        ..
    } = sealed_hdl;
    Ok(ExpandedManualDeck {
        expanded,
        canonical_origin,
        sealed_source_dependencies,
        external_veriloga_runtimes,
        deck_hdl_runtimes,
        deck_hdl_dependencies,
        source_lines,
    })
}

pub fn build_prepared_manual_deck<R, A>(
    inputs: &RunPreparationInputs<'_, R, A>,
    manual: ManualSourceInputs<'_>,
) -> Result<PreparedRunSnapshot, PreparationError> {
    build_prepared_manual_deck_with_abort(inputs, manual, &rspice_core::NoAbort)
}

/// [`build_prepared_manual_deck`], stopped once `abort` is raised: between
/// its stages, and within the parse, the flattening and the seal, which poll
/// it. A deck's run prepared off the frame is stopped this way.
pub fn build_prepared_manual_deck_with_abort<R, A>(
    inputs: &RunPreparationInputs<'_, R, A>,
    manual: ManualSourceInputs<'_>,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<PreparedRunSnapshot, PreparationError> {
    build_prepared_manual_deck_reading(inputs, manual, Vec::new(), abort)
}

/// Prepare from an immutable set of editor buffers, resolving all remaining
/// files by the same search rules as a disk-only run. A failure on a card
/// names the file and line that wrote it, an included file's or the deck's,
/// so a reader can be taken there.
pub fn build_prepared_manual_deck_reading<R, A>(
    inputs: &RunPreparationInputs<'_, R, A>,
    manual: ManualSourceInputs<'_>,
    editor_sources: Vec<(std::path::PathBuf, std::sync::Arc<str>)>,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<PreparedRunSnapshot, PreparationError> {
    let root = manual.origin;
    let mut lines = None;
    prepare_manual_deck_reading(inputs, manual, editor_sources, abort, &mut lines)
        .map_err(|failure| super::source_lines::placed_failure(failure, lines.as_deref(), root))
}

/// [`build_prepared_manual_deck_reading`], its failures on the lines of the
/// deck it expanded. Once the expansion has made one, `placed` holds the map
/// that reads those lines back to the files that wrote them.
fn prepare_manual_deck_reading<R, A>(
    inputs: &RunPreparationInputs<'_, R, A>,
    manual: ManualSourceInputs<'_>,
    editor_sources: Vec<(std::path::PathBuf, std::sync::Arc<str>)>,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
    placed: &mut Option<std::sync::Arc<rspice_core::netlist::ExpandedLineMap>>,
) -> Result<PreparedRunSnapshot, PreparationError> {
    let source = manual.source;
    let origin = manual.origin;
    let ExpandedManualDeck {
        expanded,
        canonical_origin,
        mut sealed_source_dependencies,
        external_veriloga_runtimes,
        deck_hdl_runtimes,
        deck_hdl_dependencies,
        source_lines,
    } = expand_manual_deck(inputs, &manual, true, editor_sources, abort)?;
    // A sealed Verilog-A source is a dependency like an include: the run
    // refuses to dispatch once the host no longer gives the bytes it sealed.
    sealed_source_dependencies.extend(deck_hdl_dependencies);
    PreparationError::check_abort(abort)?;
    // The files the deck's `.LOADBIAS` cards name, from beside it, or among
    // the files kept with a deck the project keeps as text. Each card stays
    // on its line as a comment, so the deck's lines still read back to the
    // files that wrote them.
    let (expanded, source_lines) = match crate::preparation::bias_files::read_loads(
        &expanded,
        &|name| match manual.stored {
            Some(stored) => crate::preparation::bias_files::read_kept(name, stored, source),
            None => crate::preparation::bias_files::read_beside(name, origin, "deck"),
        },
        inputs.execution_limits(),
        abort,
    )? {
        Some(loads) => (
            loads.joined(&expanded),
            source_lines.map(|(lines, mapped)| (lines, loads.commented(&mapped))),
        ),
        None => (expanded, source_lines),
    };
    // A card's line in the deck as expanded, read back to the file and line
    // that wrote it; in a Spectre root, as the root counts it, without the
    // title the expansion wrote.
    let lines = source_lines.as_ref().and_then(|(lines, expansion)| {
        super::source_lines::aligned_line_map(lines, expansion, &expanded)
    });
    placed.clone_from(&lines);
    // One parse and one flattening serve the model checks, the deck's own
    // warnings (a dropped control command, a shadowed definition), which the
    // run advises as a headless run of the same deck does, and the snapshot
    // that seals the run. Each warning is worded as the engine words the
    // parse warnings it also logs, "line 5: …", so a run can tell the engine
    // repeating one from news.
    let parsed = match parse_executable(&expanded, inputs.execution_limits(), abort) {
        Ok(parsed) => parsed,
        Err(error) => {
            // A deck that included files is refused where the card that
            // failed can still be named by the file and line that wrote it;
            // a deck past a limit has no such card.
            if let rspice_core::netlist::ParseWithAbortError::Parse(failure) = &error
                && !matches!(failure, rspice_core::netlist::ParseError::ResourceLimit(_))
                && let Some(lines) = &lines
            {
                return Err(super::source_lines::located_parse_failure(failure, lines));
            }
            return Err(inputs.too_big(unparsed_executable_source(error)));
        }
    };
    // A warning names its card's line as the refusals do.
    let mut advisories: Vec<String> = parsed
        .diagnostics
        .iter()
        .map(|diagnostic| match diagnostic.line {
            0 => diagnostic.message.clone(),
            line => {
                let warning = format!("line {line}: {}", diagnostic.message);
                match &lines {
                    Some(lines) => super::source_lines::located_warning(warning, lines),
                    None => warning,
                }
            }
        })
        .collect();
    // What only the flattening finds names its card by its file and line.
    let located = |refusal| match &lines {
        Some(lines) => super::source_lines::located_refusal(refusal, lines),
        None => refusal,
    };
    let hierarchy = inputs.flattened(parsed, abort).map_err(located)?;
    // A `.WAVE` file lands beside the deck, which a run in the browser does not have.
    let output_folder = source_directory(manual.output_file(inputs.project).as_deref());
    crate::netlist_preparation::wave_files::refuse_unwritable(
        &hierarchy.parsed,
        output_folder.as_deref(),
    )?;
    let deck_outputs = super::DeckOutputs::of(&hierarchy.parsed);
    reject_unresolved_deck_models_in(&hierarchy.parsed, &hierarchy.flattened).map_err(located)?;
    let project_model_sources = prepared_project_model_sources_of(inputs.models, &hierarchy)?;
    let project_veriloga_runtimes = project_veriloga_runtimes_referenced_by_parsed(
        inputs.project.id(),
        inputs.project_sources,
        inputs.compilation,
        &expanded,
        &hierarchy.parsed,
    )?
    .try_merge(external_veriloga_runtimes)
    .and_then(|runtimes| runtimes.try_merge(deck_hdl_runtimes))
    .map_err(|error| PreparationError::new(PreparationStage::ModelBindings, error))?;
    let definitions = inputs
        .analysis
        .sim_setup
        .analysis_plan
        .as_ref()
        .and_then(|plan| inputs.plan_data(plan.id()))
        .map_or(&[][..], |payload| {
            payload.specification_definitions.as_slice()
        });
    let measurement_references =
        crate::measurement_references::PreparedMeasurementReferences::capture_of_parsed(
            &expanded,
            &hierarchy.parsed,
            definitions,
            inputs.execution_limits(),
        )
        .map_err(|error| PreparationError::new(PreparationStage::SourceChecks, error))?;
    PreparationError::check_abort(abort)?;
    if let Some(refusal) = crate::netlist_preparation::included_hdl_source_refusal(
        &expanded,
        &sealed_source_dependencies,
        &crate::netlist_preparation::UnreadLines::of_parsed(&hierarchy.parsed),
    ) {
        return Err(refusal);
    }
    crate::netlist_preparation::reject_deferred_external_sources_with_abort(
        &expanded,
        &hierarchy.parsed,
        &project_veriloga_runtimes,
        &measurement_references,
        inputs.execution_limits(),
        abort,
    )?;
    // The files the deck's code models read, from beside the deck, held
    // only while reading a `.PSS` elaborates it.
    let data_files = crate::data_files::PreparedDataFiles::capture_with_hdl(
        &expanded,
        origin.and_then(Path::parent),
        [&project_veriloga_runtimes],
        inputs.execution_limits(),
        abort,
    )
    .map_err(|error| inputs.too_big(error))?;
    advisories.extend(crate::data_files::bridge_file_advice(
        &expanded,
        origin.and_then(Path::parent),
        inputs.execution_limits(),
        abort,
    )?);
    let _data_files = manual_deck::has_pss_card(&hierarchy.parsed)
        .then(|| data_files.hold(inputs.execution_limits()))
        .transpose()
        .map_err(|error| PreparationError::new(PreparationStage::SourceChecks, error))?;
    let queued_tasks = queue_manual_deck(
        &expanded,
        &hierarchy.parsed,
        &project_veriloga_runtimes,
        inputs.execution_limits(),
        abort,
    )
    .map_err(|error| {
        // A card an included file wrote is named by that file and line, as
        // a parse of the files names it.
        let messages = error
            .into_messages()
            .into_iter()
            .map(|message| match &lines {
                Some(lines) => super::source_lines::located_parse_message(message, lines),
                None => message,
            });
        PreparationError::new(
            PreparationStage::SourceChecks,
            messages.collect::<Vec<_>>().join("; "),
        )
    })?;
    PreparationError::check_abort(abort)?;
    let source_digest = manual_executable_source_digest(&expanded);
    let mut tasks = prepare_manual_tasks(source_digest, inputs.project.revision(), queued_tasks)?;
    let reference_temperature_celsius =
        crate::netlist_preparation::stated_temperature_celsius(&hierarchy.parsed);
    attach_family_members(
        &mut tasks,
        &expanded,
        &hierarchy.parsed,
        reference_temperature_celsius,
        inputs.execution_limits(),
    )?;
    let analysis_config_digests = tasks
        .iter()
        .map(PreparedTask::config_digest)
        .collect::<Vec<_>>();
    let dependency_closure_digest =
        crate::execution_identity::sealed_dependency_closure_digest(&sealed_source_dependencies);
    let receipt_digest = manual_source_receipt_digest(
        source,
        &expanded,
        canonical_origin.as_deref(),
        dependency_closure_digest,
        &analysis_config_digests,
    );
    // What the deck its author wrote states.
    let stated = super::snapshot::stated_facts(&[source]);

    PreparedRunSnapshot::new_with_hierarchy(
        SnapshotParts {
            task_source_policy: super::snapshot::TaskSourcePolicy::AuthoredDeck,
            execution_limits: inputs.execution_limits(),
            measurement_references,
            data_files,
            hdl_deck_directory: output_folder,
            intent: SimulationRunIntent::ManualDeck,
            simulation_plan_id: None,
            project_revision: inputs.project.revision().get(),
            topology_revision: inputs.schematic_topology_revision,
            source_digest,
            reference_temperature_celsius,
            run_set: None,
            tasks,
            point_settings: Default::default(),
            executable_netlist: expanded,
            save_policy: SavePolicy::RetainEngineProducedResults,
            model_identities: Vec::new(),
            project_model_sources,
            specifications: Vec::new(),
            specification_policy:
                rspice_results::specification::PreparedSpecificationPolicy::default(),
            project_veriloga_runtimes,
            // A manual deck selects its own sections and carries its own corner
            // directives; no deck of its run is materialized for a process.
            corner_veriloga_runtimes: Default::default(),
            target: ExecutionTargetCapabilities::current(),
            receipt: RunSourceReceipt::ManualSourceCheck(receipt_digest),
            advisories,
            manual_source: Some(source.to_owned()),
            cross_probe: None,
            // A deck runs as it is written, whatever the open test's
            // S-parameter form says. Its results are exported from Results.
            touchstone_export: TouchstoneExportPolicy::disabled(),
            sealed_source_dependencies,
            configuration: None,
        },
        hierarchy,
        abort,
        &|_| {},
    )
    .map(|snapshot| {
        let snapshot = snapshot
            .with_deck_outputs(deck_outputs)
            .with_facts(stated, reference_temperature_celsius);
        match source_lines {
            Some((lines, expansion)) => snapshot.with_source_lines(&expansion, Some(lines)),
            None => snapshot,
        }
    })
}

/// What `read` makes of `parsed`, the parse of the deck `expanded` the
/// run's preparation made under the run's limits, read as a parse of its
/// own would be: its statistical draws start where the deck's own `.param`
/// draws end, and the parse is left drawn as far as it was. `None` for a
/// deck a reader parses with an `.end` added, which the parse lacks.
fn read_parsed_anew<T>(
    expanded: &str,
    parsed: &rspice_core::Netlist,
    read: impl FnOnce(&rspice_core::Netlist) -> T,
) -> Option<T> {
    crate::netlist_preparation::terminal_end_card_offset(expanded)?;
    let drawn = parsed.params.statistical_draw_count();
    parsed.params.restart_statistical_stream();
    let read = read(parsed);
    parsed.params.resume_statistical_stream_at(drawn);
    Some(read)
}

/// The analyses the deck `expanded` queues, read off `parsed`, its parse,
/// rather than parsed again ([`read_parsed_anew`]); a deck read anew is read
/// under `limits`, the limits its run executes under.
fn queue_manual_deck(
    expanded: &str,
    parsed: &rspice_core::Netlist,
    runtimes: &crate::veriloga::PreparedVerilogARuntimeSet,
    limits: rspice_core::ResourceLimits,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<Vec<QueuedAnalysis>, manual_deck::ManualDeckError> {
    read_parsed_anew(expanded, parsed, |parsed| {
        manual_deck::build_manual_deck_queue_of_parsed(parsed, runtimes)
    })
    .unwrap_or_else(|| {
        manual_deck::build_manual_deck_queue_with_abort(expanded, runtimes, limits, abort)
    })
}

/// Record on each analysis that solves one trial or point of the deck's
/// `.MC` study or `.STEP` sweep which member it solves, with the value each
/// swept axis takes at a point, and name the task after it.
///
/// A point that varies only the temperature is also a PVT point, attributed
/// against the run's reference temperature, so a specification
/// scoped to the nominal point or to a corner reads it as it reads a
/// temperature step's point. A point that varies anything else is attributed
/// to no PVT point: its condition is not one a PVT point can name.
///
/// The deck is read under `limits`, the limits its run executes under.
fn attach_family_members(
    tasks: &mut [PreparedTask],
    expanded: &str,
    parsed: &rspice_core::Netlist,
    reference_temperature_celsius: f64,
    limits: rspice_core::ResourceLimits,
) -> Result<(), PreparationError> {
    use crate::execution_options::FamilyMember;
    use rspice_results::provenance::{AnalysisResultFamilyMember, AnalysisResultStepCoordinate};
    let member_of = |task: &PreparedTask| task.queued_analysis().spec_options.member;
    if !tasks.iter().any(|task| member_of(task).is_some()) {
        return Ok(());
    }
    let refused = |error: String| {
        PreparationError::new(PreparationStage::AnalysisPlan, format!(".step: {error}"))
    };
    let points = if tasks
        .iter()
        .any(|task| matches!(member_of(task), Some(FamilyMember::StepPoint { .. })))
    {
        // The deck's parse is read again rather than the deck parsed again.
        match read_parsed_anew(expanded, parsed, |parsed| {
            crate::deck_family::step_members(parsed, &Default::default())
        }) {
            Some(members) => members,
            None => {
                let netlist = rspice_core::Netlist::parse_with_options(
                    &manual_deck::compose_manual_deck_source(expanded),
                    rspice_core::netlist::NetlistParseOptions {
                        resource_limits: limits,
                        ..Default::default()
                    },
                )
                .map_err(|error| refused(error.to_string()))?;
                crate::deck_family::step_members(&netlist, &Default::default())
            }
        }
        .map_err(refused)?
    } else {
        Vec::new()
    };
    for task in tasks {
        let mut pvt_temperature_celsius = None;
        let record = match member_of(task) {
            None => continue,
            Some(FamilyMember::MonteCarloTrial { index, .. }) => {
                AnalysisResultFamilyMember::MonteCarloTrial { index }
            }
            Some(FamilyMember::StepPoint { index }) => {
                let point = points
                    .get(index)
                    .ok_or_else(|| refused(format!("the sweep has no point {index}")))?;
                pvt_temperature_celsius = point.pvt_temperature_celsius;
                AnalysisResultFamilyMember::StepPoint {
                    index,
                    coordinate: point
                        .coordinate
                        .iter()
                        .map(|(name, value, unit)| AnalysisResultStepCoordinate {
                            name: name.clone(),
                            value: *value,
                            unit: (*unit).to_owned(),
                        })
                        .collect(),
                }
            }
        };
        task.set_family_member(record);
        if let Some(temperature_celsius) = pvt_temperature_celsius {
            task.attribute_temperature_member(temperature_celsius, reference_temperature_celsius)?;
        }
    }
    Ok(())
}

/// The folder of a run's source, the deck's file or the design's, where its
/// relative HDL file paths resolve, as `rspice run` resolves them beside its
/// deck, and where the files it writes go: `None` for a source not saved to
/// a file, whose HDL paths resolve against the working directory.
pub(crate) fn source_directory(source: Option<&Path>) -> Option<std::path::PathBuf> {
    let directory = source?
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())?;
    Some(
        directory
            .canonicalize()
            .unwrap_or_else(|_| directory.to_path_buf()),
    )
}

pub fn touchstone_export_policy<'a>(
    dialog: &rspice_simulation_contract::sp_draft::SpDialogState,
    schematic: &rspice_design::schematic::document::SchematicDocument,
    tasks: impl IntoIterator<Item = &'a QueuedAnalysis>,
    design_file: Option<&Path>,
) -> Result<TouchstoneExportPolicy, PreparationError> {
    if !tasks
        .into_iter()
        .any(|task| matches!(&task.spec, AnalysisSpec::SParameter { .. }))
    {
        return Ok(TouchstoneExportPolicy::disabled());
    }

    crate::preparation::touchstone::touchstone_export_policy_for_dialog(
        dialog,
        schematic,
        design_file,
    )
}

/// [`reject_unresolved_models_in`], for a reader who has the deck itself:
/// the refusal is at the card of the first part it names.
pub(crate) fn reject_unresolved_deck_models_in(
    parsed: &rspice_core::Netlist,
    flattened: &rspice_core::netlist::FlattenedNetlist,
) -> Result<(), PreparationError> {
    let remedy = |parts: usize| {
        if parts == 1 {
            "Add a .model or .subckt line that defines it to the deck, or a .include line for the \
             file that does."
        } else {
            "Add .model or .subckt lines that define them to the deck, or .include lines for the \
             files that do."
        }
    };
    reject_models_in(parsed, flattened, remedy).map_err(|refusal| {
        let words = refusal.message().to_owned();
        let part = words.split(' ').next().unwrap_or_default();
        let Some(place) = parsed.place_of_part(part) else {
            return refusal;
        };
        let finding = place.words(part, &words);
        let refusal = refusal
            .said_as(place.message(part, &words))
            .finding_ending(&finding);
        if place.card.path.is_some() {
            refusal.written_at(place.card)
        } else {
            refusal.at_line(Some(place.card.line))
        }
    })
}

/// Refuse a deck whose devices name a model nothing defines, from the
/// flattening its preparation already made. Every such part is named.
pub(crate) fn reject_unresolved_models_in(
    parsed: &rspice_core::Netlist,
    flattened: &rspice_core::netlist::FlattenedNetlist,
) -> Result<(), PreparationError> {
    reject_models_in(parsed, flattened, |parts| {
        if parts == 1 {
            "Add a model file that defines it, or define it in the design with a .model or \
             .subckt line."
        } else {
            "Add a model file that defines them, or define them in the design with .model or \
             .subckt lines."
        }
    })
}

/// The refusal of the parts whose model nothing defines, each named, and
/// after them what `remedy` says to do about that many.
fn reject_models_in(
    parsed: &rspice_core::Netlist,
    flattened: &rspice_core::netlist::FlattenedNetlist,
    remedy: impl FnOnce(usize) -> &'static str,
) -> Result<(), PreparationError> {
    let unresolved =
        rspice_core::netlist::unresolved_flattened_device_model_references(parsed, flattened);
    if unresolved.is_empty() {
        return Ok(());
    }
    let listed = unresolved
        .iter()
        .map(|reference| {
            format!(
                "{} ({}) references unknown model '{}'",
                reference.element, reference.device_kind, reference.model
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let remedy = remedy(unresolved.len());
    Err(PreparationError::new(
        PreparationStage::ModelBindings,
        format!("{listed}. {remedy}"),
    ))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static MODEL_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many decks this thread has flattened to judge the models they name
/// ([`unresolved_models_refusal`]), so a test can hold a frame to none.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn model_checks_on_this_thread() -> usize {
    MODEL_CHECKS.with(std::cell::Cell::get)
}

/// What Run refuses in `executable_netlist`, a design's deck with its
/// includes read into it, when a device names a model nothing defines: the
/// refusal Run's preparation makes, in its words. `None` when every model is
/// defined, and when the deck does not parse or flatten, which Run reports
/// on its own.
pub fn unresolved_models_refusal(executable_netlist: &str) -> Option<PreparationError> {
    let limits = rspice_core::ResourceLimits::default();
    let parsed = crate::netlist_preparation::parse_executable(
        executable_netlist,
        limits,
        &rspice_core::NoAbort,
    )
    .ok()?;
    // As Run flattens it: the statistical draws restarted, so the devices
    // read are the ones its model bins resolve.
    parsed.params.restart_statistical_stream();
    #[cfg(any(test, feature = "test-support"))]
    MODEL_CHECKS.with(|count| count.set(count.get() + 1));
    let flattened = rspice_core::netlist::flatten_netlist_with_models_config_with_abort(
        &parsed,
        rspice_core::netlist::FlattenerConfig {
            max_depth: limits.max_hierarchy_depth,
            max_elements: limits.max_flattened_elements,
            ..Default::default()
        },
        &rspice_core::NoAbort,
    )
    .ok()?;
    reject_unresolved_models_in(&parsed, &flattened).err()
}

fn append_model_execution_plan_identity(
    plan: &rspice_model_library::ModelExecutionPlan,
    identities: &mut Vec<ModelSourceIdentity>,
) {
    let selections = plan
        .selected_library_corners()
        .iter()
        .map(|(library, corner)| format!("{library}={}", corner.as_deref().unwrap_or("top-level")))
        .collect::<Vec<_>>()
        .join(",");
    identities.push(ModelSourceIdentity::new(
        format!(
            "model-execution-plan/{}-bindings/{selections}",
            plan.bindings().len()
        ),
        plan.digest(),
    ));
}

/// The S-parameter settings a run's Touchstone export follows: the plan's
/// first enabled S-parameter analysis, or the defaults when it has none.
fn plan_sparameter_draft(
    setup: &rspice_simulation_contract::setup_state::SimulationSetup,
) -> rspice_simulation_contract::sp_draft::SpDialogState {
    match setup
        .first_enabled_instance_of(
            rspice_simulation_contract::analysis_kind::AnalysisKind::SParameter,
        )
        .map(|instance| instance.draft())
    {
        Some(rspice_simulation_contract::analysis_draft::AnalysisDraft::SParameter(draft)) => {
            draft.clone()
        }
        _ => rspice_simulation_contract::sp_draft::SpDialogState::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worker_ceiling_is_the_only_limit_a_preference_moves() {
        let shipped = rspice_core::ResourceLimits::default();
        let limits = execution_limits_for(Some(6), None);

        assert_eq!(limits.max_parallel_workers, 6);
        // Everything a run is allowed to materialize stays where the build
        // put it. A reader asking for fewer threads is not asking for a
        // larger netlist, more result values, or a deeper hierarchy.
        assert_eq!(limits.max_netlist_bytes, shipped.max_netlist_bytes);
        assert_eq!(limits.max_result_values, shipped.max_result_values);
        assert_eq!(limits.max_hierarchy_depth, shipped.max_hierarchy_depth);
        assert_eq!(limits.max_batch_runs, shipped.max_batch_runs);
    }

    /// Choosing nothing on a host that cannot say its memory produces the
    /// shipped limits *exactly*.
    #[test]
    fn choosing_no_ceiling_leaves_the_shipped_limits_untouched() {
        assert_eq!(
            execution_limits_for(None, None),
            rspice_core::ResourceLimits::default()
        );
    }

    /// A desktop run's counts follow the machine's memory, and the run's
    /// worker ceiling still applies over them.
    #[test]
    fn a_machines_memory_sizes_the_counts_a_run_may_materialize() {
        let gigabytes = 1024 * 1024 * 1024;
        let limits = execution_limits_for(
            Some(3),
            Some(MachineMemory {
                installed_bytes: 32 * gigabytes,
                free_bytes: 4 * gigabytes,
            }),
        );
        let shipped = rspice_core::ResourceLimits::default();
        assert_eq!(limits.max_parallel_workers, 3);
        assert!(limits.max_flattened_elements > 4 * shipped.max_flattened_elements);
        assert!(limits.max_netlist_bytes > 4 * shipped.max_netlist_bytes);
        assert_eq!(limits.max_hierarchy_depth, shipped.max_hierarchy_depth);
    }

    /// Everything a manual deck's preparation borrows, empty: no project, no
    /// models, no libraries, as a deck opened on its own has.
    #[derive(Default)]
    struct ManualDeckFixture {
        sim_setup: rspice_simulation_contract::setup_state::SimulationSetup,
        schematic: rspice_design::schematic::document::SchematicDocument,
        selected: std::collections::HashSet<u64>,
        project: rspice_project_contract::ProjectDescriptor,
        models: rspice_model_library::ModelCatalog,
        libraries: rspice_design::library::LibraryCatalog,
        project_sources: rspice_design::project_sources::ProjectSourceRegistry,
        design_management: rspice_design_model::design_management::DesignManagementCatalog,
        configuration_sets: rspice_design::configuration_set::ConfigurationSetCatalog,
        transient: rspice_results::transient_checkpoint::TransientCheckpointLibrary,
    }

    impl ManualDeckFixture {
        fn inputs(&self) -> RunPreparationInputs<'_, (), ()> {
            RunPreparationInputs {
                analysis: AnalysisInputs {
                    sim_setup: &self.sim_setup,
                    schematic: &self.schematic,
                    testbench: &self.schematic,
                    selected_components: &self.selected,
                    selection_occurrence: None,
                    runs: &[],
                    active_run: None,
                    project_revision: self.project.revision(),
                    plan_payloads: &[],
                },
                project: &self.project,
                models: &self.models,
                libraries: &self.libraries,
                project_sources: &self.project_sources,
                design_management: &self.design_management,
                configuration_sets: &self.configuration_sets,
                source_data: NetlistSourceData::project(
                    &crate::netlist_gen::FixtureSourceFiles,
                    None,
                    rspice_design::stimulus_library::library::StimulusLibrary::empty(),
                ),
                schematic_topology_revision: 0,
                imported_transient_checkpoints: &self.transient,
                max_parallel_workers: None,
                machine_memory: None,
                library_folders: &[],
                compilation: None,
                design_checks: rspice_design::drc::DrcConfig::default(),
                retention: rspice_simulation_contract::output_policy::RunRetention::DEFAULT,
            }
        }
    }

    fn manual<'a>(source: &'a str, origin: &'a Path) -> ManualSourceInputs<'a> {
        ManualSourceInputs {
            source,
            origin: Some(origin),
            stored: None,
        }
    }

    /// A manual deck's `.hdl` line used to be refused on the prepared route
    /// as an unsealed external source. Its file is now read from beside the
    /// deck, sealed, and named by key in the deck the run executes; the read
    /// is a dependency of the run, and a file that cannot be read is refused
    /// with its line before anything is solved. A source line of an included
    /// file is sealed too, read relative to that file.
    #[test]
    fn a_manual_decks_verilog_a_source_is_sealed_on_the_prepared_route() {
        let dir = std::env::temp_dir().join(format!("rspice-manual-hdl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the deck directory");
        std::fs::write(
            dir.join("vres.va"),
            "`include \"disciplines.vams\"\nmodule vres(p, n);\n  inout p, n;\n  electrical p, n;\n  \
             parameter real r = 1k;\n  analog I(p, n) <+ V(p, n) / r;\nendmodule\n",
        )
        .expect("write the model");
        let deck_path = dir.join("divider.cir");
        let deck =
            "divider\n.hdl \"vres.va\" vres\nV1 in 0 1\nR1 in out 1k\nX1 out 0 vres\n.op\n.end\n";
        let fixture = ManualDeckFixture::default();
        let inputs = fixture.inputs();

        let snapshot = build_prepared_manual_deck(&inputs, manual(deck, &deck_path))
            .unwrap_or_else(|error| panic!("the deck prepares: {error}"));
        let executable = snapshot.executable_netlist();
        assert!(
            executable.contains(".veriloga \"__rspice_project__/deck/")
                && executable.contains("/vres/vres/vres.va\" vres"),
            "{executable}"
        );
        assert!(!executable.contains(".hdl"), "{executable}");
        let [dependency] = snapshot.sealed_source_dependencies() else {
            panic!(
                "one dependency, saw {:?}",
                snapshot.sealed_source_dependencies()
            );
        };
        assert_eq!(dependency.requested_path(), "vres.va");
        assert_eq!(dependency.directive_line(), 2);

        let missing = deck.replace("vres.va", "gone.va");
        let error = build_prepared_manual_deck(&inputs, manual(&missing, &deck_path))
            .expect_err("a file that cannot be read is refused");
        assert_eq!(error.line(), Some(2), "{error}");
        assert!(error.to_string().contains("gone.va"), "{error}");

        // A source line an included file holds is read relative to that file
        // and sealed where the expansion puts it; the include and the source
        // are both dependencies of the run.
        std::fs::create_dir_all(dir.join("models")).expect("create the model directory");
        std::fs::rename(dir.join("vres.va"), dir.join("models").join("vres.va"))
            .expect("move the model beside its include");
        std::fs::write(
            dir.join("models").join("sub.inc"),
            "* models\n.hdl \"vres.va\" vres\n",
        )
        .expect("write the include");
        let included = "divider\n.include \"models/sub.inc\"\nV1 in 0 1\nR1 in out 1k\n\
                        X1 out 0 vres\n.op\n.end\n";
        let snapshot = build_prepared_manual_deck(&inputs, manual(included, &deck_path))
            .unwrap_or_else(|error| panic!("the included source line is sealed: {error}"));
        let executable = snapshot.executable_netlist();
        assert!(
            executable.contains("/vres/vres/vres.va\" vres") && !executable.contains(".hdl"),
            "{executable}"
        );
        let read: Vec<&str> = snapshot
            .sealed_source_dependencies()
            .iter()
            .map(|dependency| dependency.requested_path())
            .collect();
        assert!(
            read.contains(&"models/sub.inc") && read.iter().any(|path| path.ends_with("vres.va")),
            "{read:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The models an exported deck names are judged over one flattening of
    /// it, as Run's preparation judges them over its own.
    #[test]
    fn judging_a_decks_models_flattens_it_once() {
        let deck = "judged\n.subckt cell a b\nD1 a b nosuch\n.ends\n\
                    X1 in 0 cell\nX2 in 0 cell\nV1 in 0 1\n.op\n.end\n";
        let (flattenings, checks) = (
            rspice_core::netlist::flattenings_on_this_thread(),
            model_checks_on_this_thread(),
        );
        let refusal = unresolved_models_refusal(deck).expect("Run refuses the diodes");
        assert!(
            refusal
                .message()
                .contains("X2.D1 (Diode) references unknown model 'NOSUCH'"),
            "{}",
            refusal.message()
        );
        assert_eq!(
            rspice_core::netlist::flattenings_on_this_thread() - flattenings,
            1
        );
        assert_eq!(model_checks_on_this_thread() - checks, 1);
    }

    /// A deck whose part names a model nothing defines is refused at the
    /// part's own card, in the file that holds it, and so is one whose part
    /// has a value that cannot be worked out.
    #[test]
    fn a_deck_is_refused_at_the_card_that_is_wrong_in_the_file_that_holds_it() {
        let dir = std::env::temp_dir().join(format!("rspice-card-place-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the deck directory");
        let path = dir.join("top.cir");
        let deck = "top\n.include cell.inc\nV1 in 0 1\nX1 in 0 cell\n.op\n.end\n";
        for (body, said) in [
            (
                "D1 a b nosuch",
                "X1.D1 (Diode) references unknown model 'NOSUCH'",
            ),
            ("R1 a b {2*zz}", "X1.R1: Undefined parameter: ZZ"),
        ] {
            std::fs::write(
                dir.join("cell.inc"),
                format!("* cells\n.subckt cell a b\n{body}\n.ends\n"),
            )
            .expect("write the include");
            let fixture = ManualDeckFixture::default();
            let refusal = build_prepared_manual_deck(&fixture.inputs(), manual(deck, &path))
                .err()
                .expect("the deck is refused");
            let source = refusal.source_location().expect("the card is placed");
            assert_eq!(source.line, 3, "{refusal:?}");
            assert!(
                source
                    .path
                    .as_ref()
                    .is_some_and(|path| path.ends_with("cell.inc")),
                "{source:?}"
            );
            let finding = refusal.finding();
            assert!(
                finding.starts_with(said)
                    && finding.contains(" (used by X1 at ")
                    && finding.ends_with("top.cir:4)"),
                "{finding}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A deck of `fanout`^`levels` resistors placed through `levels`
    /// subcircuits, written beside the other test decks as `name`.
    fn nested_deck(name: &str, fanout: usize, levels: usize) -> (String, std::path::PathBuf) {
        let mut deck = format!("{name}\n.subckt l{levels} a b\nR1 a b 1k\n.ends\n");
        for level in (1..levels).rev() {
            deck.push_str(&format!(".subckt l{level} a b\n"));
            for at in 0..fanout {
                deck.push_str(&format!("X{at} a b l{}\n", level + 1));
            }
            deck.push_str(".ends\n");
        }
        for at in 0..fanout {
            deck.push_str(&format!("X{at} in 0 l1\n"));
        }
        deck.push_str("V1 in 0 1\n.op\n.end\n");
        let dir = std::env::temp_dir().join(format!("rspice-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the deck directory");
        let path = dir.join(format!("{name}.cir"));
        std::fs::write(&path, &deck).expect("write the deck");
        (deck, path)
    }

    /// Flattening is what a large design costs to prepare. Every check of
    /// the devices a deck holds, and the snapshot that seals its run, read
    /// the one flattening its preparation makes.
    #[test]
    fn preparing_a_deck_flattens_its_hierarchy_once() {
        let (deck, path) = nested_deck("flattened-once", 4, 3);
        let fixture = ManualDeckFixture::default();
        let inputs = fixture.inputs();
        let before = rspice_core::netlist::flattenings_on_this_thread();
        build_prepared_manual_deck(&inputs, manual(&deck, &path))
            .unwrap_or_else(|error| panic!("the deck prepares: {error}"));
        assert_eq!(
            rspice_core::netlist::flattenings_on_this_thread() - before,
            1
        );
    }

    /// A run of the reader's own design is bounded by their machine, not by
    /// the count the engine ships for input it did not write: a design past
    /// that count prepares on a machine with memory for it; one that needs
    /// more than is free and fits what is installed prepares saying so,
    /// for the reader to start; and one the machine has not the memory for
    /// is refused before it runs, saying what it needs and what there is.
    #[test]
    fn a_design_is_bounded_by_the_machine_it_runs_on() {
        let gigabytes = 1024 * 1024 * 1024;
        let shipped = rspice_core::ResourceLimits::default().max_flattened_elements;
        let (deck, path) = nested_deck("machine-sized", 64, 3);
        assert!(64 * 64 * 64 > shipped);
        let fixture = ManualDeckFixture::default();
        let roomy = RunPreparationInputs {
            machine_memory: Some(MachineMemory {
                installed_bytes: 16 * gigabytes,
                free_bytes: 8 * gigabytes,
            }),
            ..fixture.inputs()
        };
        let snapshot = build_prepared_manual_deck(&roomy, manual(&deck, &path))
            .unwrap_or_else(|error| panic!("the machine holds the design: {error}"));
        assert!(snapshot.execution_limits().max_flattened_elements > shipped);
        assert_eq!(snapshot.memory_warning(), None);

        let busy = MachineMemory {
            installed_bytes: 16 * gigabytes,
            free_bytes: gigabytes / 2,
        };
        let busy_inputs = RunPreparationInputs {
            machine_memory: Some(busy),
            ..fixture.inputs()
        };
        let waiting = build_prepared_manual_deck(&busy_inputs, manual(&deck, &path))
            .unwrap_or_else(|error| panic!("the machine installs enough: {error}"));
        let warning = waiting
            .memory_warning()
            .expect("half a gigabyte free does not hold the design");
        assert_eq!(warning.memory, busy);
        assert_eq!(waiting.metadata().memory_warning, Some(warning));
        assert_eq!(
            warning.message(),
            "This design's 262,145 devices need about 768 MB of memory; 512 MB of 16.0 GB is \
             free. Other programs slow while it runs."
        );

        // A machine too small to lift the shipped count, and a design
        // within that count that needs more than the machine has.
        let (deck_within, path_within) = nested_deck("machine-small", 60, 3);
        let small = RunPreparationInputs {
            machine_memory: Some(MachineMemory {
                installed_bytes: gigabytes / 2,
                free_bytes: gigabytes / 4,
            }),
            ..fixture.inputs()
        };
        let refused = build_prepared_manual_deck(&small, manual(&deck_within, &path_within))
            .expect_err("512 MB does not hold the design");
        assert_eq!(
            refused.message(),
            "This design has 216,001 devices. Running it needs about 633 MB of memory, more than \
             the 512 MB this computer has. Run it on a computer with more memory."
        );

        // Without a machine to size them by, the shipped count still holds.
        let refused = build_prepared_manual_deck(&fixture.inputs(), manual(&deck, &path))
            .expect_err("the shipped count does not hold the design");
        assert!(refused.resource_limit().is_some(), "{refused}");
    }

    mod deck_scattering;
    mod unsaved_spectre;
}
