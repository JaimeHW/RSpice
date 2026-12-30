//! Preparing a run.
//!
//! Resolves everything a run needs before it starts — the deck, its
//! includes, the sealed model set, and the export policy — so the run either
//! begins fully determined or is refused with a reason.

use rspice_simulation_contract::run_setup::TestSetup;
use std::collections::HashSet;
#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

use super::*;
use crate::simulation::execution::AuthorizedRunDispatch;
use crate::simulation::execution::PreparationError;
use crate::simulation::execution::PreparationStage;
use crate::simulation::execution::PreparedRunMetadata;
use crate::simulation::execution::PreparedRunSnapshot;
#[cfg(test)]
use crate::simulation::execution::TouchstoneExportPolicy;
use crate::state::CampaignMemberRefusal;
use rspice_app_state::workbench::app_state::diagnostic_store::producers::RefusedMember;
use rspice_vocabulary::canonical::content_digest;

#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
#[cfg(test)]
mod ground_expression_tests;
#[cfg(test)]
pub(crate) mod measurement_tests;

use rspice_simulation::model_sources::named_model_sources;
#[cfg(test)]
use rspice_simulation::netlist_preparation::dependencies::expand_generated_dependencies;
use rspice_simulation::netlist_preparation::dependencies::expand_generated_dependencies_with_sealed_sources;
use rspice_simulation::netlist_preparation::measurements;
#[cfg(test)]
use rspice_simulation::netlist_preparation::{
    contains_external_include_directive, reject_deferred_external_sources_with_project_runtimes,
    validated_executable_hierarchy,
};
use rspice_simulation::output_contract::selection::{
    design_probes, effective_plan_saved_outputs, projection_occurrence_nets,
};
use rspice_simulation::project_veriloga::preparation::external_veriloga_source_names;
#[cfg(test)]
use rspice_simulation::project_veriloga::preparation::{
    prepared_configuration_veriloga_runtimes, prepared_model_library_veriloga_runtimes,
};

/// Let the deck find the data files its sources name.
///
/// Project-relative references resolve against the project's folder; an
/// unsaved project has none, so its references stay as written and the netlist
/// generator refuses the ones a run could not read. The stimulus library goes with
/// it, so a file-backed source whose named table is not reachable runs from the
/// copy its definition retains instead of being refused.
fn project_netlist_source_data(
    model: &Model,
) -> rspice_simulation::netlist_gen::NetlistSourceData<'_> {
    crate::simulation::table_route::project_source_data(
        model.workspace.content.project.data_root(),
        &model.workspace.content.stimulus_library,
    )
    .with_model_files(model.model_library_manager.catalog())
}

/// The configuration catalog the active plan's runs elaborate under, or the
/// refusal that a plan naming a deleted configuration is.
fn plan_configuration_sets(
    model: &Model,
) -> Result<crate::state::workspace::PlanConfigurationSets<'_>, PreparationError> {
    model
        .workspace
        .plan_configuration_sets(model.sim_setup.design())
        .map_err(|error| PreparationError::new(PreparationStage::DesignChecks, error.to_string()))
}

/// The design the active plan's runs execute, or why they cannot: a test
/// whose cell is gone says so in the words Run refuses it with.
fn plan_projection(
    model: &Model,
) -> Result<rspice_design::projection::ConfigurationExecutionProjection, PreparationError> {
    model.plan_execution_projection().map_err(|error| {
        let gone = model
            .plan_root_refusal()
            .filter(|refusal| matches!(refusal, crate::state::PlanRootRefusal::Gone { .. }));
        PreparationError::new(
            PreparationStage::DesignChecks,
            gone.map_or_else(|| error.to_string(), |gone| gone.run_sentence()),
        )
    })
}

type RunPreparationInputs<'a> = crate::simulation::execution::preparation::RunPreparationInputs<
    'a,
    crate::state::SimulationRun,
    crate::state::AnalysisResult,
>;

pub fn run_preparation_inputs(state: &impl RunHost) -> RunPreparationInputs<'_> {
    run_preparation_inputs_in(state.model(), state.veriloga_compilation())
}

/// [`run_preparation_inputs`], read from the model and the receipt of the
/// project's current Verilog-A compilation.
pub fn run_preparation_inputs_in<'a>(
    model: &'a Model,
    compilation: Option<&'a rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt>,
) -> RunPreparationInputs<'a> {
    run_preparation_inputs_reading(
        model,
        compilation,
        &crate::simulation::table_route::SourceFiles,
    )
}

/// [`run_preparation_inputs_in`], with the data files read through `files`.
fn run_preparation_inputs_reading<'a>(
    model: &'a Model,
    compilation: Option<&'a rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt>,
    files: &'a dyn rspice_simulation::netlist_gen::NetlistSourceHost,
) -> RunPreparationInputs<'a> {
    let schematic =
        rspice_design::projection::ProjectionSource::projection_source(&model.schematic);
    RunPreparationInputs {
        analysis: analysis_inputs(model),
        project: &model.workspace.content.project,
        models: model.model_library_manager.catalog(),
        libraries: model.library_manager.catalog(),
        project_sources: &model.workspace.content.project_sources,
        design_management: &model.workspace.content.design_management,
        configuration_sets: &model.workspace.content.configuration_sets,
        source_data: project_netlist_source_data(model).with_files(files),
        schematic_topology_revision: schematic.schematic.topology_version(),
        imported_transient_checkpoints: &model.simulation.retained.imported_transient_checkpoints,
        max_parallel_workers: model.preferences.solver_worker_limit(),
        machine_memory: super::machine_memory::machine_memory(),
        library_folders: model.library_folders(),
        compilation,
        design_checks: model.configured_root_design_check_config(),
        retention: model.run_retention(),
    }
}

/// What preparing the run set reads from the session, frozen at the press.
///
/// Owned, so the preparation can run on a worker while the reader goes on
/// editing. Each field is a copy of what [`run_preparation_inputs`] borrows,
/// and [`FrozenRunInputs::view`] lends it back in the same shape, so the run
/// prepared from it is the run the synchronous path prepares from the state it
/// was copied from. Freezing copies the design and setup, not the work: the
/// retained runs' samples are shared rather than copied, and no model file is
/// read, no deck generated and nothing parsed until the worker prepares.
pub(crate) struct FrozenRunPreparation {
    projection: rspice_design::projection::ConfigurationExecutionProjection,
    inputs: FrozenRunInputs,
    /// The open test's setup at the press, which the run keeps.
    setup: Option<TestSetup>,
    /// What the run reads beside its test at the press.
    read: DesignRead,
}

/// What a run reads beside its test, as it keeps it.
struct DesignRead {
    /// The design, by its digest, with every stimulus it reads folded in.
    design: Option<crate::product::ContentDigest>,
    /// Each source that reads a stimulus.
    stimuli: Vec<rspice_results::run_setup::RunStimulus>,
    /// The sources of its models, but for the project's own models, which
    /// the deck it runs names.
    models: Vec<rspice_results::run_setup::RunSource>,
}

impl DesignRead {
    /// What a run of `model`'s open test on `projection`'s design reads.
    fn of(
        model: &Model,
        projection: &rspice_design::projection::ConfigurationExecutionProjection,
    ) -> Self {
        let (design, stimuli) = model.design_read(projection, model.open_test_choices());
        Self {
            design,
            stimuli,
            models: model.model_sources_read(projection, &model.sim_setup.model_file_choices),
        }
    }
}

struct FrozenRunInputs {
    sim_setup: SimulationSetup,
    schematic: rspice_design::schematic::document::SchematicDocument,
    /// The top drawing of the design the test runs, unless it is the open
    /// one.
    testbench: Option<rspice_design::schematic::document::SchematicDocument>,
    schematic_topology_revision: u64,
    selected_components: HashSet<u64>,
    selection_occurrence: Option<rspice_design::occurrence::DocumentOccurrence>,
    runs: Vec<crate::state::SimulationRun>,
    /// Which of `runs` the session had active.
    active_run: Option<usize>,
    plan_payloads: Vec<rspice_simulation_contract::plan_payload::SimulationPlanPayloadRecord>,
    project: crate::state::ProjectDescriptor,
    models: rspice_model_library::ModelCatalog,
    libraries: rspice_design::library::LibraryCatalog,
    project_sources: rspice_design::project_sources::ProjectSourceRegistry,
    design_management: rspice_design_model::design_management::DesignManagementCatalog,
    configuration_sets: rspice_design::configuration_set::ConfigurationSetCatalog,
    stimulus_library: rspice_design::stimulus_library::library::StimulusLibrary,
    imported_transient_checkpoints:
        rspice_results::transient_checkpoint::TransientCheckpointLibrary,
    max_parallel_workers: Option<usize>,
    machine_memory: Option<rspice_simulation::execution::preparation::MachineMemory>,
    library_folders: Vec<std::path::PathBuf>,
    compilation: Option<rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt>,
    design_checks: rspice_design::drc::DrcConfig,
    retention: rspice_simulation_contract::output_policy::RunRetention,
    /// The data-file host, which the worker reads as it is when it reads,
    /// recording what it answered so dispatch can ask again.
    source_files: super::run_inputs::RecordingSourceFiles,
}

