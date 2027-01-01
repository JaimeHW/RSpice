//! The prepared execution snapshot.
//!
//! An immutable capture of everything a run executes against, taken at the
//! moment the run is authorized. Preparation errors are reported here rather
//! than discovered mid-run.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::execution::SimulationRunIntent;
use crate::netlist_gen::CrossProbeSnapshot;
use crate::output_contract::PreparedSavedOutput;
use crate::preparation::QueuedAnalysis;
pub use crate::preparation::touchstone::TouchstoneExportPolicy;
use rspice_results::run_receipt::PreparedModelSourceIdentity;
use rspice_results::run_receipt::PreparedSourceCheckReceipt;
use rspice_results::run_receipt::SealedHierarchyMap;
use rspice_results::specification::PreparedSpecification;
use rspice_results::specification::PreparedSpecificationPolicy;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::numeric_override::AnalysisNumericOverride;
use rspice_simulation_contract::run_set::{RunSetDimensionKind, RunSetState, RunSetTargets};
use rspice_vocabulary::product::ModelSections;
use rspice_vocabulary::product::{
    AnalysisInstanceId, ContentDigest, ObjectRevision, SimulationPlanId,
};
// The receipt's source domain is named by `snapshot/run_receipt.rs`; the
// snapshot suite reaches it through this module's glob.
#[cfg(test)]
use rspice_results::provenance::AnalysisResultSourceDomain;

use super::permit::ConsumedExecutionPermit;
use crate::execution_artifact::ExecutionArtifactEnvelope;
use crate::execution_artifact::PreparedDependencyBinding;
use crate::execution_artifact::ResolvedExecutionDependencies;
use crate::execution_identity::analysis_config_digest;
use crate::prepared_dependency::ExecutionArtifactError;
use crate::prepared_dependency::ExecutionArtifactKind;
use crate::prepared_dependency::validate_prepared_dependency_contract_with_options;
use rspice_vocabulary::canonical::CanonicalWriter;

pub(crate) mod bound_cards;
mod corner_veriloga;
pub(crate) use corner_veriloga::CornerVerilogARuntimes;
mod declared_points;
mod derived_identity;
mod each_deck;
mod engine_refusals;
pub use engine_refusals::{
    DeckBuildProgress, DeckConverters, EngineCheck, EngineRefusal, EngineRefusalKind, RefusedTask,
};
mod hierarchy_map;
mod participation;
mod point_decks;
mod point_settings;
mod pvt_preparation;
mod run_facts;
mod run_set_room;
mod transient_checkpoint;
pub(crate) use point_settings::PointSettings;
pub(crate) use run_facts::{settings_digest, stated_facts};
pub use run_set_room::run_set_machine;
pub(crate) use run_set_room::{RunSetRoom, proven_results_bytes};
mod run_receipt;
mod saved_outputs;
mod task_deck;

use declared_points::expand_temperature_run_point_tasks;
pub use derived_identity::PSS_SPECTRUM_ROLE;
use derived_identity::{global_run_set_point_role, operating_point_run_point_role};
use participation::{expand_global_run_set_tasks, run_set_point_task_label};
use point_decks::PointDecks;
use pvt_preparation::{
    attributed_pvt_point, expand_pvt_point_tasks, operating_point_config, operating_point_spec,
    set_noise_temperature, temperature_point, validate_retained_operating_point_contract,
};
pub use run_receipt::result_source_domain;
use task_deck::TaskDeck;