impl FrozenRunPreparation {
    /// Copy what preparing the run set reads. Fails as the synchronous path
    /// does when the configured root cannot be projected.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn freeze(state: &impl RunHost) -> Result<Self, PreparationError> {
        Self::freeze_model(
            state.model(),
            state.veriloga_compilation().cloned(),
            super::machine_memory::machine_memory(),
        )
    }

    /// [`Self::freeze`], from `model`, the receipt of the project's
    /// Verilog-A compilation and the machine's memory: what a pass reads of
    /// the copy of the session its press took, once its checks have passed.
    pub(crate) fn freeze_model(
        model: &Model,
        compilation: Option<rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt>,
        machine_memory: Option<rspice_simulation::execution::preparation::MachineMemory>,
    ) -> Result<Self, PreparationError> {
        let projection = plan_projection(model)?;
        let runs = model.simulation.retained.runs.to_vec();
        let active_run = model.simulation.active_run().and_then(|active| {
            model
                .simulation
                .retained
                .runs
                .iter()
                .position(|run| std::ptr::eq(run, active))
        });
        let configuration_sets = (**plan_configuration_sets(model)?).clone();
        let setup = model
            .sim_setup
            .stable_analysis_plan()
            .ok()
            .and_then(|plan| test_setup(model, plan.id()));
        let read = DesignRead::of(model, &projection);
        Ok(Self {
            read,
            projection,
            inputs: FrozenRunInputs::of(
                model,
                compilation,
                machine_memory,
                configuration_sets,
                runs,
                active_run,
            ),
            setup,
        })
    }

    /// Prepare the run set from what was frozen, as
    /// [`SimulationController::build_prepared_snapshot`] prepares it from the
    /// live state, stopping between stages once `abort` is raised. Returns,
    /// beside the run, what the data-file host answered while it was
    /// prepared.
    pub(super) fn prepare(
        self,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
        progress: &dyn Fn(crate::simulation::execution::PreparationProgress),
    ) -> Result<(PreparedRunSnapshot, super::run_inputs::SourceFileAnswers), PreparationError> {
        let Self {
            projection,
            inputs,
            setup,
            read,
        } = self;
        let snapshot = crate::simulation::execution::preparation::build_prepared_run_set_reporting(
            &inputs.view(),
            projection,
            abort,
            progress,
        )?;
        check_results_folder(&snapshot)?;
        let snapshot = with_kept_setup(snapshot, setup.as_ref(), read);
        Ok((snapshot, inputs.source_files.into_answers()))
    }
}

/// Refuse a run whose results cannot be written where they are kept, before
/// any of it is solved. A transient writes them there as it solves.
fn check_results_folder(snapshot: &PreparedRunSnapshot) -> Result<(), PreparationError> {
    if !snapshot.has_transient() {
        return Ok(());
    }
    rspice_simulation::execution::run_disk::check_results_folder().map_err(|refused| {
        PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!(
                "This run's results cannot be written to {refused}. Choose another results \
                 folder in Preferences, on the Simulation page."
            ),
        )
    })
}

/// What preparing a deck's run reads, frozen at the Run press: the deck as
/// the press took it, its text shared rather than copied, and the session's
/// inputs as [`run_preparation_inputs`] lends them. A deck's run reads none
/// of the retained runs, so none is copied.
pub(crate) struct FrozenDeckPreparation {
    inputs: FrozenRunInputs,
    deck: crate::simulation::ManualDeckCopy,
}

impl FrozenDeckPreparation {
    /// Copy what preparing the run of `deck` reads of `state`.
    pub(crate) fn freeze(state: &impl RunHost, deck: crate::simulation::ManualDeckCopy) -> Self {
        let configuration_sets = (*state.model().workspace.content.configuration_sets).clone();
        Self {
            inputs: FrozenRunInputs::of(
                state.model(),
                state.veriloga_compilation().cloned(),
                super::machine_memory::machine_memory(),
                configuration_sets,
                Vec::new(),
                None,
            ),
            deck,
        }
    }

    /// Prepare the deck's run from what was frozen, as
    /// [`SimulationController::prepare_deck_run`] prepares it from the live
    /// state, stopped once `abort` is raised.
    pub(super) fn prepare(
        &self,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Result<PreparedRunSnapshot, PreparationError> {
        #[cfg(any(test, feature = "test-support"))]
        thread_preparations::record(SimulationRunIntent::ManualDeck);
        let snapshot =
            crate::simulation::execution::preparation::build_prepared_manual_deck_reading(
                &self.inputs.view(),
                deck_source_inputs(self.deck.deck()),
                self.deck
                    .editor_sources
                    .iter()
                    .map(|(path, text)| (path.clone(), std::sync::Arc::from(text.as_str())))
                    .collect(),
                abort,
            )?;
        check_results_folder(&snapshot)?;
        Ok(snapshot)
    }
}

impl FrozenRunInputs {
    /// Copy what preparing a run reads of `model`, beside the receipt of the
    /// project's Verilog-A compilation and the machine's memory, with the
    /// configuration catalog its runs elaborate under, and the retained runs
    /// it reads with the index of the active one among them.
    fn of(
        model: &Model,
        compilation: Option<rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt>,
        machine_memory: Option<rspice_simulation::execution::preparation::MachineMemory>,
        configuration_sets: rspice_design::configuration_set::ConfigurationSetCatalog,
        runs: Vec<crate::state::SimulationRun>,
        active_run: Option<usize>,
    ) -> Self {
        // The run is weighed against the drive its results will go to.
        model.use_results_folder();
        let schematic =
            rspice_design::projection::ProjectionSource::projection_source(&model.schematic);
        Self {
            sim_setup: SimulationSetup::clone(&model.sim_setup),
            schematic: model.schematic.document().clone(),
            testbench: (!std::ptr::eq(model.testbench(), model.schematic.document()))
                .then(|| model.testbench().clone()),
            schematic_topology_revision: schematic.schematic.topology_version(),
            selected_components: model.schematic.session.editor.selection.components.clone(),
            selection_occurrence: model.workspace.content.active_occurrence().cloned(),
            runs,
            active_run,
            plan_payloads: model.workspace.content.simulation_plan_payloads.clone(),
            project: model.workspace.content.project.clone(),
            models: model.model_library_manager.catalog().clone(),
            libraries: model.library_manager.catalog().clone(),
            project_sources: model.workspace.content.project_sources.clone(),
            design_management: (*model.workspace.content.design_management).clone(),
            configuration_sets,
            stimulus_library: model.workspace.content.stimulus_library.clone(),
            imported_transient_checkpoints: model
                .simulation
                .retained
                .imported_transient_checkpoints
                .clone(),
            max_parallel_workers: model.preferences.solver_worker_limit(),
            machine_memory,
            library_folders: model.library_folders().to_vec(),
            compilation,
            design_checks: model.configured_root_design_check_config(),
            retention: model.run_retention(),
            source_files: Default::default(),
        }
    }

    /// The frozen copy, lent in the shape [`run_preparation_inputs`] lends
    /// the live state.
    fn view(&self) -> RunPreparationInputs<'_> {
        RunPreparationInputs {
            analysis: rspice_simulation::analysis_preparation::AnalysisInputs {
                sim_setup: &self.sim_setup,
                schematic: &self.schematic,
                testbench: self.testbench.as_ref().unwrap_or(&self.schematic),
                selected_components: &self.selected_components,
                selection_occurrence: self.selection_occurrence.as_ref(),
                runs: &self.runs,
                active_run: self
                    .active_run
                    .and_then(|index| self.runs.get(index))
                    .map(|run| &run.data),
                project_revision: self.project.revision(),
                plan_payloads: &self.plan_payloads,
            },
            project: &self.project,
            models: &self.models,
            libraries: &self.libraries,
            project_sources: &self.project_sources,
            design_management: &self.design_management,
            configuration_sets: &self.configuration_sets,
            source_data: rspice_simulation::netlist_gen::NetlistSourceData::project(
                &self.source_files,
                self.project.data_root(),
                &self.stimulus_library,
            ),
            schematic_topology_revision: self.schematic_topology_revision,
            imported_transient_checkpoints: &self.imported_transient_checkpoints,
            max_parallel_workers: self.max_parallel_workers,
            machine_memory: self.machine_memory,
            library_folders: &self.library_folders,
            compilation: self.compilation.as_ref(),
            design_checks: self.design_checks.clone(),
            retention: self.retention,
        }
    }
}

/// An outcome of the enabled tests' run for the shell to announce.
///
/// A test that never became a run, and the end of the enabled tests
/// themselves, are not runs a frame can watch reach their end, so the
/// controller hands the shell the fact rather than leaving it to a Console
/// line.
#[derive(Debug, Clone, PartialEq)]
pub enum CampaignOutcome {
    /// A test that was skipped, with why and the Console line that says it.
    MemberRefused {
        test: String,
        plan: crate::product::SimulationPlanId,
        reason: String,
        log_id: u64,
    },
    /// The enabled tests ran out without being stopped, with the Console line
    /// that sums them up. Each test is counted once.
    Finished {
        completed: u32,
        failed: u32,
        skipped: u32,
        /// The completed tests that do not meet their specifications.
        unmet: Vec<super::UnmetTest>,
        elapsed_seconds: f64,
        log_id: u64,
    },
}

/// The deck File ▸ Export ▸ Netlist writes, and the model-library Verilog-A
/// it names by deck key, which the export writes beside it.
#[derive(Debug, Clone)]
pub struct ExportedDesignDeck {
    pub netlist: String,
    pub model_library_veriloga: Vec<rspice_simulation::veriloga::ModelLibraryVerilogAFiles>,
    /// What the netlist generator raised while writing the design.
    pub warnings: Vec<String>,
    /// The check of the models the deck names, as Run judges them, for the
    /// export to make away from the frame once the deck is written; or why
    /// it cannot be made here: in the browser, a library the deck reads
    /// that has not been imported.
    pub model_check: Result<ExportModelCheck, String>,
    /// What each line of `netlist` was written for, one entry per line: the
    /// generator's own lines keep what it recorded, and a line binding, the
    /// includes' naming, the measurements or the analyses wrote is written
    /// for nothing.
    pub line_map: Vec<rspice_simulation::netlist_gen::WrittenLine>,
    /// Every include the deck reads, as the run resolves it: the path each
    /// directive asks for and the file it read, which in the browser is one
    /// the project holds.
    pub includes: Vec<rspice_core::netlist::ResolvedIncludeDependency>,
    /// Every data file the deck reads, a source's table or recording or an
    /// N-port's Touchstone file; or why one cannot be read, in Run's words.
    pub data_files: Result<Vec<rspice_simulation::data_files::DeckDataFile>, String>,
}

/// The deck an export writes with its libraries read into it, to be judged
/// as Run judges the models it names. The deck is written all the same, as
/// a netlister writes one and leaves the models to the simulator; the check
/// says what Run will refuse in it.
#[derive(Debug, Clone)]
pub struct ExportModelCheck {
    expanded: String,
}

impl ExportModelCheck {
    /// Why Run refuses the deck, in Run's words, when a device in it names
    /// a model nothing defines. It flattens the deck, which on a large
    /// design takes seconds: made away from the frame.
    #[must_use]
    pub fn run_refusal(&self) -> Option<String> {
        rspice_simulation::execution::preparation::unresolved_models_refusal(&self.expanded)
            .map(|refusal| refusal.message().to_owned())
    }
}

/// The design deck a run executes before its includes are read, with the
/// sealed model sources it was bound from, the root schematic's file its
/// relative includes resolve against, and the generator's warnings.
struct DesignRunDeck {
    source: String,
    sealed_models: rspice_simulation::model_sources::SealedModelExecutionSources,
    origin: Option<std::path::PathBuf>,
    warnings: Vec<String>,
    /// The generator's own text and its line map, as [`DesignNetlist`]
    /// holds them.
    written: (String, Vec<rspice_simulation::netlist_gen::WrittenLine>),
}

/// The design deck a run executes, netlisted from the drawings and not yet
/// bound to the model files. Netlisting the configured hierarchy is cheap;
/// sealing the model files, reading their cards and naming their Verilog-A
/// is not, for a foundry library.
struct DesignNetlist {
    /// The configured hierarchy with its design variables, its SPICE
    /// directive notes and provenance, and no model cards.
    source: String,
    /// What the design's components name for their models.
    named_sources: rspice_simulation::model_sources::PartNamedSources,
    origin: Option<std::path::PathBuf>,
    warnings: Vec<String>,
    /// The simulation options the deck states.
    options_block: String,
    /// The generator's own text, before its provenance was bound, and what
    /// each of its lines was written for.
    written: (String, Vec<rspice_simulation::netlist_gen::WrittenLine>),
}

impl DesignNetlist {
    /// The deck bound to the cards of the model files `model_libraries`
    /// holds that a test making `choices` reads, at the sections its nominal
    /// point reads: `nominal` of the files its run set's rows name. With them
    /// the Verilog-A they install and the solver options.
    fn bound(
        self,
        model_libraries: &crate::state::model_library::ModelLibraryManager,
        choices: &[rspice_model_library::ModelFileChoice],
        nominal: &rspice_vocabulary::product::ModelSections,
    ) -> Result<DesignRunDeck, PreparationError> {
        let sealed_models = model_libraries
            .seal_named_execution_sources_for_plan(choices, nominal, &self.named_sources)
            .map_err(|error| PreparationError::new(PreparationStage::ModelBindings, error))?;
        // The cards of the model files the test reads, at the sections its
        // nominal point reads, as the run's own deck carries them: a part
        // that names no file finds its model, or its family's bins, here.
        let model_cards = sealed_models
            .reference_model_execution_plan()
            .map_err(|error| PreparationError::new(PreparationStage::ModelBindings, error))?
            .model_cards();
        let mut source =
            rspice_simulation::analysis_preparation::apply_reference_model_bindings_to_netlist(
                &self.source,
                &model_cards,
            );
        // The deck names the Verilog-A the run installs, as the run's own
        // deck does, and compiles none of it: every caller builds it in the
        // frame, and a PDK model's compile takes seconds. The compile starts
        // here, off the frame, so the frame that validates a manual deck or
        // queues a campaign reads the runtimes rather than compiling them.
        rspice_simulation::project_veriloga::external_runtimes::warm(&sealed_models);
        for name in external_veriloga_source_names(&sealed_models)? {
            rspice_simulation::netlist_preparation::append_project_veriloga_directive(
                &mut source,
                &name.source_key,
                &name.netlist_alias,
            );
        }
        let source = rspice_simulation::analysis_preparation::apply_simulation_options_to_netlist(
            &source,
            &self.options_block,
        );
        Ok(DesignRunDeck {
            source,
            sealed_models,
            origin: self.origin,
            warnings: self.warnings,
            written: self.written,
        })
    }
}

/// The deck [`SimulationController::prepare_design_netlist_for_inspection`]
/// builds, taken from the model with copies of what binding it reads, so it
/// can be built on another thread: the model files, the test's choices of
/// them and the sections its nominal point reads, and the folders includes
/// are searched in.
pub struct InspectedDesignDeck {
    netlist: DesignNetlist,
    model_libraries: crate::state::model_library::ModelLibraryManager,
    model_file_choices: Vec<rspice_model_library::ModelFileChoice>,
    nominal: rspice_vocabulary::product::ModelSections,
    include_search_chain: rspice_simulation::netlist_preparation::IncludeSearchChain,
}

impl InspectedDesignDeck {
    /// The design of `model`, netlisted, with what binding its deck reads.
    /// The reason, when the design does not netlist.
    pub fn of(model: &Model) -> Result<Self, PreparationError> {
        Ok(Self {
            netlist: SimulationController::design_netlist(model)?,
            model_libraries: model.model_library_manager.clone(),
            model_file_choices: model.sim_setup.model_file_choices.clone(),
            nominal: model.nominal_sections(),
            include_search_chain: model.include_search_chain(),
        })
    }

    /// The deck the engine inspects, as
    /// [`SimulationController::prepare_design_netlist_for_inspection`] builds
    /// it from the model this was taken from.
    pub fn build(self) -> Result<String, PreparationError> {
        let deck = self.netlist.bound(
            &self.model_libraries,
            &self.model_file_choices,
            &self.nominal,
        )?;
        let (source, _) = expand_generated_dependencies_with_sealed_sources(
            &deck.source,
            deck.origin.as_deref(),
            &self.include_search_chain,
            Some(&deck.sealed_models),
        )?;
        Ok(source)
    }
}

/// The netlist the project's run builds, taken from the model for what it
/// offers the project's HDL designs: a manual deck as its run expands it, else
/// the configured design's. Reading it binds the model files and reads the
/// includes, so a compile does it on its own thread.
pub struct DesignCellsRequest(DesignCellsSource);

enum DesignCellsSource {
    Design(Box<InspectedDesignDeck>),
    Deck {
        inputs: Box<FrozenRunInputs>,
        /// The deck in front; without one the run reads the editor's text,
        /// from beside the design's file.
        deck: Option<crate::simulation::ManualDeckCopy>,
        text: String,
        origin: Option<std::path::PathBuf>,
    },
}

impl DesignCellsRequest {
    /// The netlist a run of `model` builds, with `deck` the manual deck in
    /// front and `compilation` the project's current Verilog-A compilation.
    /// The reason, when the design does not netlist.
    pub fn of(
        model: &Model,
        deck: Option<crate::simulation::ManualDeck<'_>>,
        compilation: Option<&rspice_simulation::project_veriloga::receipt::ProjectCompileReceipt>,
    ) -> Result<Self, PreparationError> {
        Ok(Self(match model.simulation.execution.run_intent {
            SimulationRunIntent::SimulateRunSet => {
                DesignCellsSource::Design(Box::new(InspectedDesignDeck::of(model)?))
            }
            SimulationRunIntent::ManualDeck => {
                let copy = deck.map(crate::simulation::ManualDeckCopy::of);
                let text = if copy.is_some() {
                    String::new()
                } else {
                    model.simulation.source.netlist_content.to_string()
                };
                DesignCellsSource::Deck {
                    inputs: Box::new(FrozenRunInputs::of(
                        model,
                        compilation.cloned(),
                        super::machine_memory::machine_memory(),
                        (*model.workspace.content.configuration_sets).clone(),
                        Vec::new(),
                        None,
                    )),
                    deck: copy,
                    text,
                    origin: model.design_file().map(std::path::Path::to_path_buf),
                }
            }
        }))
    }