use crate::preparation::{PreparationError, PreparationStage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavePolicy {
    /// Retain every dataset and signal produced by the selected engine
    /// analyses. RSpice currently exposes no narrower output-selection UI.
    RetainEngineProducedResults,
    /// Simulation-plan-owned controls authenticated with the prepared run.
    PlanOwned {
        output_selection_mode: rspice_simulation_contract::output_policy::OutputSelectionMode,
        retained_dataset_limit: usize,
        /// The cap on what one run keeps, when one is set.
        maximum_storage_bytes: Option<u64>,
        live_streaming_enabled: bool,
        retain_failure_diagnostics: bool,
    },
}

impl SavePolicy {
    /// What a plan saves, under what its project keeps: the plan's choices,
    /// with the runs kept and the cap on one run's disk from `retention`,
    /// which a browser always holds to its own.
    pub fn plan_owned(
        policy: rspice_simulation_contract::output_policy::SimulationSavePolicy,
        retention: rspice_simulation_contract::output_policy::RunRetention,
    ) -> Self {
        Self::PlanOwned {
            output_selection_mode: policy.output_selection_mode,
            retained_dataset_limit: retention.runs_kept.clamp(
                1,
                rspice_simulation_contract::output_policy::RunRetention::MOST_RUNS_KEPT,
            ),
            maximum_storage_bytes: retention
                .cap(cfg!(target_arch = "wasm32"))
                .map(|cap| cap.max(1)),
            live_streaming_enabled: policy.live_streaming_enabled,
            retain_failure_diagnostics: policy.retain_failure_diagnostics,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::RetainEngineProducedResults => "Retain engine-produced results",
            Self::PlanOwned { .. } => "Plan-owned save and streaming policy",
        }
    }

    const fn tag(self) -> u8 {
        match self {
            Self::RetainEngineProducedResults => 0,
            Self::PlanOwned { .. } => 1,
        }
    }

    pub const fn retained_dataset_limit(self) -> Option<usize> {
        match self {
            Self::RetainEngineProducedResults => None,
            Self::PlanOwned {
                retained_dataset_limit,
                ..
            } => Some(retained_dataset_limit),
        }
    }

    pub const fn output_selection_mode(
        self,
    ) -> rspice_simulation_contract::output_policy::OutputSelectionMode {
        match self {
            Self::RetainEngineProducedResults => {
                rspice_simulation_contract::output_policy::OutputSelectionMode::SaveAll
            }
            Self::PlanOwned {
                output_selection_mode,
                ..
            } => output_selection_mode,
        }
    }

    /// Hard ceiling for the retained evidence owned by one prepared run,
    /// when a cap is set.
    ///
    /// Manual-deck execution intentionally has no plan-owned ceiling. Studio
    /// runs authenticate this value in the prepared snapshot and enforce it a
    /// second time when terminal analysis evidence is about to enter the run.
    pub const fn maximum_storage_bytes(self) -> Option<u64> {
        match self {
            Self::RetainEngineProducedResults => None,
            Self::PlanOwned {
                maximum_storage_bytes,
                ..
            } => maximum_storage_bytes,
        }
    }

    pub const fn live_streaming_enabled(self) -> bool {
        match self {
            Self::RetainEngineProducedResults => true,
            Self::PlanOwned {
                live_streaming_enabled,
                ..
            } => live_streaming_enabled,
        }
    }

    pub const fn retain_failure_diagnostics(self) -> bool {
        match self {
            Self::RetainEngineProducedResults => true,
            Self::PlanOwned {
                retain_failure_diagnostics,
                ..
            } => retain_failure_diagnostics,
        }
    }

    fn encode(self, writer: &mut CanonicalWriter) {
        writer.u8(self.tag());
        if let Self::PlanOwned {
            output_selection_mode,
            retained_dataset_limit,
            maximum_storage_bytes,
            live_streaming_enabled,
            retain_failure_diagnostics,
        } = self
        {
            writer.u8(match output_selection_mode {
                rspice_simulation_contract::output_policy::OutputSelectionMode::ExplicitOnly => 1,
                rspice_simulation_contract::output_policy::OutputSelectionMode::SaveAll => 2,
            });
            writer.usize(retained_dataset_limit);
            match maximum_storage_bytes {
                Some(bytes) => {
                    writer.u8(1);
                    writer.u64(bytes);
                }
                None => writer.u8(0),
            }
            writer.bool(live_streaming_enabled);
            writer.bool(retain_failure_diagnostics);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionTargetCapabilities {
    label: &'static str,
    background_execution: bool,
    cancellable: bool,
    sealed_netlist_input: bool,
    pub(in crate::execution) max_parallel_tasks: u64,
}

impl ExecutionTargetCapabilities {
    pub fn current() -> Self {
        #[cfg(target_arch = "wasm32")]
        let label = "Browser module worker";
        #[cfg(not(target_arch = "wasm32"))]
        let label = "Desktop task pool";

        Self {
            label,
            background_execution: true,
            // Browser workers are terminated synchronously. Native execution
            // cooperatively polls the same typed abort signal through every
            // analysis service and core long-running loop.
            cancellable: true,
            sealed_netlist_input: true,
            max_parallel_tasks: machine_parallel_tasks(),
        }
    }

    pub const fn label(&self) -> &'static str {
        self.label
    }

    /// The most tasks of one run this target solves at once: a desktop's
    /// cores, the browser's one worker. The controller narrows it to what
    /// memory and the reader's preference allow.
    pub const fn max_parallel_tasks(&self) -> u64 {
        self.max_parallel_tasks
    }

    /// What the target does with a run's tasks, in the reader's words:
    /// "Up to 12 tasks at once", or "One task at a time".
    pub fn pool_words(&self) -> String {
        pool_words(usize::try_from(self.max_parallel_tasks).unwrap_or(usize::MAX))
    }

    fn encode(&self, writer: &mut CanonicalWriter) {
        writer.domain("target-capabilities");
        writer.string(self.label);
        writer.bool(self.background_execution);
        writer.bool(self.cancellable);
        writer.bool(self.sealed_netlist_input);
        // How many tasks solve at once is the machine's, not the run's: a
        // run solves the same at any width, so the same run prepared on
        // another machine is the same snapshot.
    }
}

/// How many tasks of one run this machine solves at once: one a core on a
/// desktop, where each task's own parallel work shares the same cores (see
/// [`crate::runner::SimulationRunner::run_in_shared_pool`]); one in a
/// browser, whose run has one worker.
fn machine_parallel_tasks() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        1
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::thread::available_parallelism().map_or(1, |cores| cores.get() as u64)
    }
}

/// `width` tasks at once in the reader's words: "Up to 12 tasks at once", or
/// "One task at a time".
pub fn pool_words(width: usize) -> String {
    if width <= 1 {
        "One task at a time".to_owned()
    } else {
        format!("Up to {width} tasks at once")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ModelSourceIdentity {
    label: String,
    digest: ContentDigest,
}

impl ModelSourceIdentity {
    pub(crate) fn new(label: impl Into<String>, digest: ContentDigest) -> Self {
        Self {
            label: label.into(),
            digest,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunSourceReceipt {
    SchematicDrc(ContentDigest),
    ManualSourceCheck(ContentDigest),
}

impl RunSourceReceipt {
    pub(crate) const fn digest(self) -> ContentDigest {
        match self {
            Self::SchematicDrc(digest) | Self::ManualSourceCheck(digest) => digest,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::SchematicDrc(_) => "Schematic check",
            Self::ManualSourceCheck(_) => "Netlist check",
        }
    }

    const fn durable(self) -> PreparedSourceCheckReceipt {
        match self {
            Self::SchematicDrc(digest) => PreparedSourceCheckReceipt::SchematicDrc(digest),
            Self::ManualSourceCheck(digest) => {
                PreparedSourceCheckReceipt::ManualSourceCheck(digest)
            }
        }
    }

    fn encode(self, writer: &mut CanonicalWriter) {
        writer.domain("source-check-receipt");
        match self {
            Self::SchematicDrc(digest) => {
                writer.u8(0);
                writer.digest(digest);
            }
            Self::ManualSourceCheck(digest) => {
                writer.u8(1);
                writer.digest(digest);
            }
        }
    }
}

/// One immutable analysis task frozen before snapshot authorization.
///
/// Identity, source revision, graph edges, display label, authenticated engine
/// payload, and payload digest deliberately live in one record. Keeping these
/// fields together prevents parallel-vector drift and makes it impossible for
/// dispatch authorization to shed graph provenance accidentally.
#[derive(Debug, Clone)]
pub struct PreparedTask {
    instance_id: AnalysisInstanceId,
    /// How `instance_id` was derived, for a task the run expanded rather than
    /// the plan authored. See `snapshot/derived_identity.rs`.
    derivation: Option<rspice_vocabulary::product::DerivedAnalysisIdentity>,
    authored_instance_id: AnalysisInstanceId,
    source_revision: ObjectRevision,
    dependencies: Vec<AnalysisInstanceId>,
    dependency_bindings: Vec<PreparedDependencyBinding>,
    label: String,
    config_digest: ContentDigest,
    task: QueuedAnalysis,
    saved_output_contracts: Vec<PreparedSavedOutput>,
    /// Explicit per-instance override. Stable plan tasks always set this for
    /// S-parameter analyses; manual-deck tasks inherit the run-level policy.
    touchstone_export: Option<TouchstoneExportPolicy>,
    /// The deck this task runs, where it is not the run's own: its point's,
    /// and the cards only this task has.
    executable_netlist_override: Option<TaskDeck>,
    /// The Verilog-A this task's deck names, where its deck names other
    /// sources than the run's. `None` installs the run's set. Derived from the
    /// final deck, so a task handed another task's deck installs that deck's.
    veriloga_runtimes: Option<crate::veriloga::PreparedVerilogARuntimeSet>,
    /// Circuit source before analysis-local numerical/observation cards.
    source_basis_digest: Option<ContentDigest>,
    /// The PVT point this task was expanded to. Only per-point expansion sets
    /// it; a task that runs once for the whole declared space has no point,
    /// and naming one would attribute its results to a corner it never solved.
    pvt_point: Option<rspice_results::provenance::AnalysisResultPvtPoint>,
    /// The Monte Carlo trial or `.STEP` point this transient solves, with the
    /// coordinate the point takes. Set with the member the task names.
    family_member: Option<rspice_results::provenance::AnalysisResultFamilyMember>,
    /// The PVT declaration this task solves one point of. The declaration is
    /// never dispatched, so this is the only record of which base analysis it
    /// ran and where this point sits in the space it declared.
    declared_point: Option<crate::point_family::DeclaredRunPoint>,
    /// Temperature and supply overrides applied to the parsed task deck.
    /// Process selection is already present in `executable_netlist_override`.
    execution_environment: Option<crate::runner::AnalysisExecutionEnvironment>,
    /// Which points of the global Run Set the authored analysis declared this
    /// task at. Consumed by the expansion below and by nothing after it: it
    /// decides which tasks exist, never what one task computes, so it is
    /// deliberately absent from the payload digest.
    run_at: rspice_simulation_contract::analysis_run_at::AnalysisRunAt,
    /// Cards only this task's deck carries. See [`bound_cards`]: they change
    /// the solve, so they are part of the payload digest.
    bound_observation_cards: Vec<String>,
    /// The state-card tasks this transient captures states for, one per
    /// bound state card. Who reads a state does not change the solve; the
    /// cards do, and they are in `bound_observation_cards`.
    bound_state_readers: Vec<bound_cards::BoundStateReader>,
    transient_resumes: Arc<[rspice_results::transient_checkpoint::TransientCheckpointEvidence]>,
    /// The transient state a small-signal card with `ACTIMES=` or
    /// `CHECKPOINT=` linearizes around: the transient dependency whose state
    /// it is, and the card's one time or the sealed checkpoint's. Known at
    /// binding; `None` for every other task.
    transient_state: Option<rspice_results::provenance::AnalysisResultTransientState>,
}

impl PreparedTask {
    /// The deck this task runs, of a run whose own is `run`.
    fn deck<'a>(&'a self, run: &'a TaskDeck) -> &'a TaskDeck {
        self.executable_netlist_override.as_ref().unwrap_or(run)
    }

    /// The deck this task runs, to add a card of its own to.
    fn deck_mut(&mut self, run: &TaskDeck) -> &mut TaskDeck {
        self.executable_netlist_override
            .get_or_insert_with(|| run.clone())
    }

    pub(crate) fn new(
        instance_id: AnalysisInstanceId,
        source_revision: ObjectRevision,
        dependencies: Vec<AnalysisInstanceId>,
        label: impl Into<String>,
        task: QueuedAnalysis,
    ) -> Self {
        let config_digest = analysis_config_digest(
            &task.analysis_line,
            &task.spec,
            task.config.as_ref(),
            &task.spec_options,
            task.numeric_override.as_ref(),
        );
        Self {
            instance_id,
            derivation: None,
            authored_instance_id: instance_id,
            source_revision,
            dependencies,
            dependency_bindings: Vec::new(),
            label: label.into(),
            config_digest,
            task,
            saved_output_contracts: Vec::new(),
            touchstone_export: None,
            executable_netlist_override: None,
            veriloga_runtimes: None,
            source_basis_digest: None,
            pvt_point: None,
            family_member: None,
            declared_point: None,
            execution_environment: None,
            run_at: rspice_simulation_contract::analysis_run_at::AnalysisRunAt::default(),
            bound_observation_cards: Vec::new(),
            bound_state_readers: Vec::new(),
            transient_resumes: Arc::from([]),
            transient_state: None,
        }
    }

    /// Whether this task's card linearizes around a transient state. Its
    /// deck is its own, so its card stays out of the run's.
    pub(crate) const fn reads_transient_state(&self) -> bool {
        self.transient_state.is_some()
    }

    /// Record the transient state this task's card linearizes around.
    pub(crate) const fn with_transient_state(
        mut self,
        state: Option<rspice_results::provenance::AnalysisResultTransientState>,
    ) -> Self {
        self.transient_state = state;
        self
    }

    /// Declare which points of the global Run Set this task runs at.
    ///
    /// Only the plan-backed builder calls it. A manual deck carries its own
    /// `.step` and `.temp` directives and has no global Run Set to participate
    /// in, so it keeps the default.
    pub(crate) fn with_run_at(
        mut self,
        run_at: rspice_simulation_contract::analysis_run_at::AnalysisRunAt,
    ) -> Self {
        self.run_at = run_at;
        self
    }

    pub(crate) fn with_saved_output_contracts(
        mut self,
        contracts: Vec<PreparedSavedOutput>,
    ) -> Self {
        self.saved_output_contracts = contracts;
        self
    }

    pub(crate) fn with_touchstone_export_policy(mut self, policy: TouchstoneExportPolicy) -> Self {
        self.touchstone_export = Some(policy);
        self
    }

    pub(crate) fn set_dependency_bindings(&mut self, bindings: Vec<PreparedDependencyBinding>) {
        self.dependency_bindings = bindings;
    }

    pub(crate) fn set_dependencies(&mut self, dependencies: Vec<AnalysisInstanceId>) {
        self.dependencies = dependencies;
    }

    pub const fn instance_id(&self) -> AnalysisInstanceId {
        self.instance_id
    }

    /// Which points of the global Run Set this task's analysis declared, for
    /// the gates that must price the queue before it is expanded.
    pub const fn run_at(&self) -> &rspice_simulation_contract::analysis_run_at::AnalysisRunAt {
        &self.run_at
    }

    pub const fn source_revision(&self) -> ObjectRevision {
        self.source_revision
    }

    pub fn dependencies(&self) -> &[AnalysisInstanceId] {
        &self.dependencies
    }

    /// Exact producer identities and artifact kinds frozen during preparation.
    pub fn dependency_bindings(&self) -> &[PreparedDependencyBinding] {
        &self.dependency_bindings
    }

    /// Export policy captured for this task before point expansion.
    pub fn touchstone_export_policy(&self) -> Option<&TouchstoneExportPolicy> {
        self.touchstone_export.as_ref()
    }

    pub const fn config_digest(&self) -> ContentDigest {
        self.config_digest
    }

    pub const fn queued_analysis(&self) -> &QueuedAnalysis {
        &self.task
    }

    /// What the task is called where the reader sees it: its analysis's
    /// name, as the analyses table shows it.
    pub(crate) fn label(&self) -> &str {
        &self.label
    }

    /// Generated AC and noise tables belong to their analysis, even when
    /// instances share a name.
    pub fn authored_ac_data_cards(&self) -> Option<&str> {
        if (matches!(&self.task.spec, AnalysisSpec::AcData { table_options, .. } if !table_options.from_netlist)
            || matches!(&self.task.spec, AnalysisSpec::Noise { parameter_columns, .. } if !parameter_columns.is_empty()))
            && self.task.analysis_line.lines().any(|line| {
                line.split_whitespace()
                    .next()
                    .is_some_and(|word| word.eq_ignore_ascii_case(".DATA"))
            })
        {
            Some(&self.task.analysis_line)
        } else {
            None
        }
    }

    #[cfg(test)]
    pub const fn pvt_point(&self) -> Option<&rspice_results::provenance::AnalysisResultPvtPoint> {
        self.pvt_point.as_ref()
    }

    /// Record which trial or point of the deck's family this transient
    /// solves, and name the task after it.
    pub(crate) fn set_family_member(
        &mut self,
        member: rspice_results::provenance::AnalysisResultFamilyMember,
    ) {
        self.label = member.titled(&self.label);
        self.family_member = Some(member);
    }

    /// Attribute this family member to the PVT point it solves. A `.STEP`
    /// point that varies only the temperature is the point a temperature step
    /// expands to, so it is attributed exactly as that point is: the sections
    /// the test chooses, no supply axis, its own temperature, and nominal
    /// only at the run's reference temperature.
    pub(crate) fn attribute_temperature_member(
        &mut self,
        temperature_celsius: f64,
        reference_temperature_celsius: f64,
    ) -> Result<(), PreparationError> {
        let point = temperature_point(temperature_celsius, reference_temperature_celsius);
        self.pvt_point = Some(attributed_pvt_point(&point).map_err(|error| {
            PreparationError::new(
                PreparationStage::AnalysisPlan,
                format!("{} cannot be attributed: {error}", self.label),
            )
        })?);
        Ok(())
    }

    fn payload_digest(&self) -> ContentDigest {
        let analysis_digest = bound_cards::digest_with_cards(
            analysis_config_digest(
                &self.task.analysis_line,
                &self.task.spec,
                self.task.config.as_ref(),
                &self.task.spec_options,
                self.task.numeric_override.as_ref(),
            ),
            &self.bound_observation_cards,
        );
        let analysis_digest =
            transient_checkpoint::digest_with_resumes(analysis_digest, &self.transient_resumes);
        let Some(environment) = self.execution_environment.as_ref() else {
            return analysis_digest;
        };
        let mut writer = CanonicalWriter::new("rspice.analysis-run-set-environment/v1");
        writer.digest(analysis_digest);
        writer.f64(environment.temperature_celsius);
        writer.option(environment.supply_voltage.as_ref(), |writer, voltage| {
            writer.f64(*voltage);
        });
        writer.option(
            environment.nominal_supply_voltage.as_ref(),
            |writer, voltage| writer.f64(*voltage),
        );
        writer.usize(environment.supply_source_names.len());
        for source in &environment.supply_source_names {
            writer.string(source);
        }
        writer.finish()
    }
}

#[derive(Debug, Clone)]
struct PreparedPvtPoint {
    /// The sections the point reads in place of the test's own choice: none
    /// where no row of the run set sets a file's sections.
    sections: ModelSections,
    /// Whether this is the run's nominal point. Decided where the points are
    /// made and carried on to every result solved at it.
    nominal: bool,
    /// Whether the nominal point only stands in for the test's own
    /// conditions, some of which the run set does not list.
    stands_in: bool,
    voltage: Option<f64>,
    supply_source_names: Vec<String>,
    temperature_celsius: f64,
    /// Exact point-specific design-variable values, in declaration order.
    /// These are materialized as `.param` cards in the authenticated task
    /// source before the task digest is frozen.
    parameter_overrides: Vec<(String, String)>,
    /// The part each swept part's deck parameter among
    /// `parameter_overrides` sets, by the name its results are labelled
    /// with: `R1`, `amp/R3`, `M1:w`.
    part_names: Vec<(String, String)>,
    /// Exact independent source values materialized into the task deck.
    source_overrides: Vec<(String, String)>,
    /// Exact corner contract that owns process-model semantics for this
    /// point. Temperature-only axes do not carry one.
    corner_contract: Option<Arc<CornerContract>>,
    /// This point's identity in the Studio's global Run Set, as the point table
    /// and a per-analysis point selection both name it. Only the global
    /// expansion mints one; a corner or temperature declaration owns its own
    /// space, which no per-analysis participation addresses.
    run_set_point_key: Option<String>,
    /// The name the run set gives this point where a named corner made it:
    /// the corner's name, then the coordinates that tell it from the
    /// corner's other points. A Monte Carlo trial's point is named by its
    /// trial.
    corner: Option<String>,
    /// A Monte Carlo run's point: the trial it draws (`None` for the run's
    /// nominal point) and the lines that make the deck that trial, or
    /// nominal, spliced before its `.end`. `None` for every other point.
    monte_carlo: Option<(
        Option<rspice_results::provenance::AnalysisResultTrial>,
        String,
    )>,
}

/// Read-only fields rendered by the existing mockup preflight surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedRunMetadata {
    pub snapshot_digest: ContentDigest,
    pub source_digest: ContentDigest,
    pub receipt_digest: ContentDigest,
    pub receipt_label: &'static str,
    pub project_revision: u64,
    pub topology_revision: u64,
    pub analysis_ids: Vec<ContentDigest>,
    pub task_count: usize,
    pub saved_output_contract_count: usize,
    pub pvt_point_count: usize,
    /// What the target does with the run's tasks: "Up to 12 tasks at once".
    pub target: String,
    pub save_policy: &'static str,
    /// The analyses the run solves and keeps no waveform of: the test saves
    /// only its outputs, and none is read from them.
    pub unsaved_analyses: Vec<AnalysisInstanceId>,
    pub model_identity_count: usize,
    pub advisories: Vec<String>,
    /// Exact complete source files read while sealing a manual deck. Empty for
    /// schematic-generated runs and manual decks without external sources.
    pub sealed_source_dependencies: Vec<rspice_core::netlist::ResolvedIncludeDependency>,
    /// The host files the run's code models read (`d_source`, `d_vcd`, the
    /// tables), read once while preparing it.
    pub sealed_data_files: Vec<std::path::PathBuf>,
    /// What the run needs beyond the memory free, when it needs more than is
    /// free and fits what is installed: it is the reader's to start.
    pub memory_warning: Option<super::run_memory::MemoryWarning>,
}

/// Whole-run dispatch object that can only be created with a successfully
/// consumed generation permit.
#[derive(Debug)]
pub struct AuthorizedRunDispatch {
    digest: ContentDigest,
    intent: SimulationRunIntent,
    simulation_plan_id: Option<SimulationPlanId>,
    project_revision: u64,
    source_digest: ContentDigest,
    source_receipt: RunSourceReceipt,
    save_policy: SavePolicy,
    project_model_sources: Vec<PreparedModelSourceIdentity>,
    specifications: Vec<PreparedSpecification>,
    specification_policy: PreparedSpecificationPolicy,
    tasks: VecDeque<AuthorizedTaskDispatch>,
    executable_netlist: Arc<str>,
    advisories: Vec<String>,
    manual_source: Option<String>,
    /// The files its includes spliced in, as preparing it read them.
    sealed_source_dependencies: Vec<rspice_core::netlist::ResolvedIncludeDependency>,
    deck_outputs: super::DeckOutputs,
    cross_probe: Option<CrossProbeSnapshot>,
    hierarchy_map: SealedHierarchyMap,
    configuration: Option<rspice_results::run_receipt::RunConfiguration>,
    /// What the run sets the engine to, as its run records it.
    facts: Option<rspice_results::run_facts::RunFacts>,
    /// The setup its run keeps.
    setup: Option<rspice_results::run_setup::RunSetup>,
    /// What one of its tasks needs of the machine's memory at its peak.
    task_memory_bytes: u64,
}

/// Opaque task/netlist pair accepted by the runner's sole production start.
/// Its constructor and fields are private to the execution boundary.
#[derive(Debug)]
pub struct AuthorizedTaskDispatch {
    snapshot_digest: ContentDigest,
    instance_id: AnalysisInstanceId,
    /// Carried through authorization so the receipt dispatch seals says the
    /// same thing about identity as the one preflight sealed.
    derivation: Option<rspice_vocabulary::product::DerivedAnalysisIdentity>,
    authored_instance_id: AnalysisInstanceId,
    source_revision: ObjectRevision,
    dependencies: Vec<AnalysisInstanceId>,
    dependency_bindings: Vec<PreparedDependencyBinding>,
    label: String,
    config_digest: ContentDigest,
    task: QueuedAnalysis,
    saved_output_contracts: Vec<PreparedSavedOutput>,
    /// The deck the task runs, held as what it changes of the text it shares
    /// with the run's other tasks, and written out as the task starts.
    executable_netlist: TaskDeck,
    source_basis_digest: ContentDigest,
    project_veriloga_runtimes: crate::veriloga::PreparedVerilogARuntimeSet,
    measurement_references: crate::measurement_references::PreparedMeasurementReferences,
    data_files: crate::data_files::PreparedDataFiles,
    hdl_deck_directory: Option<std::path::PathBuf>,
    touchstone_export: TouchstoneExportPolicy,
    pvt_point: Option<rspice_results::provenance::AnalysisResultPvtPoint>,
    family_member: Option<rspice_results::provenance::AnalysisResultFamilyMember>,
    declared_point: Option<crate::point_family::DeclaredRunPoint>,
    execution_environment: Option<crate::runner::AnalysisExecutionEnvironment>,
    execution_limits: rspice_core::ResourceLimits,
    transient_state: Option<rspice_results::provenance::AnalysisResultTransientState>,
    bound_state_readers: Vec<bound_cards::BoundStateReader>,
    /// Where each line of `executable_netlist` was written, as far as the
    /// run's expansion map still describes it.
    source_lines: Option<Arc<rspice_core::netlist::ExpandedLineMap>>,
}

/// A prepared task paired with the exact batch-local artifacts required by
/// its authenticated dependency contract.
#[derive(Debug)]
pub struct ResolvedTaskDispatch {
    dispatch: AuthorizedTaskDispatch,
    pub(crate) dependencies: ResolvedExecutionDependencies,
}

impl AuthorizedRunDispatch {
    pub const fn digest(&self) -> ContentDigest {
        self.digest
    }

    pub const fn intent(&self) -> SimulationRunIntent {
        self.intent
    }

    pub const fn simulation_plan_id(&self) -> Option<SimulationPlanId> {
        self.simulation_plan_id
    }

    pub const fn save_policy(&self) -> SavePolicy {
        self.save_policy
    }

    pub fn task_count(&self) -> usize {
        self.tasks.len()
    }

    pub fn tasks(&self) -> impl Iterator<Item = &AuthorizedTaskDispatch> {
        self.tasks.iter()
    }

    pub fn into_tasks(self) -> VecDeque<AuthorizedTaskDispatch> {
        self.tasks
    }

    /// Keep only the tasks `chosen` names, each with every task it needs:
    /// the tasks whose results it reads, and the family its point is one of,
    /// its declaration and every other point of it, since a family is
    /// assembled from what its points solve as they solve it. `Err` names the
    /// first of `chosen` the run does not hold, and leaves every task in
    /// place.
    pub fn keep_tasks(&mut self, chosen: &[AnalysisInstanceId]) -> Result<(), AnalysisInstanceId> {
        if let Some(missing) = chosen
            .iter()
            .find(|id| !self.tasks.iter().any(|task| task.instance_id == **id))
        {
            return Err(*missing);
        }
        let mut kept: HashSet<AnalysisInstanceId> = chosen.iter().copied().collect();
        // A declaration comes after its points and a need before what needs
        // it, so the needs are gathered until a pass adds none.
        loop {
            let before = kept.len();
            for task in &self.tasks {
                let family = task
                    .declared_point
                    .is_some()
                    .then_some(task.authored_instance_id);
                if kept.contains(&task.instance_id) {
                    kept.extend(task.dependencies.iter().copied());
                    kept.extend(family);
                } else if family.is_some_and(|declaration| kept.contains(&declaration)) {
                    kept.insert(task.instance_id);
                }
            }
            if kept.len() == before {
                break;
            }
        }
        self.tasks.retain(|task| kept.contains(&task.instance_id));
        Ok(())
    }

    pub fn executable_netlist(&self) -> &str {
        &self.executable_netlist
    }

    /// The runtime the run holds of the Verilog-A source its deck names by
    /// `source_key`.
    pub fn veriloga_runtime(
        &self,
        source_key: &str,
    ) -> Option<&crate::veriloga::PreparedVerilogARuntime> {
        self.tasks
            .iter()
            .flat_map(|task| task.project_veriloga_runtimes.device_runtimes())
            .find(|runtime| runtime.source_key() == source_key)
    }

    /// [`Self::executable_netlist`], shared rather than copied.
    pub fn shared_executable_netlist(&self) -> &Arc<str> {
        &self.executable_netlist
    }

    pub fn advisories(&self) -> &[String] {
        &self.advisories
    }

    pub fn manual_source(&self) -> Option<&str> {
        self.manual_source.as_deref()
    }

    /// The files its includes spliced in, each with the text it had.
    pub fn sealed_source_dependencies(&self) -> &[rspice_core::netlist::ResolvedIncludeDependency] {
        &self.sealed_source_dependencies
    }

    /// The outputs a manual deck names, which its run plots; none for a run generated from
    /// the design, whose plan says what it plots.
    pub fn deck_outputs(&self) -> &super::DeckOutputs {
        &self.deck_outputs
    }

    pub fn take_cross_probe(&mut self) -> Option<CrossProbeSnapshot> {
        self.cross_probe.take()
    }

    /// What the run sets the engine to: the temperatures its tasks solve at,
    /// what its points step, and the design variables and options its deck
    /// states. `None` for a run whose preparation read none.
    pub fn facts(&self) -> Option<&rspice_results::run_facts::RunFacts> {
        self.facts.as_ref()
    }

    /// The setup its run keeps: the test it was prepared from, written out.
    /// `None` for a run no test made.
    pub fn setup(&self) -> Option<&rspice_results::run_setup::RunSetup> {
        self.setup.as_ref()
    }

    /// What one of the run's tasks needs of the machine's memory at its
    /// peak, read off its flattened deck: what bounds how many run at once.
    pub const fn task_memory_bytes(&self) -> u64 {
        self.task_memory_bytes
    }
}

impl AuthorizedTaskDispatch {
    pub fn dependency_bindings(&self) -> &[PreparedDependencyBinding] {
        &self.dependency_bindings
    }

    pub const fn snapshot_digest(&self) -> ContentDigest {
        self.snapshot_digest
    }

    pub const fn instance_id(&self) -> AnalysisInstanceId {
        self.instance_id
    }

    pub const fn authored_instance_id(&self) -> AnalysisInstanceId {
        self.authored_instance_id
    }

    pub const fn source_revision(&self) -> ObjectRevision {
        self.source_revision
    }

    pub fn dependencies(&self) -> &[AnalysisInstanceId] {
        &self.dependencies
    }

    /// The PVT point this task was expanded to, or `None` when the task is not
    /// point-specific.
    pub const fn pvt_point(&self) -> Option<&rspice_results::provenance::AnalysisResultPvtPoint> {
        self.pvt_point.as_ref()
    }

    /// The Monte Carlo trial or `.STEP` point this transient solves, or
    /// `None` when it solves the deck as it stands.
    pub const fn family_member(
        &self,
    ) -> Option<&rspice_results::provenance::AnalysisResultFamilyMember> {
        self.family_member.as_ref()
    }

    /// The PVT declaration this task solves one point of, when it is one.
    pub(crate) const fn declared_point(&self) -> Option<&crate::point_family::DeclaredRunPoint> {
        self.declared_point.as_ref()
    }

    /// The transient state this task's small-signal card linearizes around
    /// (`ACTIMES=` or `CHECKPOINT=`): its time, and the transient dependency
    /// whose trajectory holds it, as the result's provenance records them.
    /// `None` when the card linearizes at the operating point.
    pub const fn transient_state(
        &self,
    ) -> Option<rspice_results::provenance::AnalysisResultTransientState> {
        self.transient_state
    }

    pub const fn source_basis_digest(&self) -> ContentDigest {
        self.source_basis_digest
    }

    /// Whether the task runs Verilog-A or Verilog designs. Their file writes
    /// are ordered across the run (an analysis appends to what an earlier one
    /// wrote, LRM 9.5.1.1), so two such tasks never solve at once.
    pub fn runs_hdl(&self) -> bool {
        !self.project_veriloga_runtimes.is_empty()
    }

    pub fn resolve_dependency_artifacts(
        self,
        artifacts: &HashMap<AnalysisInstanceId, ExecutionArtifactEnvelope>,
    ) -> Result<ResolvedTaskDispatch, ExecutionArtifactError> {
        let mut dependencies = ResolvedExecutionDependencies::resolve(
            self.snapshot_digest,
            self.dependency_bindings.clone(),
            artifacts,
        )?;
        dependencies.validate_for_spec(&self.task.spec, &self.task.spec_options)?;
        if !self.dependency_bindings.is_empty() {
            dependencies
                .bind_source_digest(self.executable_netlist_digest(), self.source_basis_digest);
        }
        Ok(ResolvedTaskDispatch {
            dispatch: self,
            dependencies,
        })
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub const fn config_digest(&self) -> ContentDigest {
        self.config_digest
    }

    pub fn touchstone_export_policy(&self) -> &TouchstoneExportPolicy {
        &self.touchstone_export
    }

    pub fn spec(&self) -> &rspice_simulation_contract::analysis_spec::AnalysisSpec {
        &self.task.spec
    }

    pub fn config(&self) -> Option<&rspice_simulation_contract::config::AnalysisConfig> {
        self.task.config.as_ref()
    }

    pub fn spec_options(&self) -> &crate::execution_options::SpecExecutionOptions {
        &self.task.spec_options
    }

    /// Receiving limits frozen into the authorized task, including checkpoint admission.
    pub const fn execution_limits(&self) -> rspice_core::ResourceLimits {
        self.execution_limits
    }

    pub fn saved_output_contracts(&self) -> &[PreparedSavedOutput] {
        &self.saved_output_contracts
    }

    /// The deck the task's engine reads, written out.
    pub fn executable_netlist(&self) -> std::borrow::Cow<'_, str> {
        self.executable_netlist.text()
    }

    /// [`Self::executable_netlist`] as the run holds it: what it changes of
    /// the text it shares with the run's other decks.
    pub fn deck(&self) -> &rspice_results::deck_text::DeckText {
        &self.executable_netlist
    }

    /// The content digest of [`Self::executable_netlist`], which the engine
    /// takes of the text it is given. It was read when the run was prepared
    /// for an operating point and for a task that reads another's result; for
    /// any other it reads the whole deck here.
    pub fn executable_netlist_digest(&self) -> ContentDigest {
        self.executable_netlist.text_digest()
    }

    /// The model sources [`Self::executable_netlist`]'s sealed-source
    /// comments name, in the order they appear, read when the run was
    /// prepared.
    pub fn sealed_model_sources(&self) -> &[String] {
        self.executable_netlist.model_sources()
    }
}

impl ResolvedTaskDispatch {
    /// Freeze the context needed to authenticate this task's completed result.
    pub fn artifact_producer(
        &self,
    ) -> Result<crate::execution_artifact::PreparedArtifactProducer, ExecutionArtifactError> {
        crate::execution_artifact::PreparedArtifactProducer::new(&self.dispatch, &self.dependencies)
    }

    /// The authenticated prerequisites resolved for this task.
    pub fn dependencies(&self) -> &ResolvedExecutionDependencies {
        &self.dependencies
    }

    /// This task's part in a transient's state hand-off: the transient whose
    /// state its card reads, and the state cards it captures states for.
    pub(crate) fn transient_state_role(&self) -> crate::engine_services::TransientStateRole {
        crate::engine_services::TransientStateRole::new(
            self.dispatch.snapshot_digest,
            self.dispatch.instance_id,
            self.dispatch.transient_state.map(|state| state.parent),
            self.dispatch.bound_state_readers.clone(),
        )
    }

    pub(crate) fn into_runner_parts(self) -> RunnerParts {
        RunnerParts {
            task: self.dispatch.task,
            executable_netlist: self.dispatch.executable_netlist.written(),
            project_veriloga_runtimes: self.dispatch.project_veriloga_runtimes,
            measurement_references: self.dispatch.measurement_references,
            data_files: self.dispatch.data_files,
            hdl_deck_directory: self.dispatch.hdl_deck_directory,
            dependencies: self.dependencies,
            environment: self.dispatch.execution_environment,
            execution_limits: self.dispatch.execution_limits,
        }
    }

    /// What reads this task's reported locations back to the files that
    /// wrote them.
    pub fn source_locator(&self) -> super::TaskSourceLocator {
        super::TaskSourceLocator(self.dispatch.source_lines.clone())
    }
}

/// What a resolved task hands the runner.
pub(crate) struct RunnerParts {
    pub(crate) task: QueuedAnalysis,
    pub(crate) executable_netlist: Arc<str>,
    pub(crate) project_veriloga_runtimes: crate::veriloga::PreparedVerilogARuntimeSet,
    pub(crate) measurement_references: crate::measurement_references::PreparedMeasurementReferences,
    pub(crate) data_files: crate::data_files::PreparedDataFiles,
    /// The directory the task's relative HDL file paths resolve against.
    pub(crate) hdl_deck_directory: Option<std::path::PathBuf>,
    pub(crate) dependencies: ResolvedExecutionDependencies,
    pub(crate) environment: Option<crate::runner::AnalysisExecutionEnvironment>,
    pub(crate) execution_limits: rspice_core::ResourceLimits,
}

/// Constructor input kept separate so the snapshot's authoritative fields
/// remain private after construction.
pub(crate) struct SnapshotParts {
    pub(crate) task_source_policy: TaskSourcePolicy,
    pub(crate) execution_limits: rspice_core::ResourceLimits,
    pub(crate) intent: SimulationRunIntent,
    pub(crate) simulation_plan_id: Option<SimulationPlanId>,
    pub(crate) project_revision: u64,
    pub(crate) topology_revision: u64,
    pub(crate) source_digest: ContentDigest,
    pub(crate) reference_temperature_celsius: f64,
    /// Global Studio Run Set. Manual decks retain their authored `.step`,
    /// `.temp`, and corner directives and therefore leave this absent.
    pub(crate) run_set: Option<PreparedRunSet>,
    pub(crate) tasks: Vec<PreparedTask>,
    /// What the points whose values move a field of an analysis make of
    /// `tasks`.
    pub(crate) point_settings: PointSettings,
    pub(crate) executable_netlist: String,
    pub(crate) save_policy: SavePolicy,
    pub(crate) model_identities: Vec<ModelSourceIdentity>,
    pub(crate) project_model_sources: Vec<PreparedModelSourceIdentity>,
    pub(crate) specifications: Vec<PreparedSpecification>,
    pub(crate) specification_policy: PreparedSpecificationPolicy,
    pub(crate) project_veriloga_runtimes: crate::veriloga::PreparedVerilogARuntimeSet,
    /// What a deck materialized for a process corner installs in place of the
    /// reference sections' model-library Verilog-A.
    pub(crate) corner_veriloga_runtimes: CornerVerilogARuntimes,
    pub(crate) measurement_references: crate::measurement_references::PreparedMeasurementReferences,
    /// The data files the run's code models read, captured from its deck.
    pub(crate) data_files: crate::data_files::PreparedDataFiles,
    /// The directory a relative HDL file path resolves against: the run
    /// source's own, as `rspice run` resolves one beside its deck. `None` for
    /// a source not saved to a file, whose paths resolve against the working
    /// directory, as its Touchstone export does.
    pub(crate) hdl_deck_directory: Option<std::path::PathBuf>,
    pub(crate) target: ExecutionTargetCapabilities,
    pub(crate) receipt: RunSourceReceipt,
    pub(crate) advisories: Vec<String>,
    pub(crate) manual_source: Option<String>,
    pub(crate) cross_probe: Option<CrossProbeSnapshot>,
    pub(crate) touchstone_export: TouchstoneExportPolicy,
    pub(crate) sealed_source_dependencies: Vec<rspice_core::netlist::ResolvedIncludeDependency>,
    /// The hierarchy configuration the deck was elaborated under; absent for
    /// a manual deck, which elaborates none.
    pub(crate) configuration: Option<rspice_results::run_receipt::RunConfiguration>,
}

/// Whether analysis-owned cards are already present in an authored deck or
/// must be materialized from the prepared graph. Source origin and card
/// ownership are independent: a headless study owns cards over a literal deck.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskSourcePolicy {
    AuthoredDeck,
    /// Application generation already emitted ordinary analysis cards.
    PreparedObservations,
    /// A circuit-only source needs each task's lowered analysis cards too.
    PreparedAnalyses,
}

/// The corner contract the points of a run set share: the model cards of
/// every choice of sections, which are most of a process kit's netlist, held
/// and digested once.
#[derive(Debug)]
struct CornerContract {
    config: crate::sweeps::CornerRunConfig,
    digest: ContentDigest,
}

impl CornerContract {
    fn new(config: crate::sweeps::CornerRunConfig) -> Self {
        Self {
            digest: corner_contract_digest(&config),
            config,
        }
    }
}

/// Validated inputs needed to turn the Studio's global Run Set into exact
/// point-specific tasks. The authored state preserves disabled axes and
/// filtered point identities; the runner configuration supplies sealed model
/// bindings and nominal-voltage behavior.
#[derive(Debug, Clone)]
pub(crate) struct PreparedRunSet {
    state: RunSetState,
    corner_contract: Arc<CornerContract>,
    /// What the axes may name: an axis naming a variable the test no longer
    /// holds is refused before anything runs.
    targets: RunSetTargets,
    /// The machine the run set is prepared on, which bounds how large it may
    /// be; `None` where the host cannot say, and the engine's fixed count of
    /// runs bounds it.
    room: Option<RunSetRoom>,
    /// What the test uses of each thing the rows vary, which decides the
    /// nominal point.
    own: rspice_simulation_contract::run_set::OwnValues,
}

/// The rows of a run set that set values in the decks of its points, each by
/// its identity.
#[derive(Debug, Clone, Default)]
struct ValueRows(Vec<String>);

impl ValueRows {
    fn of(state: &RunSetState) -> Self {
        let rows = state.dimensions.iter().filter(|dimension| {
            dimension.enabled
                && matches!(
                    dimension.kind(),
                    RunSetDimensionKind::Parameter
                        | RunSetDimensionKind::Source
                        | RunSetDimensionKind::InstanceParameter
                )
        });
        Self(rows.map(|row| row.id.clone()).collect())
    }

    /// What is said of a deck that `error` refuses with `point`'s values in
    /// it, `n = 1 cannot run: the value of R2 divides by zero.`, and the row
    /// it is about: the only one that sets a value, or none where several do.
    /// The values the rows set come first and alone: the temperature and the
    /// sections are the point's too, and the run's own deck takes those.
    fn refusal(
        &self,
        point: &rspice_results::provenance::AnalysisResultPvtPoint,
        error: &dyn std::fmt::Display,
    ) -> (String, Option<String>) {
        let set = point
            .swept_values()
            .iter()
            .map(|swept| format!("{} = {}", swept.name, swept.value))
            .collect::<Vec<_>>();
        let values = if set.is_empty() {
            point.words()
        } else {
            set.join(", ")
        };
        let row = match self.0.as_slice() {
            [row] => Some(row.clone()),
            _ => None,
        };
        (cannot_run(&values, &error.to_string()), row)
    }
}

/// That a point of `values` cannot run, for `reason`, which goes on with the
/// sentence the values open.
fn cannot_run(values: &str, reason: &str) -> String {
    match reason.strip_prefix("The ") {
        Some(rest) => format!("{values} cannot run: the {rest}"),
        None => format!("{values} cannot run: {reason}"),
    }
}

impl PreparedRunSet {
    /// The refusal of a run whose deck stops reading, for `error`, once
    /// `point` sets its values in it: about the row that sets one, where it
    /// is the only one, and naming the point's values where several do.
    fn refuses_a_value(
        &self,
        point: &rspice_results::provenance::AnalysisResultPvtPoint,
        error: &dyn std::fmt::Display,
    ) -> PreparationError {
        let (message, dimension_id) = ValueRows::of(&self.state).refusal(point, error);
        PreparationError::new(PreparationStage::Netlist, message)
            .about(crate::preparation::PreparationSubject::RunSet { dimension_id })
    }

    pub(crate) fn new(
        state: RunSetState,
        corner_contract: crate::sweeps::CornerRunConfig,
        targets: RunSetTargets,
    ) -> Self {
        Self {
            state,
            corner_contract: Arc::new(CornerContract::new(corner_contract)),
            targets,
            room: None,
            own: rspice_simulation_contract::run_set::OwnValues::default(),
        }
    }

    /// This run set, of a test that uses `own` of what its rows vary. Without
    /// it no row lists the test's own value, and each is nominal at its first.
    #[must_use]
    pub(crate) fn of_test(mut self, own: rspice_simulation_contract::run_set::OwnValues) -> Self {
        self.own = own;
        self
    }

    /// The run set's one nominal point.
    fn nominal_point(&self) -> rspice_simulation_contract::run_set::NominalPoint {
        self.state.nominal_point(&self.own)
    }

    /// This run set, prepared on a machine with `room`.
    #[must_use]
    pub(crate) fn in_room(mut self, room: Option<RunSetRoom>) -> Self {
        self.room = room;
        self.targets.machine = room.map_or_else(
            rspice_simulation_contract::run_set::RunSetMachine::unknown,
            RunSetRoom::machine,
        );
        self
    }

    /// The machine the run set is prepared on, where the host can say.
    pub(crate) fn room(&self) -> Option<RunSetRoom> {
        self.room
    }
}

/// Complete immutable execution tuple produced by preflight.
///
/// No field is public and no mutator exists. Dispatch accessors expose only
/// clones or consuming ancillary data, never a way to alter canonical state.
#[derive(Clone)]
pub struct PreparedRunSnapshot {
    execution_limits: rspice_core::ResourceLimits,
    digest: ContentDigest,
    intent: SimulationRunIntent,
    simulation_plan_id: Option<SimulationPlanId>,
    project_revision: u64,
    topology_revision: u64,
    source_digest: ContentDigest,
    pvt_points: Vec<PreparedPvtPoint>,
    tasks: Vec<PreparedTask>,
    executable_netlist: TaskDeck,
    /// The rows that set values in the points' decks, which a refusal of one
    /// of those decks is about. Not sealed: the points hold their values.
    value_rows: ValueRows,
    save_policy: SavePolicy,
    model_identities: Vec<ModelSourceIdentity>,
    project_model_sources: Vec<PreparedModelSourceIdentity>,
    specifications: Vec<PreparedSpecification>,
    specification_policy: PreparedSpecificationPolicy,
    project_veriloga_runtimes: crate::veriloga::PreparedVerilogARuntimeSet,
    measurement_references: crate::measurement_references::PreparedMeasurementReferences,
    data_files: crate::data_files::PreparedDataFiles,
    hdl_deck_directory: Option<std::path::PathBuf>,
    target: ExecutionTargetCapabilities,
    receipt: RunSourceReceipt,
    advisories: Vec<String>,
    manual_source: Option<String>,
    /// The outputs a manual deck names, which its run plots.
    deck_outputs: super::DeckOutputs,
    cross_probe: Option<CrossProbeSnapshot>,
    /// The occurrence map its receipts seal, converted and checked once.
    hierarchy_map: SealedHierarchyMap,
    touchstone_export: TouchstoneExportPolicy,
    sealed_source_dependencies: Vec<rspice_core::netlist::ResolvedIncludeDependency>,
    configuration: Option<rspice_results::run_receipt::RunConfiguration>,
    /// The file and line that wrote each line of `executable_netlist`, when
    /// it expanded included files; what every task's reported location is
    /// read back through.
    source_lines: Option<Arc<rspice_core::netlist::ExpandedLineMap>>,
    /// What the run needs beyond the memory free, when its flattened deck
    /// needs more than is free and fits what is installed. Not sealed: it
    /// says what the machine had as the run was prepared, not what runs.
    memory_warning: Option<super::run_memory::MemoryWarning>,
    /// What one task of the run needs of the machine's memory at its peak,
    /// read off the flattened deck: how many of its tasks the free memory
    /// lets run at once. Not sealed: it is read from what is sealed.
    task_memory_bytes: u64,
    /// What the run sets the engine to, once its preparation has read it.
    /// Not sealed: it is read from what is sealed.
    facts: Option<rspice_results::run_facts::RunFacts>,
    /// The setup its run keeps, once the test it was prepared from is
    /// written out. Not sealed: what it ran is sealed; this is the test that
    /// said so.
    setup: Option<rspice_results::run_setup::RunSetup>,
}

impl std::fmt::Debug for PreparedRunSnapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedRunSnapshot")
            .field("digest", &self.digest)
            .field("intent", &self.intent)
            .field("simulation_plan_id", &self.simulation_plan_id)
            .field("project_revision", &self.project_revision)
            .field("topology_revision", &self.topology_revision)
            .field("source_digest", &self.source_digest)
            .field("tasks", &self.tasks.len())
            .field("executable_netlist_bytes", &self.executable_netlist.len())
            .field(
                "sealed_source_dependencies",
                &self.sealed_source_dependencies.len(),
            )
            .finish_non_exhaustive()
    }
}

/// How far preparing a run has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PreparationProgress {
    /// Points whose deck is ready.
    pub prepared: usize,
    /// The run's points: one per distinct PVT point its tasks are expanded
    /// to, and none for a run that is not expanded to any.
    pub total: usize,
}

impl PreparedRunSnapshot {
    /// Immutable host resource policy authenticated by this snapshot.
    pub const fn execution_limits(&self) -> rspice_core::ResourceLimits {
        self.execution_limits
    }

    /// Whether a transient is among the run's tasks: it writes its rows to
    /// the results folder as it solves.
    pub fn has_transient(&self) -> bool {
        self.tasks
            .iter()
            .any(|task| matches!(task.task.spec, AnalysisSpec::Transient { .. }))
    }

    /// The models of the project the prepared circuit uses.
    pub fn project_model_sources(&self) -> &[PreparedModelSourceIdentity] {
        &self.project_model_sources
    }

    pub const fn simulation_plan_id(&self) -> Option<SimulationPlanId> {
        self.simulation_plan_id
    }

    /// The save and retention policy this snapshot authenticates.
    pub const fn save_policy(&self) -> SavePolicy {
        self.save_policy
    }

    #[cfg(test)]
    pub(crate) fn new(parts: SnapshotParts) -> Result<Self, PreparationError> {
        Self::new_with_preparation_policy(
            parts,
            rspice_core::ResourceLimits::default(),
            &rspice_core::NoAbort,
            &|_| {},
        )
    }

    /// This snapshot of a manual deck, with the outputs the deck names.
    #[must_use]
    pub(crate) fn with_deck_outputs(mut self, outputs: super::DeckOutputs) -> Self {
        self.deck_outputs = outputs;
        self
    }

    /// This snapshot with the line map of the include expansion its deck was
    /// derived from, `expanded`: the part that still describes the deck.
    #[must_use]
    pub(crate) fn with_source_lines(
        mut self,
        expanded: &str,
        lines: Option<Arc<rspice_core::netlist::ExpandedLineMap>>,
    ) -> Self {
        self.source_lines = lines.and_then(|lines| {
            super::source_lines::aligned_line_map(
                &lines,
                expanded,
                self.executable_netlist.shared(),
            )
        });
        self
    }

    /// Policy for validating materialized sources, including cards introduced
    /// by task preparation. This does not change the solver execution policy.
    ///
    /// `progress` is told how many of the run's points have their deck ready.
    pub(crate) fn new_with_preparation_policy(
        parts: SnapshotParts,
        limits: rspice_core::ResourceLimits,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
        progress: &dyn Fn(PreparationProgress),
    ) -> Result<Self, PreparationError> {
        Self::prepare(parts, limits, None, abort, progress)
    }

    /// A snapshot of `parts`, whose executable deck its preparation has
    /// already parsed and flattened as `hierarchy`: the snapshot validates
    /// under the limits the deck was flattened under and reads that
    /// flattening instead of making its own.
    pub(crate) fn new_with_hierarchy(
        parts: SnapshotParts,
        hierarchy: crate::netlist_preparation::ExecutableHierarchy,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
        progress: &dyn Fn(PreparationProgress),
    ) -> Result<Self, PreparationError> {
        let limits = hierarchy.limits();
        Self::prepare(parts, limits, Some(hierarchy), abort, progress)
    }

    fn prepare(
        mut parts: SnapshotParts,
        limits: rspice_core::ResourceLimits,
        hierarchy: Option<crate::netlist_preparation::ExecutableHierarchy>,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
        progress: &dyn Fn(PreparationProgress),
    ) -> Result<Self, PreparationError> {
        PreparationError::check_abort(abort)?;
        for task in parts.tasks.iter().chain(parts.point_settings.tasks()) {
            if let Some(reason) =
                super::execution_resource_policy_blocker(&task.task.spec, parts.execution_limits)
            {
                return Err(PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    format!("Analysis {}: {reason}", task.instance_id),
                ));
            }
        }
        ObjectRevision::new(parts.project_revision).map_err(|_| {
            PreparationError::new(
                PreparationStage::Authorization,
                "The project's saved history is damaged; save the project and press Run again",
            )
        })?;
        match (parts.intent, parts.simulation_plan_id, parts.receipt) {
            (SimulationRunIntent::SimulateRunSet, Some(_), RunSourceReceipt::SchematicDrc(_))
            | (SimulationRunIntent::ManualDeck, None, RunSourceReceipt::ManualSourceCheck(_)) => {}
            _ => {
                return Err(PreparationError::new(
                    PreparationStage::Authorization,
                    "The run does not match what was checked; press Run again",
                ));
            }
        }
        if parts.tasks.is_empty() {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                "Prepared task graph must contain at least one analysis",
            ));
        }
        if parts.intent == SimulationRunIntent::ManualDeck && !parts.specifications.is_empty() {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                "A netlist run cannot be judged against a test's specifications",
            ));
        }
        let mut specification_names = HashSet::with_capacity(parts.specifications.len());
        for specification in &parts.specifications {
            PreparationError::check_abort(abort)?;
            specification.entry().validate().map_err(|error| {
                PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    format!("Prepared specification is invalid: {error}"),
                )
            })?;
            if !specification_names.insert(specification.entry().measurement.to_ascii_lowercase()) {
                return Err(PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    format!(
                        "Prepared specification measurement '{}' is duplicated",
                        specification.entry().measurement
                    ),
                ));
            }
        }
        if parts.executable_netlist.trim().is_empty() {
            return Err(PreparationError::new(
                PreparationStage::Netlist,
                "Prepared executable netlist is empty",
            ));
        }
        let source_revision = parts.tasks[0].source_revision;
        if parts
            .tasks
            .iter()
            .any(|task| task.source_revision != source_revision)
        {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                "The design changed while the run was being prepared; press Run again",
            ));
        }
        // Every deck of the run is this one, or this one with a few changes.
        let run_deck = TaskDeck::whole(parts.executable_netlist.as_str());
        for (index, task) in parts.tasks.iter().enumerate() {
            PreparationError::check_abort(abort)?;
            validate_prepared_task_integrity(task, index, parts.source_digest, &run_deck)?;
        }

        // Resolve the run-level PVT set before authenticating the task graph.
        // An OP configured for the PVT/run-set axis is one solve per exact
        // point, not one nominal solve accompanied by descriptive metadata.
        // Expansion also rewires downstream ordering edges to the final OP
        // point so dispatch cannot observe a partially completed sequence.
        let pvt_points = derive_pvt_points(
            &parts.tasks,
            parts.reference_temperature_celsius,
            parts.run_set.as_ref(),
        )?;
        let global_run_set_has_axes = parts
            .run_set
            .as_ref()
            .is_some_and(|run_set| run_set.state.spans_points());
        if global_run_set_has_axes {
            progress(PreparationProgress {
                prepared: 0,
                total: pvt_points.len(),
            });
        }
        let point_decks = PointDecks::of(
            &run_deck,
            &pvt_points,
            &parts.corner_veriloga_runtimes,
            &|deck| point_decks::read(deck, limits, abort),
            super::run_memory::decks_at_once(0, run_deck.shared(), limits),
            abort,
        )?;
        let mut tasks_warning = None;
        parts.tasks = if global_run_set_has_axes {
            // Resolved before anything is minted, and from the run set's own
            // resolver rather than from a second reading of it here, so the
            // points an analysis is dispatched at are the points the Run Set
            // page priced it at.
            let participation = participation::resolve_run_set_participation(
                &parts.tasks,
                &pvt_points,
                parts.run_set.as_ref(),
            )?;
            // What the tasks hold in memory until they run, weighed before
            // any of them is made.
            let room = parts.run_set.as_ref().and_then(PreparedRunSet::room);
            if let Some(room) = room {
                let (tasks, bytes) =
                    participation::held_by_tasks(&parts.tasks, &point_decks, &participation)?;
                tasks_warning = room.check_memory(tasks, bytes)?;
            }
            expand_global_run_set_tasks(
                parts.tasks,
                &parts.point_settings,
                &pvt_points,
                &point_decks,
                &participation,
                room.is_some(),
                &run_deck,
                abort,
            )?
        } else {
            // A Run Set object exists even when all of its axes are disabled.
            // That reference-only state must not hide a deck's own temperature
            // step; the declaration-aware path expands those exact points and
            // keeps its family assembly task.
            expand_pvt_point_tasks(
                parts.tasks,
                &pvt_points,
                &point_decks,
                &run_deck,
                parts.reference_temperature_celsius,
            )?
        };
        drop(point_decks);

        // A per-analysis solver override reaches the engine exactly the way the
        // plan's own policy does: as an `.OPTIONS` card in the deck. Splicing
        // it here, after per-point expansion has chosen each task's deck, is
        // what lets a PVT point keep its process binding and still resolve
        // under the analysis's own bounds. The parser takes the last card per
        // key, so the analysis wins over the plan without either block having
        // to know the other exists.
        for task in &mut parts.tasks {
            PreparationError::check_abort(abort)?;
            task.source_basis_digest = Some(task.deck(&run_deck).digest());
            let Some(block) = task
                .task
                .numeric_override
                .as_ref()
                .map(AnalysisNumericOverride::to_spice_options)
                .filter(|block| !block.is_empty())
            else {
                continue;
            };
            task.deck_mut(&run_deck).before_end(&block);
        }

        // Generated AC tables and bound FFT cards are scoped to their owners.
        // Manual decks already hold their own cards and are preserved here.
        if parts.task_source_policy != TaskSourcePolicy::AuthoredDeck {
            for task in &mut parts.tasks {
                PreparationError::check_abort(abort)?;
                if parts.task_source_policy == TaskSourcePolicy::PreparedAnalyses
                    && !matches!(task.task.spec, AnalysisSpec::Fft { .. })
                    && task.authored_ac_data_cards().is_none()
                {
                    let card = task.task.analysis_line.clone();
                    task.deck_mut(&run_deck).before_end(&card);
                }
                if let Some(cards) = task.authored_ac_data_cards()
                    && !task.deck(&run_deck).holds(cards)
                {
                    let cards = cards.to_owned();
                    task.deck_mut(&run_deck).before_end(&cards);
                }
                // A card around a transient state reads the deck's first
                // .TRAN card and is the deck's one state card. The run's deck
                // holds no state card, so its transient's card and its own go
                // ahead of every card there.
                if parts.task_source_policy == TaskSourcePolicy::PreparedObservations
                    && task.transient_state.is_some()
                {
                    let cards = task.task.analysis_line.clone();
                    task.deck_mut(&run_deck).after_title(&cards);
                }
            }
            bound_cards::splice_bound_observation_cards(&mut parts.tasks, &run_deck);
            bound_cards::validate_bound_observation_cards(&parts.tasks)?;
        }

        // Each task installs the Verilog-A its own deck names. A deck
        // materialized for a process corner names that corner's model-library
        // runtimes in place of the reference sections'; a deck that names what
        // the run's deck names installs the run's set. The points of one
        // choice of sections share the text that names them.
        let mut corner_runtimes: Vec<(TaskDeck, crate::veriloga::PreparedVerilogARuntimeSet)> =
            Vec::new();
        for task in &mut parts.tasks {
            PreparationError::check_abort(abort)?;
            let Some(deck) = &task.executable_netlist_override else {
                continue;
            };
            if deck.shares_text_with(&run_deck) || deck.veriloga() == run_deck.veriloga() {
                continue;
            }
            let known = corner_runtimes
                .iter()
                .find(|(known, _)| deck.shares_text_with(known));
            let runtimes = match known {
                Some((_, runtimes)) => runtimes.clone(),
                None => {
                    let runtimes = crate::veriloga::PreparedVerilogARuntimeSet::named_by(
                        std::iter::once(&parts.project_veriloga_runtimes)
                            .chain(parts.corner_veriloga_runtimes.sets()),
                        deck.shared(),
                    )
                    .map_err(|error| {
                        PreparationError::new(
                            PreparationStage::ModelBindings,
                            format!("{}: {error}", task.label),
                        )
                    })?;
                    corner_runtimes.push((deck.clone(), runtimes.clone()));
                    runtimes
                }
            };
            task.veriloga_runtimes = Some(runtimes);
        }

        if parts.task_source_policy == TaskSourcePolicy::PreparedAnalyses {
            for task in &parts.tasks {
                PreparationError::check_abort(abort)?;
                let deck = task.deck(&run_deck).text();
                PreparationError::check_limit(
                    rspice_core::ResourceKind::ExpandedSourceBytes,
                    deck.len(),
                    limits.max_expanded_source_bytes,
                )?;
                crate::netlist_preparation::reject_deferred_external_sources_with_project_runtimes(
                    &deck,
                    task.veriloga_runtimes
                        .as_ref()
                        .unwrap_or(&parts.project_veriloga_runtimes),
                    &parts.measurement_references,
                    limits,
                )?;
                crate::netlist_preparation::validated_executable_hierarchy_with_limits_and_abort(
                    &deck, limits, abort,
                )?;
            }
        }

        // Population routing reparses an already expanded deck, as dispatch does.
        let mut execution_limits = parts.execution_limits;
        execution_limits.max_netlist_bytes = execution_limits.max_expanded_source_bytes;

        // Every deck a task solves names only data files the run sealed, and
        // the checks below that build a deck hold them while they build, so a
        // run that builds nothing here holds no path another running
        // simulation holds with other bytes.
        parts
            .data_files
            .validate(limits)
            .map_err(|error| PreparationError::new(PreparationStage::SourceChecks, error))?;
        {
            let mut covered = HashSet::new();
            let decks = std::iter::once(&run_deck)
                .chain(
                    parts
                        .tasks
                        .iter()
                        .filter_map(|task| task.executable_netlist_override.as_ref()),
                )
                .filter(|deck| covered.insert(deck.key()))
                .collect();
            each_deck::each_deck(
                decks,
                super::run_memory::decks_at_once(0, run_deck.shared(), limits),
                abort,
                |deck: &TaskDeck| {
                    PreparationError::check_abort(abort)?;
                    parts.data_files.cover(&deck.text(), limits, abort)
                },
                |_| {},
            )?;
        }

        transient_checkpoint::route_resumes(&mut parts, &run_deck, execution_limits, abort)?;

        let mut positions = HashMap::with_capacity(parts.tasks.len());
        for (index, task) in parts.tasks.iter().enumerate() {
            if positions.insert(task.instance_id, index).is_some() {
                return Err(PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    "An analysis appears twice in the run; press Run again",
                ));
            }
            validate_prepared_task_integrity(task, index, parts.source_digest, &run_deck)?;
        }

        for task in &parts.tasks {
            let mut dependencies = HashSet::with_capacity(task.dependencies.len());
            for dependency in &task.dependencies {
                if !dependencies.insert(*dependency) {
                    return Err(PreparationError::new(
                        PreparationStage::AnalysisPlan,
                        format!(
                            "Prepared analysis {} contains duplicate dependency {}",
                            task.instance_id, dependency
                        ),
                    ));
                }
                if *dependency == task.instance_id {
                    return Err(PreparationError::new(
                        PreparationStage::AnalysisPlan,
                        "An analysis uses itself; choose what it uses again",
                    ));
                }
                if !positions.contains_key(dependency) {
                    return Err(PreparationError::new(
                        PreparationStage::AnalysisPlan,
                        format!(
                            "Prepared analysis {} references missing dependency {}",
                            task.instance_id, dependency
                        ),
                    ));
                }
            }
        }

        if let Some(cycle) = dependency_cycle(&parts.tasks, &positions) {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                format!("Prepared task graph contains a dependency cycle involving {cycle:?}"),
            ));
        }
        for (index, task) in parts.tasks.iter().enumerate() {
            for dependency in &task.dependencies {
                if positions[dependency] >= index {
                    return Err(PreparationError::new(
                        PreparationStage::AnalysisPlan,
                        format!(
                            "Prepared analysis {} dependency {} must appear earlier in the frozen task order",
                            task.instance_id, dependency
                        ),
                    ));
                }
            }

            let expected_artifact_kinds = crate::prepared_dependency::required_artifact_kinds(
                &task.task.spec,
                &task.task.spec_options,
            );
            let expected_binding_count = usize::from(!expected_artifact_kinds.is_empty());
            let unbound_and_optional = task.dependency_bindings.is_empty()
                && crate::prepared_dependency::artifact_is_optional(
                    &task.task.spec,
                    &task.task.spec_options,
                );
            if task.dependency_bindings.len() != expected_binding_count && !unbound_and_optional {
                return Err(PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    format!(
                        "Prepared {} task {} requires {expected_binding_count} typed artifact binding(s), received {}",
                        task.task.spec.run_type().display_name(),
                        task.instance_id,
                        task.dependency_bindings.len()
                    ),
                ));
            }
            let mut bound_producers = HashSet::with_capacity(task.dependency_bindings.len());
            for binding in &task.dependency_bindings {
                let producer_id = binding.producer_instance_id();
                if !bound_producers.insert(producer_id) {
                    return Err(PreparationError::new(
                        PreparationStage::AnalysisPlan,
                        format!(
                            "Prepared analysis {} repeats typed artifact producer {}",
                            task.instance_id, producer_id
                        ),
                    ));
                }
                if !task.dependencies.contains(&producer_id) {
                    return Err(PreparationError::new(
                        PreparationStage::AnalysisPlan,
                        format!(
                            "Prepared analysis {} artifact producer {} is not an authenticated dependency edge",
                            task.instance_id, producer_id
                        ),
                    ));
                }
                let producer = &parts.tasks[positions[&producer_id]];
                let producer_kind_matches = match binding.kind() {
                    ExecutionArtifactKind::TransientTrajectory => {
                        matches!(producer.task.spec, AnalysisSpec::Transient { .. })
                    }
                    ExecutionArtifactKind::PeriodicState => {
                        matches!(producer.task.spec, AnalysisSpec::Pss { .. })
                    }
                    ExecutionArtifactKind::QpssState => matches!(
                        producer.task.spec,
                        AnalysisSpec::Qpss {
                            autonomous: false,
                            ..
                        }
                    ),
                    ExecutionArtifactKind::HbState => {
                        matches!(producer.task.spec, AnalysisSpec::HarmonicBalance { .. })
                    }
                    ExecutionArtifactKind::DcOperatingPointSeed => matches!(
                        producer.task.spec,
                        AnalysisSpec::LegacyDcOp | AnalysisSpec::DcOp { .. }
                    ),
                    ExecutionArtifactKind::TransientCheckpoint => {
                        matches!(producer.task.spec, AnalysisSpec::Transient { .. })
                    }
                };
                if !expected_artifact_kinds.contains(&binding.kind())
                    || !producer_kind_matches
                    || binding.producer_source_revision() != producer.source_revision
                    || binding.producer_config_digest() != producer.config_digest
                {
                    return Err(PreparationError::new(
                        PreparationStage::AnalysisPlan,
                        format!(
                            "Prepared analysis {} has a mismatched typed artifact binding for producer {}",
                            task.instance_id, producer_id
                        ),
                    ));
                }
                validate_prepared_dependency_contract_with_options(
                    &task.task.spec,
                    &task.task.spec_options,
                    &producer.task.spec,
                )
                .map_err(|error| {
                        PreparationError::new(
                            PreparationStage::AnalysisPlan,
                            format!(
                                "Prepared analysis {} dependency contract with producer {} is invalid: {error}",
                                task.instance_id, producer_id
                            ),
                        )
                    })?;
                if binding.kind() == ExecutionArtifactKind::TransientCheckpoint {
                    transient_checkpoint::validate_resume_producer(task, producer)?;
                }
            }
        }

        // Model identities describe a set. Sort by canonical label/digest so
        // discovery or map insertion order cannot perturb snapshot identity;
        // executable model precedence remains bound by the netlist bytes.
        parts
            .project_veriloga_runtimes
            .validate()
            .map_err(|error| {
                PreparationError::new(
                    PreparationStage::ModelBindings,
                    format!("Sealed Verilog-A runtime set is invalid: {error}"),
                )
            })?;
        PreparationError::check_abort(abort)?;
        // The larger need of the two is the one the reader is told.
        let memory_warning = hierarchy
            .as_ref()
            .and_then(crate::netlist_preparation::ExecutableHierarchy::memory_warning)
            .into_iter()
            .chain(tasks_warning)
            .max_by_key(|warning| warning.needed_bytes);
        let task_devices = hierarchy
            .as_ref()
            .map(crate::netlist_preparation::ExecutableHierarchy::devices);
        let (parsed_netlist, flattened) = match hierarchy {
            Some(hierarchy) => {
                let (parsed, flattened) = hierarchy.into_parts();
                (parsed, Some(flattened))
            }
            None => (
                crate::netlist_preparation::parse_executable(
                    &parts.executable_netlist,
                    limits,
                    abort,
                )
                .map_err(|error| {
                    PreparationError::from_parse(
                        PreparationStage::Netlist,
                        "Prepared executable netlist is invalid",
                        error,
                    )
                })?,
                None,
            ),
        };
        let task_memory_bytes = super::run_memory::task_peak_bytes(
            task_devices.unwrap_or(parsed_netlist.elements.len()),
        );
        saved_outputs::bind_decks(
            &mut parts.tasks,
            (&run_deck, &parsed_netlist),
            parts.run_set.as_ref(),
            limits,
            task_memory_bytes,
            abort,
            progress,
        )
        .map_err(|error| match error.subject() {
            Some(_) => error,
            None => error.about(crate::preparation::PreparationSubject::Outputs),
        })?;
        let model_bin_config = rspice_core::SimulationConfig {
            resource_limits: limits,
            temperature: rspice_core::constants::celsius_to_kelvin(
                parts.reference_temperature_celsius,
            ),
            ..Default::default()
        };
        let model_bins = rspice_core::Engine::new(model_bin_config);
        match flattened {
            Some(flattened) => {
                model_bins.validate_flattened_model_bin_contracts(&parsed_netlist, flattened)
            }
            None => model_bins.validate_model_bin_contracts(&parsed_netlist),
        }
        .map_err(|error| {
            PreparationError::new(
                PreparationStage::ModelBindings,
                format!("Prepared model-bin resolution is invalid: {error}"),
            )
        })?;
        let expected_veriloga_bindings = parts
            .project_veriloga_runtimes
            .sources()
            .map(|runtime| {
                (
                    runtime.source_key().to_owned(),
                    runtime.netlist_alias().to_ascii_uppercase(),
                )
            })
            .collect::<HashSet<_>>();
        let mut observed_veriloga_bindings = HashSet::new();
        for include in &parsed_netlist.veriloga_includes {
            // A module RSpice wrote for a PSpice device is compiled from
            // memory; it is no sealed runtime.
            if include.generated_source.is_some() {
                continue;
            }
            if include.selected_module.is_some() {
                return Err(PreparationError::new(
                    PreparationStage::ModelBindings,
                    "Prepared Verilog-A runtimes already fix their modules; module overrides are not permitted",
                ));
            }
            let Some(source_key) = include.file_path.to_str() else {
                return Err(PreparationError::new(
                    PreparationStage::ModelBindings,
                    "A Verilog-A file's path is not valid text; rename the file or its folder",
                ));
            };
            let Some(alias) = include.model_name.as_deref() else {
                return Err(PreparationError::new(
                    PreparationStage::ModelBindings,
                    format!(
                        "Prepared Verilog-A source '{source_key}' must declare its sealed import alias"
                    ),
                ));
            };
            if !observed_veriloga_bindings
                .insert((source_key.to_owned(), alias.to_ascii_uppercase()))
            {
                return Err(PreparationError::new(
                    PreparationStage::ModelBindings,
                    format!(
                        "Prepared Verilog-A binding '{source_key}' with alias '{alias}' is duplicated"
                    ),
                ));
            }
        }
        if observed_veriloga_bindings != expected_veriloga_bindings {
            return Err(PreparationError::new(
                PreparationStage::ModelBindings,
                "Every executable Verilog-A directive must match exactly one sealed runtime or connection library",
            ));
        }
        for runtime in parts.project_veriloga_runtimes.sources() {
            let directive = crate::netlist_preparation::project_veriloga_directive(
                runtime.source_key(),
                runtime.netlist_alias(),
            );
            let directive_count = parts
                .executable_netlist
                .lines()
                .filter(|line| line.trim().eq_ignore_ascii_case(&directive))
                .count();
            if directive_count != 1 {
                return Err(PreparationError::new(
                    PreparationStage::ModelBindings,
                    format!(
                        "Prepared sealed Verilog-A runtime '{}' must be referenced exactly once by the executable netlist (found {directive_count})",
                        runtime.netlist_alias()
                    ),
                ));
            }
            parts.model_identities.push(ModelSourceIdentity::new(
                runtime.provenance_label(),
                runtime.artifact_digest(),
            ));
        }
        for runtime in parts
            .tasks
            .iter()
            .filter_map(|task| task.veriloga_runtimes.as_ref())
            .flat_map(crate::veriloga::PreparedVerilogARuntimeSet::sources)
        {
            parts.model_identities.push(ModelSourceIdentity::new(
                runtime.provenance_label(),
                runtime.artifact_digest(),
            ));
        }
        parts.project_model_sources.sort_by(|left, right| {
            left.source_id()
                .as_uuid()
                .cmp(&right.source_id().as_uuid())
                .then_with(|| {
                    left.model_name()
                        .to_ascii_lowercase()
                        .cmp(&right.model_name().to_ascii_lowercase())
                })
                .then_with(|| left.revision().cmp(&right.revision()))
                .then_with(|| left.content_digest().cmp(&right.content_digest()))
        });
        parts.project_model_sources.dedup();
        for model in &parts.project_model_sources {
            parts.model_identities.push(ModelSourceIdentity::new(
                format!(
                    "project-model:{}:{}:{}",
                    model.source_id(),
                    model.model_name(),
                    model.revision().get()
                ),
                model.content_digest(),
            ));
        }
        parts.model_identities.sort_unstable();
        parts.model_identities.dedup();

        parts
            .measurement_references
            .validate_parsed(&parts.executable_netlist, &parsed_netlist, limits)
            .map_err(|error| PreparationError::new(PreparationStage::SourceChecks, error))?;
        let digest = snapshot_digest(&parts, &pvt_points);
        // Converted and checked once: the check below, the dispatch and every receipt share it.
        let hierarchy_map = hierarchy_map::sealed(parts.cross_probe.as_ref())
            .map_err(|error| PreparationError::new(PreparationStage::Authorization, error))?;

        // The frame a run starts in names the model sources of each task's
        // deck. They are read here with the rest of its preparation, once for
        // every text the decks share.
        for task in &parts.tasks {
            PreparationError::check_abort(abort)?;
            task.deck(&run_deck).model_sources();
        }
        // An operating point's result says which deck it was solved from, and
        // a task that reads another's result proves both read one circuit.
        // That digest reads the whole deck: taken here too, not in a frame.
        each_deck::each_deck(
            parts
                .tasks
                .iter()
                .filter(|task| {
                    !task.dependency_bindings.is_empty()
                        || matches!(
                            task.task.config,
                            Some(rspice_simulation_contract::config::AnalysisConfig::DcOp(_))
                        )
                })
                .map(|task| task.deck(&run_deck))
                .collect(),
            super::run_memory::decks_at_once(0, run_deck.shared(), limits),
            abort,
            |deck: &TaskDeck| {
                PreparationError::check_abort(abort)?;
                deck.text_digest();
                Ok::<_, PreparationError>(())
            },
            |_| {},
        )?;

        let snapshot = Self {
            execution_limits: parts.execution_limits,
            digest,
            intent: parts.intent,
            simulation_plan_id: parts.simulation_plan_id,
            project_revision: parts.project_revision,
            topology_revision: parts.topology_revision,
            source_digest: parts.source_digest,
            pvt_points,
            tasks: parts.tasks,
            executable_netlist: run_deck,
            value_rows: parts
                .run_set
                .as_ref()
                .map(|run_set| ValueRows::of(&run_set.state))
                .unwrap_or_default(),
            save_policy: parts.save_policy,
            model_identities: parts.model_identities,
            project_model_sources: parts.project_model_sources,
            specifications: parts.specifications,
            specification_policy: parts.specification_policy,
            project_veriloga_runtimes: parts.project_veriloga_runtimes,
            measurement_references: parts.measurement_references,
            data_files: parts.data_files,
            hdl_deck_directory: parts.hdl_deck_directory,
            target: parts.target,
            receipt: parts.receipt,
            advisories: parts.advisories,
            manual_source: parts.manual_source,
            deck_outputs: super::DeckOutputs::default(),
            cross_probe: parts.cross_probe,
            hierarchy_map,
            touchstone_export: parts.touchstone_export,
            sealed_source_dependencies: parts.sealed_source_dependencies,
            configuration: parts.configuration,
            source_lines: None,
            memory_warning,
            task_memory_bytes,
            facts: None,
            setup: None,
        };

        // Preflight/dispatch parity, enforced where every caller passes.
        //
        // A snapshot exists to be dispatched, and dispatch's first act is to
        // seal a receipt from it. A snapshot whose receipt would be refused is
        // therefore not a runnable plan — and constructing it here means the
        // refusal reaches preflight, campaign preparation and manual-deck
        // validation as a named blocker instead of surfacing after a run was
        // reported queued. The receipt itself is rebuilt at dispatch from the
        // same sealer over the same facts, so this is a check, not a cache;
        // only the occurrence map, the costly part, is converted once and shared.
        snapshot.prepared_run_receipt()?;

        Ok(snapshot)
    }

    pub const fn digest(&self) -> ContentDigest {
        self.digest
    }

    /// Exact sealed source, available for inspection without dispatch authority.
    pub fn executable_netlist(&self) -> &str {
        self.executable_netlist.shared()
    }

    pub const fn intent(&self) -> SimulationRunIntent {
        self.intent
    }

    /// Data and table bytes retained by this snapshot, for hosts preparing
    /// a family of coordinates under a single dependency budget.
    pub fn sealed_data_bytes(&self) -> usize {
        self.data_files.source_bytes()
    }

    /// Every host source the deck's includes were read from, as it was read:
    /// the bytes and the search chain that found it.
    pub fn sealed_source_dependencies(&self) -> &[rspice_core::netlist::ResolvedIncludeDependency] {
        &self.sealed_source_dependencies
    }

    /// The deck a manual run was prepared from, as written; `None` for a run
    /// generated from the design.
    pub fn manual_source(&self) -> Option<&str> {
        self.manual_source.as_deref()
    }

    /// Whether any task solves S-parameters. Only then does preparing the run
    /// read the RF ports its Touchstone export names.
    pub fn solves_s_parameters(&self) -> bool {
        self.tasks
            .iter()
            .any(|task| matches!(task.task.spec, AnalysisSpec::SParameter { .. }))
    }

    /// See [`PreparedRunMetadata::unsaved_analyses`], in the order they run.
    fn unsaved_analyses(&self) -> Vec<AnalysisInstanceId> {
        use rspice_simulation_contract::output_policy::OutputSelectionMode;

        if self.save_policy.output_selection_mode() == OutputSelectionMode::SaveAll {
            return Vec::new();
        }
        let read = self
            .tasks
            .iter()
            .filter(|task| !task.saved_output_contracts.is_empty())
            .map(|task| task.authored_instance_id)
            .collect::<HashSet<_>>();
        let mut unsaved = Vec::new();
        for task in &self.tasks {
            let analysis = task.authored_instance_id;
            if !read.contains(&analysis)
                && !unsaved.contains(&analysis)
                && crate::output_contract::outputs_keep_its_waveforms(task.task.spec.run_type())
            {
                unsaved.push(analysis);
            }
        }
        unsaved
    }

    pub fn metadata(&self) -> PreparedRunMetadata {
        PreparedRunMetadata {
            snapshot_digest: self.digest,
            source_digest: self.source_digest,
            receipt_digest: self.receipt.digest(),
            receipt_label: self.receipt.label(),
            project_revision: self.project_revision,
            topology_revision: self.topology_revision,
            analysis_ids: self
                .tasks
                .iter()
                .map(|task| analysis_id_metadata_digest(task.instance_id))
                .collect(),
            task_count: self.tasks.len(),
            saved_output_contract_count: self
                .tasks
                .iter()
                .map(|task| task.saved_output_contracts.len())
                .sum(),
            pvt_point_count: self.pvt_points.len(),
            target: self.target.pool_words(),
            save_policy: self.save_policy.label(),
            unsaved_analyses: self.unsaved_analyses(),
            model_identity_count: self.model_identities.len(),
            advisories: self.advisories.clone(),
            sealed_source_dependencies: self.sealed_source_dependencies.clone(),
            sealed_data_files: self.data_files.host_paths(),
            memory_warning: self.memory_warning,
        }
    }

    /// What the run needs beyond the memory free, when it needs more than is
    /// free and fits what is installed: nothing dispatches it until the
    /// reader says to run it anyway.
    pub const fn memory_warning(&self) -> Option<super::run_memory::MemoryWarning> {
        self.memory_warning
    }

    /// Convert canonical inputs into runner-visible task objects only after a
    /// successful one-use permit CAS for this exact snapshot digest.
    pub(super) fn authorize_dispatch(
        self,
        proof: ConsumedExecutionPermit,
    ) -> Result<AuthorizedRunDispatch, PreparationError> {
        if proof.snapshot_digest() != self.digest {
            return Err(PreparationError::new(
                PreparationStage::Authorization,
                "Consumed execution permit does not match the retained snapshot",
            ));
        }
        let hierarchy_map = self.hierarchy_map;
        let source_lines = self.source_lines.as_ref();
        let executable_netlist = Arc::clone(self.executable_netlist.shared());
        let mut line_maps = source_lines
            .map(|lines| super::source_lines::DeckLineMaps::new(lines, &executable_netlist));
        let default_touchstone_export = self.touchstone_export.clone();
        let project_veriloga_runtimes = self.project_veriloga_runtimes.clone();
        let measurement_references = self.measurement_references.clone();
        let data_files = self.data_files.clone();
        let hdl_deck_directory = self.hdl_deck_directory.clone();
        let tasks = self
            .tasks
            .into_iter()
            .map(|prepared| {
                let deck = prepared.deck(&self.executable_netlist).clone();
                let touchstone_export = if matches!(
                    &prepared.task.spec,
                    rspice_simulation_contract::analysis_spec::AnalysisSpec::SParameter { .. }
                ) {
                    prepared
                        .touchstone_export
                        .unwrap_or_else(|| default_touchstone_export.clone())
                } else {
                    TouchstoneExportPolicy::disabled()
                };
                AuthorizedTaskDispatch {
                    execution_limits: self.execution_limits,
                    snapshot_digest: self.digest,
                    instance_id: prepared.instance_id,
                    derivation: prepared.derivation,
                    authored_instance_id: prepared.authored_instance_id,
                    source_revision: prepared.source_revision,
                    dependencies: prepared.dependencies,
                    dependency_bindings: prepared.dependency_bindings,
                    label: prepared.label,
                    config_digest: prepared.config_digest,
                    task: prepared.task,
                    saved_output_contracts: prepared.saved_output_contracts,
                    source_basis_digest: prepared
                        .source_basis_digest
                        .expect("prepared task has a source basis"),
                    source_lines: line_maps.as_mut().and_then(|maps| maps.of(&deck)),
                    executable_netlist: deck,
                    project_veriloga_runtimes: prepared
                        .veriloga_runtimes
                        .unwrap_or_else(|| project_veriloga_runtimes.clone()),
                    measurement_references: measurement_references.clone(),
                    data_files: data_files.clone(),
                    hdl_deck_directory: hdl_deck_directory.clone(),
                    touchstone_export,
                    pvt_point: prepared.pvt_point,
                    family_member: prepared.family_member,
                    declared_point: prepared.declared_point,
                    execution_environment: prepared.execution_environment,
                    transient_state: prepared.transient_state,
                    bound_state_readers: prepared.bound_state_readers,
                }
            })
            .collect();
        Ok(AuthorizedRunDispatch {
            digest: self.digest,
            intent: self.intent,
            simulation_plan_id: self.simulation_plan_id,
            project_revision: self.project_revision,
            source_digest: self.source_digest,
            source_receipt: self.receipt,
            save_policy: self.save_policy,
            project_model_sources: self.project_model_sources,
            specifications: self.specifications,
            specification_policy: self.specification_policy,
            tasks,
            executable_netlist,
            advisories: self.advisories,
            manual_source: self.manual_source,
            sealed_source_dependencies: self.sealed_source_dependencies,
            deck_outputs: self.deck_outputs,
            cross_probe: self.cross_probe,
            hierarchy_map,
            configuration: self.configuration,
            facts: self.facts,
            setup: self.setup,
            task_memory_bytes: self.task_memory_bytes,
        })
    }
}

fn validate_prepared_task_integrity(
    task: &PreparedTask,
    index: usize,
    source_digest: ContentDigest,
    run_deck: &TaskDeck,
) -> Result<(), PreparationError> {
    if task.config_digest != task.payload_digest() {
        return Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!(
                "Task {} of the run changed after it was checked; press Run again",
                index + 1
            ),
        ));
    }
    validate_retained_operating_point_contract(
        &task.task,
        || match &task.executable_netlist_override {
            Some(deck) => deck.text_digest(),
            None => source_digest,
        },
        || task.deck(run_deck).text(),
    )
    .map_err(|message| {
        PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!(
                "Prepared operating-point task {} is invalid: {message}",
                task.instance_id
            ),
        )
    })?;

    saved_outputs::validate_task(task)
}

fn dependency_cycle(
    tasks: &[PreparedTask],
    positions: &HashMap<AnalysisInstanceId, usize>,
) -> Option<Vec<AnalysisInstanceId>> {
    let mut indegree = tasks
        .iter()
        .map(|task| task.dependencies.len())
        .collect::<Vec<_>>();
    let mut dependents = vec![Vec::new(); tasks.len()];
    for (dependent_index, task) in tasks.iter().enumerate() {
        for dependency in &task.dependencies {
            dependents[positions[dependency]].push(dependent_index);
        }
    }
    let mut ready = VecDeque::new();
    for (index, degree) in indegree.iter().enumerate() {
        if *degree == 0 {
            ready.push_back(index);
        }
    }
    let mut visited = 0usize;
    while let Some(index) = ready.pop_front() {
        visited += 1;
        for dependent in &dependents[index] {
            indegree[*dependent] -= 1;
            if indegree[*dependent] == 0 {
                ready.push_back(*dependent);
            }
        }
    }
    if visited == tasks.len() {
        return None;
    }
    Some(
        tasks
            .iter()
            .enumerate()
            .filter_map(|(index, task)| (indegree[index] != 0).then_some(task.instance_id))
            .collect(),
    )
}