    /// The SPICE cells the netlist offers a design as leaves, and the
    /// min:typ:max selection it keeps, read under the limits its run reads it
    /// under. The reason, when the run would refuse the netlist.
    pub fn read(
        self,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Result<rspice_simulation::project_veriloga::compile_service::OfferedByDeck, PreparationError>
    {
        let (cells, delay_select) = match self.0 {
            DesignCellsSource::Design(deck) => {
                use rspice_simulation::execution::run_memory::deck_limits;
                rspice_simulation::project_veriloga::preparation::deck_hdl(
                    &deck.build()?,
                    deck_limits(super::machine_memory::machine_memory()),
                )
            }
            DesignCellsSource::Deck {
                inputs,
                deck,
                text,
                origin,
            } => {
                let manual = match &deck {
                    Some(deck) => deck_source_inputs(deck.deck()),
                    None => crate::simulation::execution::preparation::ManualSourceInputs {
                        source: &text,
                        origin: origin.as_deref(),
                        stored: None,
                    },
                };
                crate::simulation::execution::preparation::manual_deck_hdl(
                    &inputs.view(),
                    manual,
                    abort,
                )?
            }
        };
        Ok((Some(cells.into()), delay_select))
    }
}

/// The deck [`SimulationController::prepare_design_netlist_for_export`]
/// builds, taken from the model in two halves. Taking it netlists the
/// design and makes Run's design checks, which a frame affords, so a refusal
/// is known at once; [`Self::build`] seals and reads the model files and
/// every include, which a frame does not, and runs on any thread.
pub struct DesignDeckRequest {
    deck: InspectedDesignDeck,
    /// The test's specifications, whose measurements the deck states.
    specifications: Vec<rspice_results::specification::SpecificationDefinition>,
    /// Each enabled analysis's draft, by its instance, which the
    /// measurements are written for.
    drafts: Vec<(
        crate::product::AnalysisInstanceId,
        rspice_simulation_contract::analysis_draft::AnalysisDraft,
    )>,
    /// Every enabled analysis's card, or the refusal Run gives one.
    analysis_cards: Result<Vec<String>, PreparationError>,
}

impl DesignDeckRequest {
    /// The design deck of `model`, netlisted, with what building it reads.
    /// The reason, when the design does not netlist or Run refuses it.
    pub fn of(model: &Model) -> Result<Self, PreparationError> {
        let deck = InspectedDesignDeck::of(model)?;
        // The netlist was written for this plan: it holds the test's record.
        let plan = model
            .sim_setup
            .stable_analysis_plan()
            .map_err(|error| PreparationError::new(PreparationStage::AnalysisPlan, error))?;
        let specifications = model
            .workspace
            .content
            .plan_data(plan.id())
            .map(|payload| payload.specification_definitions.clone())
            .unwrap_or_default();
        let drafts = plan
            .instances()
            .iter()
            .filter(|instance| instance.enabled())
            .map(|instance| (instance.id(), instance.draft().clone()))
            .collect();
        Ok(Self {
            deck,
            specifications,
            drafts,
            analysis_cards: analysis_cards(model),
        })
    }

    /// The deck File \u{25b8} Export \u{25b8} Netlist writes, as
    /// [`SimulationController::prepare_design_netlist_for_export`] builds it
    /// from the model this was taken from.
    pub fn build(self) -> Result<ExportedDesignDeck, PreparationError> {
        let InspectedDesignDeck {
            netlist,
            model_libraries,
            model_file_choices,
            nominal,
            include_search_chain,
        } = self.deck;
        let deck = netlist.bound(&model_libraries, &model_file_choices, &nominal)?;
        // The browser reads libraries from the sealed bundle, by names no
        // host folder holds, so its deck keeps them as written.
        let expanded = expand_generated_dependencies_with_sealed_sources(
            &deck.source,
            deck.origin.as_deref(),
            &include_search_chain,
            Some(&deck.sealed_models),
        );
        #[cfg(not(target_arch = "wasm32"))]
        let (design, expanded, includes) = {
            let (expanded, dependencies) = expanded?;
            (
                rspice_simulation::netlist_preparation::dependencies::name_resolved_includes(
                    &deck.source,
                    &dependencies,
                ),
                Ok(expanded),
                dependencies,
            )
        };
        #[cfg(target_arch = "wasm32")]
        let (design, expanded, includes) = {
            let (expanded, includes) = match expanded {
                Ok((text, dependencies)) => (Ok(text), dependencies),
                Err(error) => (Err(error.message().to_owned()), Vec::new()),
            };
            (deck.source.clone(), expanded, includes)
        };
        let data_files = match &expanded {
            Ok(expanded) => rspice_simulation::data_files::deck_data_files(
                expanded,
                deck.origin.as_deref().and_then(std::path::Path::parent),
                rspice_simulation::execution::run_memory::deck_limits(
                    super::machine_memory::machine_memory(),
                ),
                &rspice_core::abort_signal::NoAbort,
            )
            .map_err(|error| error.message().to_owned()),
            Err(unread) => Err(String::clone(unread)),
        };
        // The models the design names are judged as Run judges them, over
        // the deck with its libraries read in.
        let model_check = expanded.map(|expanded| ExportModelCheck { expanded });
        let mut source = measurements::append_to_generated_source(
            &design,
            &self.specifications,
            &self
                .drafts
                .iter()
                .map(|(instance, draft)| (*instance, draft))
                .collect(),
        )?;
        let cards = self.analysis_cards?;
        if !cards.is_empty() {
            source = rspice_simulation::netlist_preparation::splice_before_terminal_end_card(
                &source,
                &cards.join("\n"),
            );
        }
        let model_library_veriloga = deck
            .sealed_models
            .reference_model_library_veriloga_authority()
            .map_err(|error| PreparationError::new(PreparationStage::ModelBindings, error))?
            .map(|authority| rspice_simulation::veriloga::model_library_veriloga_files(&authority))
            .transpose()
            .map_err(|error| {
                PreparationError::new(PreparationStage::ModelBindings, error.to_string())
            })?
            .unwrap_or_default();
        let (written, written_map) = deck.written;
        let line_map = carried_line_map(&written, written_map, &source);
        Ok(ExportedDesignDeck {
            netlist: source,
            model_library_veriloga,
            warnings: deck.warnings,
            model_check,
            line_map,
            includes,
            data_files,
        })
    }
}

/// Every enabled analysis's card in the test of `model`, or the refusal Run
/// gives one. A plan nobody has edited runs what Run chooses from the
/// drawing's sources as it stands, so the deck carries that choice, not the
/// analysis the plan holds from the last Run or a new project.
fn analysis_cards(model: &Model) -> Result<Vec<String>, PreparationError> {
    let first_run = crate::workbench::preflight::first_run::first_analysis_plan(model)
        .transpose()
        .map_err(|reason| PreparationError::new(PreparationStage::AnalysisPlan, reason))?;
    let plan = match &first_run {
        Some((plan, _)) => plan,
        None => model
            .sim_setup
            .stable_analysis_plan()
            .map_err(|error| PreparationError::new(PreparationStage::AnalysisPlan, error))?,
    };
    let inputs = analysis_inputs(model);
    let mut cards = Vec::new();
    for instance in plan
        .instances()
        .iter()
        .filter(|instance| instance.enabled())
    {
        let draft = instance.draft();
        // A setting Run refuses writes no card: the export refuses it in the
        // sentence Run gives.
        if let Some(refusal) = model.sim_setup.analysis_draft_refusals(draft).first() {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                crate::workbench::preflight::field_line(instance.display_name(), refusal),
            ));
        }
        let card = rspice_simulation::analysis_preparation::analysis_draft_spec(&inputs, draft)
            .and_then(|spec| {
                rspice_simulation::analysis_preparation::analysis_spec_to_spice_line(
                    &inputs, draft, &spec,
                )
            })
            .map_err(|error| {
                PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    format!("{}: {error}", instance.display_name()),
                )
            })?;
        cards.push(card);
    }
    Ok(cards)
}

/// The generator's line map carried onto the deck it became.
///
/// Binding the models rewrites lines in place, naming the includes rewrites
/// their directives, and the measurements and analyses are spliced in, so
/// the two texts are compared line by line: a line the generator wrote that
/// stands unchanged keeps what it was written for, and every other line is
/// written for nothing.
///
/// The model cards binding writes inline are left out of the comparison:
/// nothing in them was the generator's, and a process kit's block runs to
/// tens of thousands of lines, which a line diff pays for in proportion to
/// the lines it inserts. Without them the diff costs as much as the few
/// lines written around the generator's.
fn carried_line_map(
    written: &str,
    map: Vec<rspice_simulation::netlist_gen::WrittenLine>,
    deck: &str,
) -> Vec<rspice_simulation::netlist_gen::WrittenLine> {
    use rspice_simulation::netlist_preparation::{
        REFERENCE_MODEL_BINDING_BEGIN, REFERENCE_MODEL_BINDING_END,
    };
    let mut map = map.into_iter().map(Some).collect::<Vec<_>>();
    let lines = deck.lines().collect::<Vec<_>>();
    let mut carried = vec![rspice_simulation::netlist_gen::WrittenLine::default(); lines.len()];
    // The deck's lines outside the model block, by their place in the deck.
    let mut compared = Vec::with_capacity(lines.len());
    let mut in_block = false;
    for (index, line) in lines.iter().enumerate() {
        if in_block {
            in_block = !line.starts_with(REFERENCE_MODEL_BINDING_END);
        } else if line.starts_with(REFERENCE_MODEL_BINDING_BEGIN) {
            in_block = true;
        } else {
            compared.push(index);
        }
    }
    let written = written.lines().collect::<Vec<_>>();
    let outside = compared
        .iter()
        .map(|&index| lines[index])
        .collect::<Vec<_>>();
    // Keep as many unchanged lines as possible. The heuristic Myers split
    // can discard a match and leave that line without its source.
    for operation in similar::capture_diff_slices(similar::Algorithm::RawMyers, &written, &outside)
    {
        if let similar::DiffOp::Equal {
            old_index,
            new_index,
            len,
        } = operation
        {
            for offset in 0..len {
                if let (Some(origin), Some(line)) = (
                    map.get_mut(old_index + offset).and_then(Option::take),
                    compared
                        .get(new_index + offset)
                        .and_then(|&index| carried.get_mut(index)),
                ) {
                    *line = origin;
                }
            }
        }
    }
    carried
}