fn analysis_id_metadata_digest(instance_id: AnalysisInstanceId) -> ContentDigest {
    let mut writer = CanonicalWriter::new("rspice.analysis-instance-metadata-id/v1");
    writer.uuid(instance_id.as_uuid());
    writer.finish()
}

/// The name an axis binds, or why the axis cannot run: an axis that names
/// nothing has been refused by validation before this is reached.
fn bound_name(
    name: Option<&str>,
    dimension: &rspice_simulation_contract::run_set::RunSetDimension,
) -> Result<String, PreparationError> {
    name.map(str::to_owned).ok_or_else(|| {
        PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!("{} names nothing to set", dimension.name),
        )
    })
}

/// An axis value as the deck carries it: the text as typed when the deck
/// reads that text as the number the axis read, and otherwise that number in
/// SI form, so a value written with a unit ("2.2 kohm") reaches the deck as
/// 2.2k.
fn deck_number(typed: &str, value: f64) -> String {
    use rspice_simulation_contract::options::{format_si_value, parse_si_value};

    let typed = typed.trim();
    match parse_si_value(typed) {
        Ok(read) if (read - value).abs() <= value.abs() * 1e-12 => typed.to_owned(),
        _ => format_si_value(value),
    }
}

/// The lines that make a deck the trial a corner holds, drawn as the run
/// that kept it drew it, whatever the plan's own Monte Carlo setup is now.
/// The run that solves the corner records no trial of its own there: the
/// corner's name says which trial it holds.
fn held_trial_lines(
    sample: &rspice_simulation_contract::run_set::MonteCarloSample,
    corner: &str,
) -> Result<
    (
        Option<rspice_results::provenance::AnalysisResultTrial>,
        String,
    ),
    PreparationError,
> {
    crate::monte_carlo::trial_lines(&sample.setup(), sample.trial)
        .map(|lines| (None, lines))
        .map_err(|error| {
            PreparationError::new(
                PreparationStage::AnalysisPlan,
                format!("The corner {corner} will not run: {error}"),
            )
            .about(crate::preparation::PreparationSubject::RunSet { dimension_id: None })
        })
}

fn derive_pvt_points(
    tasks: &[PreparedTask],
    reference_temperature_celsius: f64,
    run_set: Option<&PreparedRunSet>,
) -> Result<Vec<PreparedPvtPoint>, PreparationError> {
    if !reference_temperature_celsius.is_finite() {
        return Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            "Reference PVT temperature must be finite",
        ));
    }

    let max_pvt_points = rspice_core::ResourceLimits::default().max_batch_runs;
    if let Some(run_set) = run_set {
        let validation = rspice_simulation_contract::run_set::validate_with_task_count(
            &run_set.state,
            tasks.len(),
            None,
            &run_set.targets,
        );
        if let Some(error) = validation.errors.first() {
            let what = match run_set.state.mode {
                rspice_simulation_contract::run_set::RunMode::MonteCarlo => "Monte Carlo",
                _ => "Corners and sweeps",
            };
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                format!("{what} will not run: {}", error.message),
            )
            .about(crate::preparation::PreparationSubject::RunSet {
                dimension_id: error.dimension_id.clone(),
            }));
        }
        let points =
            rspice_simulation_contract::run_set::resolve(&run_set.state).ok_or_else(|| {
                PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    "The corners and sweeps do not make a set of points to run",
                )
                .about(crate::preparation::PreparationSubject::RunSet { dimension_id: None })
            })?;
        // On the reader's own machine the run set is as large as the machine
        // holds; where the host cannot say what it has, the engine's fixed
        // count of runs bounds it.
        match run_set.room {
            Some(room) => room.check_disk()?,
            None => ensure_pvt_point_capacity(0, points.len(), max_pvt_points)?,
        }

        let part_sweeps = rspice_simulation_contract::run_set::part_sweeps(&run_set.state);
        let nominal_point = run_set.nominal_point();
        let mut prepared = Vec::with_capacity(points.len());
        for point in points {
            let nominal = nominal_point.is(&point);
            let run_set_point_key = point.point_key();
            let corner = (point.corner.is_some() || point.trial.is_some()).then(|| point.label());
            // A Monte Carlo run's nominal point reads the deck's random
            // functions at their nominal value; each trial draws them. A
            // corner holding a trial draws that trial in a run of any mode.
            let monte_carlo_mode =
                run_set.state.mode == rspice_simulation_contract::run_set::RunMode::MonteCarlo;
            let monte_carlo = match (point.held_sample(), point.corner) {
                (Some(sample), Some(corner)) => Some(held_trial_lines(sample, &corner.name)?),
                _ => monte_carlo_mode
                    .then(|| {
                        let setup = &run_set.state.monte_carlo;
                        match point.trial {
                            Some(trial) => {
                                crate::monte_carlo::trial_lines(setup, trial).map(|lines| {
                                    let drawn = rspice_results::provenance::AnalysisResultTrial {
                                        number: trial,
                                        seed: setup.seed,
                                    };
                                    (Some(drawn), lines)
                                })
                            }
                            None => Ok((None, crate::monte_carlo::NOMINAL_LINES.to_owned())),
                        }
                    })
                    .transpose()
                    .map_err(|error| {
                        PreparationError::new(
                            PreparationStage::AnalysisPlan,
                            format!("Monte Carlo will not run: {error}"),
                        )
                    })?,
            };
            let mut sections = ModelSections::chosen();
            let mut voltage = None;
            let mut supply_source_names = Vec::new();
            let mut temperature_celsius = reference_temperature_celsius;
            let mut parameter_overrides = Vec::new();
            let mut part_names = Vec::new();
            let mut source_overrides = Vec::new();
            for (dimension, value) in point.coordinates {
                // A model file's row names sections, not a number.
                if dimension.kind() == RunSetDimensionKind::ModelSection {
                    let file = dimension.target.model_file().ok_or_else(|| {
                        PreparationError::new(
                            PreparationStage::AnalysisPlan,
                            format!("{} names no model file", dimension.name),
                        )
                    })?;
                    if value.follows_test() {
                        continue;
                    }
                    if value.sections.is_empty() {
                        return Err(PreparationError::new(
                            PreparationStage::AnalysisPlan,
                            format!("The value {:?} names no section", value.lexical),
                        ));
                    }
                    sections = sections.with(file, &value.sections);
                    continue;
                }
                let canonical = value.canonical.ok_or_else(|| {
                    PreparationError::new(
                        PreparationStage::AnalysisPlan,
                        format!("The value {:?} cannot be run", value.lexical),
                    )
                })?;
                match dimension.kind() {
                    RunSetDimensionKind::ModelSection => {}
                    RunSetDimensionKind::Supply => {
                        voltage = Some(canonical);
                        supply_source_names = dimension.target.supply_sources().to_vec();
                    }
                    RunSetDimensionKind::Temperature => temperature_celsius = canonical,
                    RunSetDimensionKind::Parameter => {
                        let name = bound_name(dimension.target.variable(), dimension)?;
                        parameter_overrides.push((name, deck_number(&value.lexical, canonical)));
                    }
                    RunSetDimensionKind::Source => {
                        let name = bound_name(dimension.target.source(), dimension)?;
                        source_overrides.push((name, deck_number(&value.lexical, canonical)));
                    }
                    // The deck writes the part's value as its own parameter,
                    // which the point sets like a variable.
                    RunSetDimensionKind::InstanceParameter => {
                        let sweep = part_sweeps
                            .iter()
                            .find(|sweep| sweep.dimension_id == dimension.id);
                        let name =
                            bound_name(sweep.map(|sweep| sweep.deck_name.as_str()), dimension)?;
                        if let Some(sweep) = sweep {
                            part_names.push((name.clone(), sweep.shown()));
                        }
                        parameter_overrides.push((name, deck_number(&value.lexical, canonical)));
                    }
                }
            }
            prepared.push(PreparedPvtPoint {
                sections,
                nominal,
                stands_in: nominal && nominal_point.stands_in(),
                voltage,
                supply_source_names,
                temperature_celsius,
                parameter_overrides,
                part_names,
                source_overrides,
                corner_contract: Some(run_set.corner_contract.clone()),
                run_set_point_key: Some(run_set_point_key),
                corner,
                monte_carlo,
            });
        }
        if prepared.is_empty() {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                "There is no point to run",
            ));
        }
        return Ok(prepared);
    }

    let mut expanded = Vec::new();
    let mut found_explicit_axis = false;
    for prepared in tasks {
        // A `.STEP` family member that varies only the temperature arrives
        // attributed to it, and that temperature is a point of the run's PVT
        // set exactly as a temperature step's would be.
        if let (Some(_), Some(point)) = (&prepared.family_member, &prepared.pvt_point) {
            found_explicit_axis = true;
            ensure_pvt_point_capacity(expanded.len(), 1, max_pvt_points)?;
            expanded.push(temperature_point(
                point.temperature_celsius(),
                reference_temperature_celsius,
            ));
            continue;
        }
        let task = prepared.queued_analysis();
        if matches!(task.spec, AnalysisSpec::Parametric)
            && let Some(temp) = task.spec_options.temp.as_ref()
        {
            found_explicit_axis = true;
            if temp.temperatures_c.is_empty()
                || temp
                    .temperatures_c
                    .iter()
                    .any(|temperature| !temperature.is_finite())
            {
                return Err(PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    "Temperature PVT expansion requires at least one finite temperature",
                ));
            }
            ensure_pvt_point_capacity(expanded.len(), temp.temperatures_c.len(), max_pvt_points)?;
            expanded.extend(
                temp.temperatures_c.iter().map(|temperature| {
                    temperature_point(*temperature, reference_temperature_celsius)
                }),
            );
        }
    }

    // Ordinary analyses do not create an axis point. The reference point is
    // the fallback only when the run has no explicit corner/temperature axis;
    // otherwise it would silently add a nominal solve the authored run set
    // never requested.
    if !found_explicit_axis {
        ensure_pvt_point_capacity(expanded.len(), 1, max_pvt_points)?;
        expanded.push(reference_pvt_point(reference_temperature_celsius));
    }

    let mut seen = HashSet::new();
    expanded.retain(|point| {
        seen.insert((
            point.sections.clone(),
            point.voltage.map(f64::to_bits),
            point.temperature_celsius.to_bits(),
            point
                .corner_contract
                .as_ref()
                .map(|contract| contract.digest),
        ))
    });
    if expanded.is_empty() {
        return Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            "Prepared run did not produce any PVT execution points",
        ));
    }
    Ok(expanded)
}