/// What the shell has seen of runs and campaigns, so that each one's end is
/// announced exactly once.
///
/// Every run seen before it ended is watched, not just the newest: a
/// campaign starts its next member in the same update that finishes the
/// last, so by the time a frame looks the newest run has already moved on.
/// Transient by construction.
#[derive(Debug, Clone, Default)]
pub struct RunWatch {
    /// Runs seen before they ended, by stable identity. A run that was over
    /// when it was first seen, such as history opened with a project, is
    /// never in here, so it is never announced as having just finished.
    running: std::collections::HashSet<crate::product::RunId>,
    /// The runs seen to end.
    ended: std::collections::HashSet<crate::product::RunId>,
    /// Runs whose outcome became another after they were seen to end, not
    /// announced again yet.
    changed: Vec<crate::product::RunId>,
    /// Campaign outcomes the controller reported that the shell has not
    /// announced yet, oldest first.
    campaign_outcomes: Vec<CampaignOutcome>,
    /// The run seen running that ended last, whose outcome the status bar's
    /// run segment states until another ends.
    pub last_ended: Option<crate::product::RunId>,
}

impl RunWatch {
    /// Watch a run from the moment it opens, before any frame has seen it.
    /// A run that ends inside the update that started it is still one that
    /// was seen running.
    pub fn run_started(&mut self, run_id: crate::product::RunId) {
        self.running.insert(run_id);
    }

    /// Bring the watch up to date with the runs as they stand, newest first,
    /// and return the runs that ended since it last looked, oldest first.
    pub fn observe(
        &mut self,
        runs: impl IntoIterator<Item = (crate::product::RunId, crate::state::SimulationRunLifecycle)>,
    ) -> Vec<crate::product::RunId> {
        use crate::state::SimulationRunLifecycle as Lifecycle;

        let mut running = std::collections::HashSet::new();
        let mut ended = Vec::new();
        for (run_id, lifecycle) in runs {
            if matches!(
                lifecycle,
                Lifecycle::Preparing | Lifecycle::Running | Lifecycle::Cancelling
            ) {
                running.insert(run_id);
            } else if lifecycle.is_terminal() && self.running.contains(&run_id) {
                ended.push(run_id);
            }
        }
        // A run that left the history while running is not announced, and
        // is not kept waiting for an end it can no longer reach.
        self.running = running;
        ended.reverse();
        if let Some(last) = ended.last() {
            self.last_ended = Some(*last);
        }
        self.ended.extend(&ended);
        ended
    }

    /// The outcome of `run_id` is another than its end said, as when the
    /// store refuses its results a moment later: the shell announces it again.
    /// A run that has not ended yet says it as it ends, and one that was over
    /// when it was first seen is not announced at all.
    pub fn outcome_changed(&mut self, run_id: crate::product::RunId) {
        if self.ended.contains(&run_id) && !self.changed.contains(&run_id) {
            self.changed.push(run_id);
        }
    }

    /// The runs to announce again, in the order their outcomes changed.
    pub fn take_changed(&mut self) -> Vec<crate::product::RunId> {
        std::mem::take(&mut self.changed)
    }

    /// Hold a campaign outcome until the shell announces it.
    pub fn campaign_outcome(&mut self, outcome: CampaignOutcome) {
        self.campaign_outcomes.push(outcome);
    }

    /// The campaign outcomes not yet announced, oldest first.
    pub fn take_campaign_outcomes(&mut self) -> Vec<CampaignOutcome> {
        std::mem::take(&mut self.campaign_outcomes)
    }
}

/// The test of the run `run_sequence`, where the run does not meet its
/// specifications.
fn unmet_test(model: &Model, run_sequence: u64) -> Option<super::UnmetTest> {
    let run = model.simulation.retained.run_by_sequence(run_sequence)?;
    run.unmet_specifications()?;
    let shortfalls = rspice_results::verification::shortfalls(run)
        .into_iter()
        .map(|shortfall| shortfall.sentence)
        .collect();
    let test = run
        .prepared_receipt()
        .and_then(|receipt| receipt.simulation_plan_id())
        .and_then(|plan| model.sim_setup.plan_name(plan))
        .map_or_else(|| format!("Run {run_sequence}"), ToString::to_string);
    Some(super::UnmetTest {
        test,
        run_sequence,
        shortfalls,
    })
}

pub(super) fn activate_campaign_plan(
    model: &mut Model,
    plan_id: crate::product::SimulationPlanId,
) -> Result<String, String> {
    let current_id = model.sim_setup.stable_analysis_plan()?.id();
    let plan_name = if current_id == plan_id {
        model.sim_setup.active_plan_name().to_string()
    } else {
        let stored = model
            .sim_setup
            .inactive_plans()
            .iter()
            .find(|plan| plan.id() == plan_id)
            .ok_or_else(|| "the test was deleted".to_owned())?;
        stored.name().to_string()
    };
    if current_id != plan_id {
        model.workspace.content.migrate_active_plan_data(current_id);
        model.workspace.content.migrate_inactive_plan_data(plan_id);
        model
            .sim_setup
            .activate_plan(plan_id)
            .map_err(|error| error.to_string())?;
        model
            .workspace
            .content
            .sync_legacy_specs_projection(plan_id);
        model
            .workspace
            .content
            .validate_simulation_configuration()
            .map_err(|error| error.to_string())?;
    }
    Ok(plan_name)
}

impl SimulationController {
    /// Resolve the output set shown by Simulation Studio through the same
    /// configured-root and hierarchy projection used by run preparation, so
    /// the forecast holds when the editor is showing a child sheet or a
    /// different library view than the simulation root.
    pub fn effective_saved_outputs_preflight(
        &self,
        model: &Model,
        explicit: &[crate::state::SavedOutput],
    ) -> Result<
        (
            Vec<crate::state::SavedOutput>,
            Vec<rspice_simulation::output_contract::SavedOutputPreflightReport>,
        ),
        PreparationError,
    > {
        let selection_mode = model.sim_setup.save_policy.output_selection_mode;
        let projection = plan_projection(model)?;
        let plan = model
            .sim_setup
            .stable_analysis_plan()
            .map_err(|error| PreparationError::new(PreparationStage::AnalysisPlan, error))?;
        // Net names carry no data-file references, so the projection's own
        // extraction is the same answer as a data-root-bound generator.
        let nets = rspice_design::connectivity::summary::projection_nets(
            model.library_manager.catalog(),
            &projection,
            &projection.root().key(),
        );
        let occurrences =
            projection_occurrence_nets(model.library_manager.catalog(), &projection, nets);
        let outputs = effective_plan_saved_outputs(
            selection_mode,
            explicit,
            &design_probes(&projection),
            &occurrences,
            plan.id(),
        )?;
        let reports = self.saved_outputs_preflight(model, &outputs);
        Ok((outputs, reports))
    }

    /// Build the analysis-independent executable design deck used by
    /// inspection surfaces.
    ///
    /// This is not a preview database. It materializes the configured
    /// hierarchy, plan-owned design variables, reference-process model
    /// sources, simulation options, and include closure through the same
    /// binding helpers used by prepared execution. Consumers can therefore
    /// ask the engine to inspect the exact current design without inventing a
    /// second model-resolution path.
    pub fn prepare_design_netlist_for_inspection(
        model: &Model,
    ) -> Result<String, PreparationError> {
        let deck = Self::design_run_deck(model)?;
        let (source, _) = expand_generated_dependencies_with_sealed_sources(
            &deck.source,
            deck.origin.as_deref(),
            &model.include_search_chain(),
            Some(&deck.sealed_models),
        )?;
        Ok(source)
    }

    /// The deck File \u{25b8} Export \u{25b8} Netlist writes: the design deck
    /// the run executes, with the plan's measurements and every enabled
    /// analysis's card, so the CLI reads the circuit, models, options and
    /// analyses the run does.
    ///
    /// Model cards the run binds from a section are written inline, as the
    /// run materializes them. A library file the design includes stays a
    /// reference to that file, as Spectre's netlister writes
    /// `include "path" section=`, named by the absolute path the run read it
    /// from: the CLI reads it where the run reads it, from any folder and
    /// without the project's search chain. Verilog-A keeps its deck keys
    /// here; the export writes those sources beside the deck, and
    /// [`ExportedDesignDeck::model_library_veriloga`] is what it writes for
    /// the model libraries'.
    pub fn prepare_design_netlist_for_export(
        model: &Model,
    ) -> Result<ExportedDesignDeck, PreparationError> {
        DesignDeckRequest::of(model)?.build()
    }

    /// The design deck a run executes before its includes are read: the
    /// configured hierarchy, plan-owned design variables, reference-process
    /// model cards, the model libraries' Verilog-A, and the solver options.
    fn design_run_deck(model: &Model) -> Result<DesignRunDeck, PreparationError> {
        Self::design_netlist(model)?.bound(
            &model.model_library_manager,
            &model.sim_setup.model_file_choices,
            &model.nominal_sections(),
        )
    }