fn ensure_pvt_point_capacity(
    retained: usize,
    additional: usize,
    limit: usize,
) -> Result<(), PreparationError> {
    let requested = retained.saturating_add(additional);
    if requested <= limit {
        Ok(())
    } else {
        Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!(
                "PVT plan requests {requested} runs, exceeding the configured batch limit of {limit}"
            ),
        ))
    }
}

fn reference_pvt_point(temperature_celsius: f64) -> PreparedPvtPoint {
    PreparedPvtPoint {
        sections: ModelSections::chosen(),
        nominal: true,
        stands_in: false,
        voltage: None,
        supply_source_names: Vec::new(),
        temperature_celsius,
        parameter_overrides: Vec::new(),
        part_names: Vec::new(),
        source_overrides: Vec::new(),
        corner_contract: None,
        run_set_point_key: None,
        corner: None,
        monte_carlo: None,
    }
}

fn corner_contract_digest(contract: &crate::sweeps::CornerRunConfig) -> ContentDigest {
    let mut writer = CanonicalWriter::new("rspice.op-pvt-corner-contract/v3");
    writer.sequence(contract.supply_source_names.len());
    for source in &contract.supply_source_names {
        writer.string(source);
    }
    writer.sequence(contract.model_bindings.len());
    for binding in &contract.model_bindings {
        write_sections(&mut writer, &binding.sections);
        writer.string(&binding.source_label);
        writer.option(binding.section.as_ref(), |writer, section| {
            writer.string(section);
        });
        writer.string(&binding.materialized_model_cards);
    }
    writer.finish()
}