    /// [`Self::design_run_deck`], netlisted and not yet bound to the model
    /// files.
    fn design_netlist(model: &Model) -> Result<DesignNetlist, PreparationError> {
        let projection = plan_projection(model)?;
        let root_reference = projection.root().clone();
        let root_schematic = projection.root_schematic().ok_or_else(|| {
            PreparationError::new(
                PreparationStage::DesignChecks,
                format!(
                    "The project has no schematic of {}",
                    root_reference.display_path()
                ),
            )
        })?;
        let named_sources = named_model_sources(model.library_manager.catalog(), &projection)?;
        let design_file = model
            .workspace
            .content
            .project
            .design_file(root_schematic.current_file());
        let hierarchy = rspice_design::hierarchy::HierarchySource::from_execution_projection(
            model.library_manager.catalog(),
            &projection,
        );
        let source_data = project_netlist_source_data(model);
        let plan = model
            .sim_setup
            .stable_analysis_plan()
            .map_err(|error| PreparationError::new(PreparationStage::AnalysisPlan, error))?;
        let payload = model.workspace.content.plan_data(plan.id()).ok_or_else(|| {
            PreparationError::new(
                PreparationStage::AnalysisPlan,
                "The open test has no record of its variables, outputs and specifications; save \
                 and reopen the project",
            )
        })?;
        let model_definitions = rspice_simulation::netlist_gen::ModelDefinitions::for_test(
            model.model_library_manager.catalog(),
            &model.sim_setup.model_file_choices,
            &model.sections_named(),
        );
        let source_data = source_data
            .for_test(&root_reference, &payload.stimulus_choices)
            .with_model_definitions(&model_definitions)
            .for_run_of_sheet(root_schematic.current_file());
        let variables = model.sim_setup.variables_of(&payload.design_variables);
        if let Some(reach) = variables.reach() {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                reach.sentence(model.sim_setup.active_plan_name().as_str()),
            ));
        }
        let options = &model.sim_setup.options;
        if !options.initial_conditions.is_empty() || !options.nodesets.is_empty() {
            let root_nets = std::sync::Arc::new(
                rspice_design::connectivity::summary::design_nets_with_hierarchy(
                    root_schematic,
                    None,
                    &hierarchy,
                ),
            );
            rspice_simulation::netlist_preparation::startup_nets::check_startup_nets(
                options,
                &projection_occurrence_nets(
                    model.library_manager.catalog(),
                    &projection,
                    root_nets,
                ),
                &variables,
            )?;
        }
        let generated =
            rspice_simulation::netlist_gen::generate_netlist_hierarchical_with_variables(
                root_schematic,
                &[],
                &hierarchy,
                &variables,
                &root_reference,
                &source_data,
            );
        let clashes = rspice_simulation::netlist_gen::plan_clashes(
            root_schematic.document(),
            &root_reference,
            rspice_simulation::netlist_gen::PlanStatements {
                design_variables: &variables,
                options_block: &model.sim_setup.options_block(),
                temperature: model.sim_setup.plan_states_temperature(),
                initial_conditions: &model.sim_setup.options.initial_conditions,
                nodesets: &model.sim_setup.options.nodesets,
            },
        );
        if let Some(error) = rspice_simulation::netlist_gen::refusal_of(&generated.errors, &clashes)
        {
            return Err(error);
        }
        let written = (generated.netlist.clone(), generated.line_map);
        Ok(DesignNetlist {
            source: rspice_design::netlist_document::name_generated_configuration(
                &**plan_configuration_sets(model)?,
                generated.netlist,
            ),
            named_sources,
            origin: design_file.map(std::path::Path::to_path_buf),
            warnings: generated.warnings,
            options_block: model.sim_setup.options_block(),
            written,
        })
    }

    /// Include explicitly authored measurements in the generated primary and
    /// its exports. Operand validation waits for preparation, where includes
    /// and model-owned parameters have been resolved into the execution deck.
    pub fn append_plan_measurements_to_generated_netlist(
        model: &Model,
        source: &str,
    ) -> Result<String, PreparationError> {
        let plan = model
            .sim_setup
            .stable_analysis_plan()
            .map_err(|error| PreparationError::new(PreparationStage::AnalysisPlan, error))?;
        let payload = model
            .workspace
            .content
            .plan_data(plan.id())
            .ok_or_else(|| {
                PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    "Missing active plan payload",
                )
            })?;
        measurements::append_to_generated_source(
            source,
            &payload.specification_definitions,
            &plan
                .instances()
                .iter()
                .filter(|instance| instance.enabled())
                .map(|instance| (instance.id(), instance.draft()))
                .collect(),
        )
    }

    /// Check the deck Run runs through the same dependency expansion, source
    /// checks, task construction, model binding, and execution-target
    /// contract used immediately before dispatch: Run on a deck's first step.
    ///
    /// The checked snapshot is retained behind a one-shot execution permit,
    /// with the identity of everything it was prepared from. The run then
    /// dispatches this very snapshot once none of it has moved, the deck's
    /// text, its file, its includes and its model files among it; nothing is
    /// prepared again in the frame that starts it.
    pub fn prepare_deck_run(
        &mut self,
        state: &impl RunHost,
    ) -> Result<PreparedRunMetadata, PreparationError> {
        self.clear_prepared_run();
        let snapshot = Self::build_prepared_snapshot(state, SimulationRunIntent::ManualDeck)?;
        let identity = super::run_inputs::RunInputIdentity::of_manual_deck(state, &snapshot)?;
        let metadata = snapshot.metadata();
        self.retain_prepared_run(
            snapshot,
            super::run_inputs::RetainedRunInputs::Held {
                identity,
                source_files: Default::default(),
            },
        )?;
        Ok(metadata)
    }

    /// Retain `snapshot` for dispatch, replacing whatever was retained, with
    /// what it was prepared from, which its dispatch checks.
    pub(super) fn retain_prepared_run(
        &mut self,
        snapshot: PreparedRunSnapshot,
        inputs: super::run_inputs::RetainedRunInputs,
    ) -> Result<(), PreparationError> {
        self.retained_run_generation = self.retained_run_generation.wrapping_add(1);
        self.retained_run_inputs = None;
        self.run_authorization.retain(snapshot)?;
        self.retained_run_inputs = Some(inputs);
        Ok(())
    }

    /// Freeze and start the tests `test_ids`, one after another in that
    /// order. Every test is prepared in a frozen copy of the host before any
    /// engine work begins, so a later test never reads edits made while an
    /// earlier one runs. A test that cannot be prepared is skipped: the
    /// Console and the Problems page keep why, and the rest run.
    pub fn prepare_and_start_tests(
        &mut self,
        state: &mut impl RunHost,
        test_ids: &[crate::product::SimulationPlanId],
    ) -> Result<super::TestsDispatchReceipt, String> {
        let mut seen = HashSet::with_capacity(test_ids.len());
        let test_ids = test_ids
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .collect::<Vec<_>>();
        if test_ids.is_empty() {
            return Err("No test is ticked: tick the tests to run in the tests list.".to_owned());
        }
        let member_count = u32::try_from(test_ids.len()).unwrap_or(u32::MAX);

        let mut frozen_state = state.freeze();
        let mut members = VecDeque::with_capacity(test_ids.len());
        let mut skipped = Vec::new();
        let mut task_count = 0_usize;
        for (index, plan_id) in test_ids.into_iter().enumerate() {
            let member_index = u32::try_from(index + 1).unwrap_or(u32::MAX);
            let plan_name = frozen_state
                .model_mut()
                .sim_setup
                .plan_name(plan_id)
                .map_or_else(
                    || "A deleted test".to_owned(),
                    |name| name.as_str().to_owned(),
                );
            let prepared =
                activate_campaign_plan(frozen_state.model_mut(), plan_id).and_then(|_| {
                    Self::build_prepared_snapshot(
                        &frozen_state,
                        SimulationRunIntent::SimulateRunSet,
                    )
                    .map_err(|error| error.to_string())
                });
            match prepared {
                Ok(snapshot) if snapshot.simulation_plan_id() == Some(plan_id) => {
                    task_count = task_count.saturating_add(snapshot.metadata().task_count);
                    members.push_back(super::PreparedCampaignMember {
                        test: plan_id,
                        plan_name,
                        member_index,
                        snapshot,
                    });
                }
                Ok(_) => skipped.push((
                    member_index,
                    plan_id,
                    plan_name,
                    "it was prepared as another test; run it again".to_owned(),
                )),
                Err(reason) => skipped.push((member_index, plan_id, plan_name, reason)),
            }
        }

        let campaign_id = crate::product::SimulationCampaignId::new();
        let started = members.len();
        self.clear_prepared_run();
        state.runs_mut().preflight.invalidate();
        self.design_execution_epoch = state.model().design_execution_epoch;
        let mut campaign = super::ActiveSimulationCampaign {
            id: campaign_id,
            member_count,
            completed_count: 0,
            failed_count: 0,
            skipped_count: 0,
            unmet: Vec::new(),
            cancelled: false,
            pending: members,
            started: crate::time_compat::Instant::now(),
        };
        state.model_mut().record(
            LogSeverity::Info,
            crate::diagnostics::LogSource::Run,
            format!("Running {member_count} enabled tests, {task_count} analyses"),
        );
        // A test that cannot be prepared is skipped at the press, whether the
        // tests start now or wait.
        for (member_index, test, plan_name, reason) in &skipped {
            let line = state.model_mut().record(
                LogSeverity::Error,
                crate::diagnostics::LogSource::Run,
                format!("{plan_name} was skipped: {reason}"),
            );
            campaign.skipped_count = campaign.skipped_count.saturating_add(1);
            Self::report_refused_member(
                state,
                RefusedMember {
                    campaign: campaign_id,
                    index: *member_index,
                    test: *test,
                    name: plan_name,
                },
                CampaignMemberRefusal::Preparation,
                reason,
                line,
            );
        }
        // The enabled tests asked for while a run goes wait behind it.
        if self.has_active_batch() || self.active_campaign.is_some() {
            self.queue_campaign(state.model_mut(), campaign, task_count);
        } else {
            self.active_campaign = Some(campaign);
            self.dispatch_next_campaign_member(state)?;
        }
        Ok(super::TestsDispatchReceipt {
            campaign_id,
            started,
            skipped: skipped
                .into_iter()
                .map(|(_, _, plan_name, reason)| (plan_name, reason))
                .collect(),
            task_count,
        })
    }

    pub(super) fn dispatch_next_campaign_member(
        &mut self,
        state: &mut impl RunHost,
    ) -> Result<(), String> {
        loop {
            let Some(mut campaign) = self.active_campaign.take() else {
                return Ok(());
            };
            let Some(member) = campaign.pending.pop_front() else {
                let failed = campaign.failed_count;
                let skipped = campaign.skipped_count;
                let (outcome, severity) = if campaign.cancelled {
                    ("stopped", LogSeverity::Warning)
                } else if failed == 0 && skipped == 0 {
                    (
                        "finished",
                        if campaign.unmet.is_empty() {
                            LogSeverity::Info
                        } else {
                            LogSeverity::Error
                        },
                    )
                } else {
                    ("finished with errors", LogSeverity::Error)
                };
                // Every run that ended is counted in `completed_count`, the
                // failed ones too; the summary counts each test once.
                let completed = campaign.completed_count.saturating_sub(failed);
                let skipped_words = if skipped == 0 {
                    String::new()
                } else {
                    format!(", {skipped} skipped")
                };
                let summary = state.model_mut().record(
                    severity,
                    crate::diagnostics::LogSource::Run,
                    [format!(
                        "Enabled tests {outcome}: {completed} completed, {failed} failed{skipped_words}"
                    )]
                    .into_iter()
                    .chain(super::UnmetTest::told(&campaign.unmet))
                    .collect::<Vec<_>>()
                    .join("\n"),
                );
                state.model_mut().simulation.execution.status = format!("Enabled tests {outcome}");
                // Tests the reader stopped are not news to them.
                if !campaign.cancelled {
                    state
                        .runs_mut()
                        .run_watch
                        .campaign_outcome(CampaignOutcome::Finished {
                            completed,
                            failed,
                            skipped,
                            unmet: campaign.unmet,
                            elapsed_seconds: campaign.started.elapsed().as_secs_f64(),
                            log_id: summary,
                        });
                }
                return Ok(());
            };
            let member_name = member.plan_name;
            let refused = RefusedMember {
                campaign: campaign.id,
                index: member.member_index,
                test: member.test,
                name: &member_name,
            };
            let membership = match crate::state::SimulationCampaignMembership::new(
                campaign.id,
                member.member_index,
                campaign.member_count,
            ) {
                Ok(membership) => membership,
                Err(error) => {
                    self.active_campaign = Some(campaign);
                    let line = state.model_mut().record(
                        LogSeverity::Error,
                        crate::diagnostics::LogSource::Run,
                        format!("{member_name} could not start: {error}"),
                    );
                    self.refuse_campaign_member(
                        state,
                        refused,
                        CampaignMemberRefusal::Start,
                        &error,
                        line,
                    );
                    continue;
                }
            };
            let dispatch = self
                .run_authorization
                .authorize_campaign_member(member.snapshot);
            self.active_campaign = Some(campaign);
            let dispatch = match dispatch {
                Ok(dispatch) => dispatch,
                Err(error) => {
                    let line = state.model_mut().record(
                        LogSeverity::Error,
                        crate::diagnostics::LogSource::Run,
                        format!("{member_name} could not start: {error}"),
                    );
                    self.refuse_campaign_member(
                        state,
                        refused,
                        CampaignMemberRefusal::Authorization,
                        &error,
                        line,
                    );
                    continue;
                }
            };
            match self.start_authorized_dispatch(
                state,
                dispatch,
                Some((membership, &member_name)),
                None,
                None,
            ) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    let line = state.model_mut().record(
                        LogSeverity::Error,
                        crate::diagnostics::LogSource::Run,
                        format!("{member_name} could not start: {error}"),
                    );
                    self.refuse_campaign_member(
                        state,
                        refused,
                        CampaignMemberRefusal::Start,
                        &error.to_string(),
                        line,
                    );
                }
            }
        }
    }

    /// Count a test that never became a run among the skipped, and file it
    /// where its failures would have been filed had it run.
    ///
    /// The Console line is the caller's, which knows what refused it, and it
    /// is the event. This is the condition the event leaves: the summary
    /// counts the test as skipped, the Problems page names it beside the
    /// tests that ran until a later run supersedes them all, and the shell
    /// announces it, since no run of it will ever end for the shell to see.
    fn refuse_campaign_member(
        &mut self,
        state: &mut impl RunHost,
        member: RefusedMember<'_>,
        refusal: CampaignMemberRefusal,
        error: &str,
        line: u64,
    ) {
        let campaign = self
            .active_campaign
            .as_mut()
            .expect("a test is skipped while the enabled tests run");
        campaign.skipped_count = campaign.skipped_count.saturating_add(1);
        Self::report_refused_member(state, member, refusal, error, line);
    }

    /// File the skipped test `member` with the Problems page and the status
    /// bar.
    fn report_refused_member(
        state: &mut impl RunHost,
        member: RefusedMember<'_>,
        refusal: CampaignMemberRefusal,
        error: &str,
        line: u64,
    ) {
        let facts = state.slot_facts();
        state
            .model_mut()
            .publish_campaign_member_refusal(member, refusal, error, facts);
        state
            .runs_mut()
            .run_watch
            .campaign_outcome(CampaignOutcome::MemberRefused {
                test: member.name.to_owned(),
                plan: member.test,
                reason: error.to_owned(),
                log_id: line,
            });
    }

    pub(super) fn complete_campaign_member(
        &mut self,
        state: &mut impl RunHost,
        succeeded: bool,
        run: Option<u64>,
    ) {
        let Some(campaign) = self.active_campaign.as_mut() else {
            return;
        };
        campaign.completed_count = campaign.completed_count.saturating_add(1);
        if !succeeded {
            campaign.failed_count = campaign.failed_count.saturating_add(1);
        } else if let Some(unmet) = run.and_then(|run| unmet_test(state.model(), run)) {
            campaign.unmet.push(unmet);
        }
        if let Err(error) = self.dispatch_next_campaign_member(state) {
            state.model_mut().record(
                LogSeverity::Error,
                crate::diagnostics::LogSource::Run,
                format!("The enabled tests stopped: {error}"),
            );
            self.active_campaign = None;
            state.model_mut().simulation.execution.status = "Enabled tests stopped".to_owned();
        }
    }

    pub fn clear_prepared_run(&mut self) {
        self.retained_run_generation = self.retained_run_generation.wrapping_add(1);
        self.retained_run_inputs = None;
        self.run_authorization.clear();
    }

    /// Whether the run retained as checked would be dispatched as it stands:
    /// nothing it was prepared from has moved, judged as its dispatch judges
    /// it. `false` where no run is retained.
    pub(crate) fn retained_run_is_current(&self, state: &impl RunHost) -> bool {
        let (Some(inputs), Some(snapshot)) = (
            self.retained_run_inputs.as_ref(),
            self.run_authorization.retained_snapshot(),
        ) else {
            return false;
        };
        inputs.still_current(state, snapshot).is_ok()
    }

    pub fn has_retained_manual_authorization(
        &self,
        expected_snapshot_digest: crate::product::ContentDigest,
    ) -> bool {
        self.run_authorization
            .retained_snapshot()
            .is_some_and(|snapshot| {
                snapshot.intent() == SimulationRunIntent::ManualDeck
                    && snapshot.digest() == expected_snapshot_digest
            })
    }

    /// Validate and consume an explicitly retained preflight snapshot. Run
    /// and collaborative approval both prepare through an owning workflow
    /// before they request dispatch; the controller never
    /// manufactures hidden authorization at this final boundary.
    ///
    /// A run set or a manual deck dispatches the very snapshot its
    /// preparation authorized, once nothing it was prepared from has moved;
    /// nothing is prepared here.
    pub fn consume_snapshot_for_dispatch(
        &mut self,
        state: &impl RunHost,
    ) -> Result<AuthorizedRunDispatch, PreparationError> {
        self.consume_snapshot_and_deck(state)
            .map(|(dispatch, _)| dispatch)
    }

    /// [`Self::consume_snapshot_for_dispatch`], with the deck a manual
    /// deck's snapshot was prepared from, its text shared with the deck
    /// rather than copied out of the snapshot.
    pub(super) fn consume_snapshot_and_deck(
        &mut self,
        state: &impl RunHost,
    ) -> Result<
        (
            AuthorizedRunDispatch,
            Option<super::run_inputs::PreparedDeck>,
        ),
        PreparationError,
    > {
        let intent = state.model().simulation.execution.run_intent;
        let inputs = self.retained_run_inputs.take();
        let deck = inputs
            .as_ref()
            .and_then(super::run_inputs::RetainedRunInputs::prepared_deck);
        self.run_authorization
            .consume(intent, |snapshot| {
                inputs
                    .ok_or_else(super::run_inputs::unaccounted_run)?
                    .still_current(state, snapshot)
            })
            .map(|dispatch| (dispatch, deck))
    }

    pub fn build_prepared_snapshot(
        state: &impl RunHost,
        intent: SimulationRunIntent,
    ) -> Result<PreparedRunSnapshot, PreparationError> {
        match intent {
            SimulationRunIntent::SimulateRunSet => Self::build_prepared_run_set(state),
            SimulationRunIntent::ManualDeck => Self::build_prepared_manual_deck(state),
        }
    }

    fn build_prepared_run_set(
        state: &impl RunHost,
    ) -> Result<PreparedRunSnapshot, PreparationError> {
        Self::build_prepared_run_set_reading(state, &crate::simulation::table_route::SourceFiles)
    }

    /// [`Self::build_prepared_run_set`], with the data files read through
    /// `files`.
    fn build_prepared_run_set_reading(
        state: &impl RunHost,
        files: &dyn rspice_simulation::netlist_gen::NetlistSourceHost,
    ) -> Result<PreparedRunSnapshot, PreparationError> {
        #[cfg(any(test, feature = "test-support"))]
        thread_preparations::record(SimulationRunIntent::SimulateRunSet);
        let model = state.model();
        let execution_projection = plan_projection(model)?;
        let read = DesignRead::of(model, &execution_projection);
        let configuration_sets = plan_configuration_sets(model)?;
        crate::simulation::execution::preparation::build_prepared_run_set(
            &RunPreparationInputs {
                configuration_sets: &configuration_sets,
                ..run_preparation_inputs_reading(state.model(), state.veriloga_compilation(), files)
            },
            execution_projection,
        )
        .map(|snapshot| with_run_setup(model, snapshot, read))
    }

    fn build_prepared_manual_deck(
        state: &impl RunHost,
    ) -> Result<PreparedRunSnapshot, PreparationError> {
        #[cfg(any(test, feature = "test-support"))]
        thread_preparations::record(SimulationRunIntent::ManualDeck);
        crate::simulation::execution::preparation::build_prepared_manual_deck(
            &run_preparation_inputs(state),
            manual_source_inputs(state)?,
        )
    }
}