fn snapshot_digest(parts: &SnapshotParts, pvt_points: &[PreparedPvtPoint]) -> ContentDigest {
    let intent = parts.intent;
    let simulation_plan_id = parts.simulation_plan_id;
    let project_revision = parts.project_revision;
    let topology_revision = parts.topology_revision;
    let source_digest = parts.source_digest;
    let save_policy = parts.save_policy;
    let receipt = parts.receipt;
    let tasks = &parts.tasks;
    let specifications = &parts.specifications;
    let specification_policy = &parts.specification_policy;
    let model_identities = &parts.model_identities;
    let target = &parts.target;
    let touchstone_export = &parts.touchstone_export;
    let measurement_references = &parts.measurement_references;
    let executable_netlist = parts.executable_netlist.as_str();
    let mut writer = CanonicalWriter::new("rspice.prepared-run-snapshot/v12");
    writer.domain("execution-resource-limits");
    writer.u64(parts.execution_limits.max_netlist_bytes as u64);
    writer.u64(parts.execution_limits.max_netlist_lines as u64);
    writer.u64(parts.execution_limits.max_expanded_source_bytes as u64);
    writer.u64(parts.execution_limits.max_dependency_source_bytes as u64);
    writer.u64(parts.execution_limits.max_external_data_bytes as u64);
    writer.u64(parts.execution_limits.max_external_data_values as u64);
    writer.u64(parts.execution_limits.max_shared_cache_bytes as u64);
    writer.u64(parts.execution_limits.max_include_depth as u64);
    writer.u64(parts.execution_limits.max_hierarchy_depth as u64);
    writer.u64(parts.execution_limits.max_flattened_elements as u64);
    writer.u64(parts.execution_limits.max_circuit_nodes as u64);
    writer.u64(parts.execution_limits.max_matrix_unknowns as u64);
    writer.u64(parts.execution_limits.max_result_values as u64);
    writer.u64(parts.execution_limits.max_mixed_interval_events as u64);
    writer.u64(parts.execution_limits.max_parallel_workers as u64);
    writer.u64(parts.execution_limits.max_batch_runs as u64);
    writer.domain("run-intent");
    writer.u8(match intent {
        SimulationRunIntent::SimulateRunSet => 0,
        SimulationRunIntent::ManualDeck => 1,
    });
    writer.domain("owning-simulation-plan");
    writer.option(simulation_plan_id.as_ref(), |writer, plan_id| {
        writer.uuid(plan_id.as_uuid());
    });
    writer.domain("project-revision");
    writer.u64(project_revision);
    writer.domain("topology-revision");
    writer.u64(topology_revision);
    writer.domain("source-content-identity");
    writer.digest(source_digest);

    writer.domain("pvt-points");
    writer.sequence(pvt_points.len());
    for point in pvt_points {
        write_sections(&mut writer, &point.sections);
        writer.option(point.voltage.as_ref(), |writer, voltage| {
            writer.f64(*voltage);
        });
        writer.f64(point.temperature_celsius);
        writer.sequence(point.parameter_overrides.len());
        for (name, value) in &point.parameter_overrides {
            writer.string(name);
            writer.string(value);
        }
        writer.sequence(point.source_overrides.len());
        for (name, value) in &point.source_overrides {
            writer.string(name);
            writer.string(value);
        }
    }

    writer.domain("ordered-prepared-task-graph");
    writer.sequence(tasks.len());
    for task in tasks {
        writer.uuid(task.instance_id.as_uuid());
        writer.uuid(task.authored_instance_id.as_uuid());
        writer.u64(task.source_revision.get());
        writer.digest(task.config_digest);
        writer.option(task.touchstone_export.as_ref(), |writer, policy| {
            policy.encode(writer);
        });
        writer.option(task.executable_netlist_override.as_ref(), |writer, deck| {
            writer.digest(deck.digest())
        });
        writer.option(task.source_basis_digest.as_ref(), |writer, digest| {
            writer.digest(*digest)
        });
        writer.string(&task.label);
        writer.sequence(task.dependencies.len());
        for dependency in &task.dependencies {
            writer.uuid(dependency.as_uuid());
        }
        writer.domain("typed-dependency-bindings");
        writer.sequence(task.dependency_bindings.len());
        for binding in &task.dependency_bindings {
            binding.encode(&mut writer);
        }
        writer.domain("saved-output-contracts");
        writer.sequence(task.saved_output_contracts.len());
        for contract in &task.saved_output_contracts {
            writer.uuid(contract.output_id().as_uuid());
            writer.u64(contract.output_revision().get());
            writer.uuid(contract.analysis_id().as_uuid());
            writer.digest(contract.digest());
            writer.u8(contract.kind().digest_tag());
            writer.string(contract.name());
            writer.string(contract.source_expression());
            writer.bool(contract.save());
        }
    }

    writer.domain("frozen-specifications");
    writer.sequence(specifications.len());
    for specification in specifications {
        let entry = specification.entry();
        writer.string(&entry.measurement);
        writer.string(&entry.expression);
        writer.option(entry.min.as_ref(), |writer, value| writer.f64(*value));
        writer.option(entry.max.as_ref(), |writer, value| writer.f64(*value));
        writer.string(&entry.unit);
        match &entry.scope {
            rspice_results::specification::SpecPointScope::AllPoints => writer.u8(0),
            rspice_results::specification::SpecPointScope::Nominal => writer.u8(1),
            rspice_results::specification::SpecPointScope::SelectedCorners { corners } => {
                writer.u8(2);
                writer.sequence(corners.len());
                for corner in corners {
                    writer.string(corner);
                }
            }
        }
        writer.option(specification.definition(), |writer, definition| {
            writer.uuid(definition.id.as_uuid());
            writer.string(&definition.requirement_key);
            writer.string(&definition.requirement_name);
            writer.string(&definition.measurement);
            writer.string(&definition.expression);
            writer.option(
                definition.producing_analysis.as_ref(),
                |writer, analysis_id| {
                    writer.uuid(analysis_id.as_uuid());
                },
            );
            match &definition.comparison {
                rspice_results::specification::SpecificationComparison::Tracked => writer.u8(0),
                rspice_results::specification::SpecificationComparison::Minimum { limit } => {
                    writer.u8(1);
                    writer.f64(*limit);
                }
                rspice_results::specification::SpecificationComparison::Maximum { limit } => {
                    writer.u8(2);
                    writer.f64(*limit);
                }
                rspice_results::specification::SpecificationComparison::Range {
                    minimum,
                    maximum,
                } => {
                    writer.u8(3);
                    writer.f64(*minimum);
                    writer.f64(*maximum);
                }
                rspice_results::specification::SpecificationComparison::EqualWithin {
                    target,
                    tolerance,
                } => {
                    writer.u8(4);
                    writer.f64(*target);
                    writer.f64(*tolerance);
                }
            }
            writer.option(definition.guard_band.as_ref(), |writer, value| {
                writer.f64(*value);
            });
            writer.u8(match definition.role {
                rspice_results::specification::SpecificationRole::Blocking => 0,
                rspice_results::specification::SpecificationRole::Review => 1,
                rspice_results::specification::SpecificationRole::Informational => 2,
            });
            writer.option(definition.source.as_ref(), |writer, source| {
                writer.string(&source.logical_path);
                writer.u64(source.row);
                writer.string(&source.imported_revision);
                writer.digest(source.source_digest);
            });
            writer.option(definition.waiver.as_ref(), |writer, waiver| {
                writer.string(&waiver.reference);
                writer.string(&waiver.owner);
                writer.string(&waiver.rationale);
            });
            if definition.define_measurement {
                writer.domain("rspice.authored-measurement/v1");
            }
            if let Some(reference) = &definition.measurement_reference {
                writer.domain("rspice.specification-reference/v1");
                writer.digest(crate::measurement_references::reference_digest(reference));
            }
        });
    }

    writer.domain("specification-policy");
    let policy = specification_policy.policy();
    writer.u8(match policy.nominal_failure {
        rspice_results::specification::NominalFailurePolicy::Block => 0,
        rspice_results::specification::NominalFailurePolicy::RecordDisposition => 1,
    });
    match policy.monte_carlo {
        rspice_results::specification::MonteCarloSpecificationGate::NotGated => writer.u8(0),
        rspice_results::specification::MonteCarloSpecificationGate::YieldAtLeast { percent } => {
            writer.u8(1);
            writer.f64(percent);
        }
    }
    writer.u8(match policy.regression {
        rspice_results::specification::RegressionSpecificationPolicy::LimitAndWaveform => 0,
        rspice_results::specification::RegressionSpecificationPolicy::LimitOnly => 1,
    });
    writer.u8(match policy.missing_measurement {
        rspice_results::specification::MissingMeasurementPolicy::FailClosed => 0,
        rspice_results::specification::MissingMeasurementPolicy::ReportUnmapped => 1,
    });

    writer.domain("save-policy");
    save_policy.encode(&mut writer);
    writer.domain("model-and-library-identities");
    writer.sequence(model_identities.len());
    for identity in model_identities {
        writer.string(&identity.label);
        writer.digest(identity.digest);
    }
    target.encode(&mut writer);
    receipt.encode(&mut writer);
    touchstone_export.encode(&mut writer);
    writer.domain("deterministic-executable-netlist");
    writer.string(executable_netlist);
    if !measurement_references.is_empty() {
        writer.domain("rspice.prepared-measurement-references/v1");
        writer.digest(measurement_references.digest());
    }
    // An edited data file is a different run. A run without one keeps the
    // identity it had before data files were sealed.
    if !parts.data_files.is_empty() {
        writer.domain("rspice.prepared-code-model-data-files/v1");
        writer.digest(parts.data_files.digest());
    }
    writer.finish()
}

/// The sections a point reads, by name: each file, then its sections.
fn write_sections(writer: &mut CanonicalWriter, sections: &ModelSections) {
    writer.sequence(sections.files().len());
    for file in sections.files() {
        writer.string(&file.file);
        writer.sequence(file.sections.len());
        for section in &file.sections {
            writer.string(section);
        }
    }
}

/// The sections a point reads, as a role names them: `chosen` for the
/// test's own choice, otherwise each file and its sections by name.
fn sections_tag(sections: &ModelSections) -> String {
    if sections.is_chosen() {
        return "chosen".to_owned();
    }
    sections
        .files()
        .iter()
        .map(|file| format!("{}={}", file.file, file.sections.join("+")))
        .collect::<Vec<_>>()
        .join(";")
}

#[cfg(test)]
mod tests;