/// `snapshot` with the setup its run keeps, read from the test it was
/// prepared from as `model` holds it, and what it read beside the drawing.
fn with_run_setup(
    model: &Model,
    snapshot: PreparedRunSnapshot,
    read: DesignRead,
) -> PreparedRunSnapshot {
    let setup = snapshot
        .simulation_plan_id()
        .and_then(|test| test_setup(model, test));
    with_kept_setup(snapshot, setup.as_ref(), read)
}

/// The test `test`'s setup as `model` holds it.
fn test_setup(model: &Model, test: crate::product::SimulationPlanId) -> Option<TestSetup> {
    TestSetup::of(
        &model.sim_setup,
        &model.workspace.content.simulation_plan_payloads,
        test,
    )
    .ok()
}

/// `snapshot` with `setup` kept, when it is the setup of the test the
/// snapshot was prepared from: with the numbers its deck's variables came
/// to, the design it ran by its digest, the stimuli its sources read and the
/// models its circuit read.
fn with_kept_setup(
    snapshot: PreparedRunSnapshot,
    setup: Option<&TestSetup>,
    read: DesignRead,
) -> PreparedRunSnapshot {
    let Some(setup) = setup.filter(|setup| snapshot.simulation_plan_id() == Some(setup.test()))
    else {
        return snapshot;
    };
    let variables = snapshot
        .facts()
        .map(|facts| rspice_simulation_contract::run_setup::resolved_variables(&facts.variables))
        .unwrap_or_default();
    let mut models = read.models;
    models.extend(
        rspice_app_state::workbench::app_state::design_history::project_models_read(
            snapshot.project_model_sources(),
        ),
    );
    let kept = setup.kept(read.design, variables, read.stimuli).ok();
    snapshot.with_setup(kept.map(|kept| kept.reading(models)))
}

/// The deck a manual run is prepared from: the deck in front of the netlist
/// editor, read from its file.
pub fn manual_source_inputs(
    state: &impl RunHost,
) -> Result<crate::simulation::execution::preparation::ManualSourceInputs<'_>, PreparationError> {
    manual_source_inputs_in(state.model(), state.manual_deck())
}

/// [`manual_source_inputs`], read from the model and the deck in front. With
/// no deck in front the run reads the editor's text, from beside the
/// design's file.
pub fn manual_source_inputs_in<'a>(
    model: &'a Model,
    deck: Option<crate::simulation::ManualDeck<'a>>,
) -> Result<crate::simulation::execution::preparation::ManualSourceInputs<'a>, PreparationError> {
    Ok(match deck {
        Some(deck) => deck_source_inputs(deck),
        None => crate::simulation::execution::preparation::ManualSourceInputs {
            source: model.simulation.source.netlist_content.as_str(),
            origin: model.design_file(),
            stored: None,
        },
    })
}

/// The deck `deck`, as a manual run reads it.
fn deck_source_inputs(
    deck: crate::simulation::ManualDeck<'_>,
) -> crate::simulation::execution::preparation::ManualSourceInputs<'_> {
    crate::simulation::execution::preparation::ManualSourceInputs {
        source: deck.text.as_str(),
        // A deck the project keeps as text has no folder: it reads the
        // files kept with it.
        origin: match deck.origin {
            crate::simulation::DeckOrigin::File(path) => Some(path),
            crate::simulation::DeckOrigin::Stored { .. } => None,
        },
        stored: match deck.origin {
            crate::simulation::DeckOrigin::File(_) => None,
            crate::simulation::DeckOrigin::Stored { files } => Some(
                crate::simulation::execution::preparation::StoredDeckInputs {
                    name: deck.name,
                    files,
                },
            ),
        },
    }
}

/// Stable cache identity for analysis-independent design inspection.
///
/// Presentation-only selection state is intentionally excluded. Every source
/// input capable of changing hierarchy, variables, PVT expression context,
/// model cards, or option materialization participates.
///
/// The catalogue contributes
/// [`ModelLibraryManager::design_inspection_catalog_key`], not its execution
/// digest. Both are content, so both are equally sound against a catalogue
/// replaced wholesale, but the execution digest serializes every library in the
/// corpus and this key is asked for on every frame the Bins & geometry page or
/// the analysis editor paints. See that method for what the key covers and why
/// the coverage is complete.
///
/// The open drawing, the cell libraries and the test's setup contribute
/// their content stamps: equal stamps, equal documents. An edit of the open
/// drawing need not move the revisions above, and the deck reads the
/// drawing as it stands.
pub fn design_inspection_input_digest(model: &Model) -> crate::product::ContentDigest {
    let plan_identity = model.sim_setup.analysis_plan.as_ref().map_or_else(
        || "none".to_owned(),
        |plan| format!("{}:{}", plan.id(), plan.revision().get()),
    );
    let model_library_identity = model.model_library_manager.design_inspection_catalog_key();
    let material = format!(
        "{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{:?}\0{:?}\0{:?}",
        model.design_execution_epoch,
        model.workspace.content.project.revision().get(),
        model.plan_root_reference().key(),
        model.workspace.content.active_view.key(),
        plan_identity,
        model.sim_setup.reference_pvt.temperature_celsius,
        model.sim_setup.options_block(),
        model_library_identity,
        model.schematic.editor_ref().design.content_stamp(),
        model.library_manager.content_stamp(),
        model.sim_setup.setup.content_stamp(),
    );
    content_digest(
        "rspice.analysis-independent-design-inspection/v4",
        material.as_bytes(),
    )
}

#[cfg(test)]
fn touchstone_export_policy<'a>(
    dialog: &rspice_simulation_contract::sp_draft::SpDialogState,
    model: &Model,
    tasks: impl IntoIterator<Item = &'a QueuedAnalysis>,
    source_path: Option<&Path>,
) -> Result<TouchstoneExportPolicy, PreparationError> {
    crate::simulation::execution::preparation::touchstone_export_policy(
        dialog,
        model.schematic.document(),
        tasks,
        source_path,
    )
}

#[cfg(test)]
fn reject_deferred_external_sources(netlist: &str) -> Result<(), PreparationError> {
    reject_deferred_external_sources_with_project_runtimes(
        netlist,
        &Default::default(),
        &Default::default(),
        rspice_core::ResourceLimits::default(),
    )?;
    validated_executable_hierarchy(netlist).map(|_| ())
}

#[cfg(any(test, feature = "test-support"))]
impl SimulationController {
    /// Retain a snapshot a test prepared from `state` as a preparation does:
    /// with the identity of `state`'s inputs, which its dispatch checks. The
    /// test prepared it with the plain data-file host, so no data-file answer
    /// is held for dispatch to ask again.
    pub fn retain_prepared_from(
        &mut self,
        state: &impl RunHost,
        snapshot: PreparedRunSnapshot,
    ) -> Result<(), PreparationError> {
        let identity = match snapshot.intent() {
            SimulationRunIntent::SimulateRunSet => {
                super::run_inputs::RunInputIdentity::of_run_set(state)
            }
            SimulationRunIntent::ManualDeck => {
                super::run_inputs::RunInputIdentity::of_manual_deck(state, &snapshot)?
            }
        };
        self.retain_prepared_run(
            snapshot,
            super::run_inputs::RetainedRunInputs::Held {
                identity,
                source_files: Default::default(),
            },
        )
    }
}

/// Test-only record of every preparation run on the calling thread, so a test
/// can state that a frame prepared nothing.
#[cfg(any(test, feature = "test-support"))]
pub mod thread_preparations {
    use std::cell::RefCell;

    use crate::simulation::execution::SimulationRunIntent;

    thread_local! {
        static PREPARED: RefCell<Vec<SimulationRunIntent>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn record(intent: SimulationRunIntent) {
        PREPARED.with(|prepared| prepared.borrow_mut().push(intent));
    }

    /// The preparations this thread ran since the last call, which forgets
    /// them.
    pub fn take() -> Vec<SimulationRunIntent> {
        PREPARED.with(|prepared| std::mem::take(&mut *prepared.borrow_mut()))
    }
}

#[cfg(test)]
mod binned_family_tests;
#[cfg(test)]
mod design_variable_tests;
#[cfg(test)]
mod dispatch_parity_tests;
#[cfg(test)]
mod named_source_tests;
#[cfg(test)]
mod part_sweep_tests;
#[cfg(test)]
mod recorded_fft_tests;
#[cfg(test)]
mod stimulus_tests;
// Visible to the crate rather than private, because `runnable_state` is the
// one fixture in this layer that produces a preparable project: the
// projection ratchet prepares one on the run test host, and the shell's
// feature tests build their whole sessions from it.
#[cfg(test)]
pub(crate) mod tests;
