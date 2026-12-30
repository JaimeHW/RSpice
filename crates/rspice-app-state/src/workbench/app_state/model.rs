//! The shared project model.
//!
//! [`Model`] is the part of [`AppState`](super::AppState) that the project or
//! session persists and that two or more features read, plus the policy and
//! evidence they act on: the design and its libraries, the simulation and its
//! setup, the checks and diagnostics, the notices not yet raised, the
//! reader's preferences, and the safe-mode and live-session write policy. The
//! application holds it inline, so moving a state carries what it carried
//! before these fields were gathered here.

mod cross_probe;
mod definition_index;
mod deleted_symbol;
mod design_excitations;
mod design_management;
mod design_net;
mod drawing_sheet;
mod drawing_sheet_overflow;
mod drawn_device;
mod export_name;
mod field_values;
mod generated_instance;
mod gesture_hold;
mod in_place_layout;
mod instance_interface;
mod library_catalog;
mod library_files;
mod model_file_edits;
mod model_file_status;
mod model_files_on_disk;
mod named_sources;
mod net_change;
mod nominal_point;
mod open_sheet_excitations;
mod part_definition;
mod plan_model_files;
mod plan_outcome;
mod redrawn_parts;
mod reference_runs;
mod run_specifications;
mod schematic_sync;
mod section_clashes;
mod sections_in_effect;
mod session_start;
mod shared_drawing;
mod sheet_catalog;
mod sheet_move;
mod swept_rows;
mod symbol_context;
mod table_files;
mod touchstone_files;
mod variable_uses;
mod veriloga_compile;
mod veriloga_compile_log;
mod veriloga_interface;
mod veriloga_parameters;
mod veriloga_run_sources;

pub use cross_probe::SignalPlace;
pub use definition_index::DefinitionRow;
pub use deleted_symbol::DeletedSymbol;
pub(in crate::workbench) use drawing_sheet_overflow::sheet_overflow_digest;
pub use drawn_device::DrawnDevice;
pub use field_values::{SettingsInForce, WorkedOutTest};
pub use generated_instance::{GeneratedInstanceLocation, GeneratedNetLocation};
pub use in_place_layout::InPlaceLayout;
pub use library_catalog::{
    HierarchyCopy, LibraryRemoval, PreparedLibraryOperation, SavedNameStep,
    UnsavedLibraryOperations, WorkspacePruned, free_copy_name,
};
pub use library_files::{
    CellViewStatus, FileRevision, FileSession, FileStamp, FolderPreview, LibraryFile,
    LibraryFileLock, LibraryFileSession, LibraryMode, LibraryPath, LibraryPathChoice,
    LibraryReference, Missing, OnDisk, ReboundViews, ReferenceLoad, ReferenceSession,
    ReferenceStatus, RefreshRow, RelinkOutcome, StatusMark, UnreadLibrary,
    close_views_of_unread_libraries,
};
pub use model_file_edits::CopiedPart;
pub use model_file_status::{ModelFileMark, ModelFileState, ModelFileStatus, SharedName};
#[cfg(any(test, feature = "test-support"))]
pub use model_files_on_disk::MODEL_FILE_HASHES;
pub use model_files_on_disk::{ModelFilesLook, ModelFilesOnDisk};
pub use nominal_point::TestContentKey;
pub(crate) use part_definition::model_library_chosen;
pub use part_definition::{PartDefinition, definitions_on_sheet};
pub use plan_model_files::PlanModelOrigin;
pub use plan_outcome::AnalysisLifecycleOutcome;
pub use redrawn_parts::UnfollowedParts;
pub use rspice_project::{SizeBinEdit, UnsavedModelEdit};
#[cfg(any(test, feature = "test-support"))]
pub use schematic_sync::DRAWING_WRITES;
pub use schematic_sync::SheetSteps;
pub use swept_rows::SweptRows;
pub use veriloga_compile::{
    CompileRecordInputs, compile_project_bundle_receipt, compile_record,
    diagnostic_capacity_failure, receipt_from_report, record_starter_compile, recorded_findings,
};
pub use veriloga_compile_log::{VerilogACompileLog, compile_duration_text};
pub use veriloga_interface::{
    AppliedInterface, InstanceRule, ModulePlace, WiredPins, apply_compiled_interface,
    compiled_interface_metadata, compiled_parameters, interface_mismatch_detail, interface_pins,
    port_electrical_type, seed_veriloga_view, with_interface_outcome,
};
pub use veriloga_parameters::{
    ModuleParameterFacts, binds_model_card, cell_instance_identity_sheet, compiled_parameter_sheet,
    instance_multiplicity_definition, is_instance_multiplicity, states_compiled_parameters,
};

use crate::state::notices::{Notice, NoticeKind, NoticeOffer, NoticeQueue, NoticeSubject};
use crate::state::{SchematicState, SimulationState, ViewType};

use super::design_checks::DesignCheckRuntime;
use super::design_history::ProjectDesignHistory;
use super::diagnostic_store::DiagnosticStore;
use super::sim_setup::SimSetupState;

/// The project model every feature reads.
#[derive(Clone)]
pub struct Model {
    /// Circuit schematic state (components, wires, topology)
    pub schematic: SchematicState,
    /// Simulation results and waveforms
    pub simulation: SimulationState,
    /// Monotonic token that invalidates in-flight controller work whenever an
    /// unrelated design document replaces the active project/schematic.
    pub design_execution_epoch: u64,
    /// Monotonic identity for the active schematic buffer. Unlike the
    /// execution epoch, this advances on ordinary cell/view navigation so an
    /// A→B→A round trip cannot revive a stale editor transaction.
    pub active_schematic_epoch: u64,
    /// Runtime-only cross-document design transactions. Schematic-local undo
    /// cannot own operations that also create cells, views, or buffers.
    pub project_design_history: ProjectDesignHistory,
    /// Per-cell-view interactive check receipts, bound to exact live inputs.
    pub design_checks: DesignCheckRuntime,
    /// The conditions that stand against the design, from every producer, in
    /// the one shape the Problems page, the tab badge and the status bar read.
    pub diagnostics: DiagnosticStore,
    /// Typed analysis configuration behind the Simulate view.
    pub sim_setup: SimSetupState,
    /// The last outcome any plan command announced. Runtime only: a restored
    /// session starts from the default line.
    pub analysis_lifecycle_status: AnalysisLifecycleOutcome,
    /// Structured log history buffer (ring-buffer, filterable).
    pub log_buffer: crate::diagnostics::LogBuffer,
    /// Failures and warnings reported and not yet toasted. Each one's line is
    /// already in [`Self::log_buffer`]; the shell raises the toasts. Runtime
    /// only: never persisted, and a clone starts empty.
    pub notices: NoticeQueue,
    /// The generated deck and its validation evidence. Runtime only. Boxed,
    /// as it was inside the UI session state, so a moved state stays the same
    /// size.
    pub netlist_artifacts: Box<crate::state::NetlistArtifacts>,
    /// Library/Cell/View manager for design hierarchy
    pub library_manager: crate::state::LibraryManager,
    /// Project/workspace model for active design context and open LCV views.
    pub workspace: crate::state::ProjectWorkspace,
    /// Whether a project is open, as model code reads it. Only the lifecycle
    /// writes it, in the call that opens or closes the project.
    pub project_open: crate::state::ProjectOpenFact,
    /// Model library manager (PDK models, device libraries)
    pub model_library_manager: crate::state::model_library::ModelLibraryManager,
    /// Canonical user/device preference overrides not already owned by the
    /// theme or autosave runtime. Boxed, as they were inside the UI session
    /// state, so a moved state stays the same size.
    pub preferences: Box<crate::workbench::preferences::UserPreferences>,
    /// Safe mode applies only to this process. The prior session remains the
    /// persisted source of truth for the next ordinary launch.
    pub safe_mode: crate::state::write_policy::LocalSafeModeState,
    /// Who edits which sheet in a live session. Runtime only.
    pub live: crate::state::write_policy::LiveEditing,
    /// The sheet-membership and generated-symbol failures the drawing sync
    /// last recorded. Runtime only.
    pub recorded_sync_failures: schematic_sync::SyncFailures,
    /// What the frame's drawing sync last left. Runtime only.
    pub frame_sync: schematic_sync::FrameSync,
    /// The design projection the Design rails last read, which they read
    /// again through a canvas gesture. Runtime only.
    pub held_projection: gesture_hold::HeldProjection,
    /// The open sheet's sources and RF ports, as last read. Runtime only.
    pub kept_excitations: open_sheet_excitations::KeptExcitations,
    /// Every source and RF port of the design in the order a list shows them.
    pub kept_listing: design_excitations::KeptListing,
    /// Who uses each stimulus, as last read, and what it was read from.
    /// Runtime only.
    pub stimulus_uses_memo: crate::workbench::app_state::design_history::StimulusUseMemo,
    /// The parts index, as last built, and what it was built from. Runtime
    /// only.
    pub parts_index_memo: crate::workbench::app_state::parts_index::PartsIndexMemo,
    /// The folders of Preferences > Libraries, as this session last read
    /// them: they are no project's, so opening another keeps them. Runtime
    /// only.
    pub library_folder_reading: crate::workbench::app_state::parts_index::LibraryFolderReading,
    /// The order the open test's runs look a model's name up in, as last
    /// made, and what it was made from. Runtime only.
    pub model_lookup_memo: part_definition::ModelLookupMemo,
    /// Which sources in the open test's design follow each stimulus, as
    /// last read, and what they were read from. Runtime only.
    pub test_followers_memo: crate::workbench::app_state::design_history::TestFollowersMemo,
    /// The Console's Compile channel, read from the compile history each
    /// Verilog-A source keeps. Runtime only.
    pub veriloga_compile_log: VerilogACompileLog,
    /// The modules the last runs compiled, until each module's cell has
    /// taken it in. Runtime only.
    run_compiled_modules: Vec<veriloga_run_sources::RunCompiledModule>,
    /// What the table files the design names held when they were last looked
    /// at. Runtime only.
    pub(in crate::workbench::app_state) table_files: table_files::TableFiles,
    /// The section each ticked model file of the open test runs, as last
    /// read, and what it was read from. Runtime only.
    sections_in_effect_memo: sections_in_effect::SectionsInEffectMemo,
    /// The open test's nominal point, read again only when what decides it
    /// moves.
    nominal_memo: nominal_point::NominalMemo,
    /// What the open test's rows and corners make, read again only when the
    /// test moves.
    swept_rows_memo: swept_rows::SweptRowsMemo,
    /// The open test with the numbers its analyses' fields give, worked out
    /// again only when the test, a variable or a note moves.
    field_values_memo: field_values::FieldValuesMemo,
    /// Where the tests read each variable of the open one, read again only
    /// when a test moves.
    variable_uses_memo: variable_uses::VariableUsesMemo,
    /// The sections a run reads together that define one card two ways, as
    /// last read, and what they were read from. Runtime only.
    section_clashes_memo: section_clashes::SectionClashesMemo,
    /// The names each model file shares with another source the open test
    /// reads, as last read, and what they were read from. Runtime only.
    shared_names_memo: model_file_status::SharedNamesMemo,
    /// The pin renames each symbol's placed instances have taken since the
    /// project was last saved, which Revert to saved on the symbol takes
    /// back. Runtime only: a save, or another project replacing this one,
    /// forgets them.
    pub unsaved_pin_renames: rspice_design::symbol::edit::UnsavedPinRenames,
    /// The library operations taken since the project was last saved, which
    /// Revert to saved walks back to give each cell its saved name. Runtime
    /// only, as the pin renames are.
    pub unsaved_library_operations: UnsavedLibraryOperations,
    /// The symbol edited in place and the sheet it is edited on, while the
    /// edit lasts: what a saved layout holds in its place. Runtime only.
    pub symbol_in_place_layout: Option<InPlaceLayout>,
    /// The ports each generated symbol was last drawn for, by cellview key,
    /// each by the object that declares it: a port the next drawing finds
    /// under another name was renamed, and its placed terminals follow it.
    /// Runtime only: another project replacing this one forgets them.
    pub generated_symbol_ports: std::collections::BTreeMap<String, Vec<(u64, String)>>,
    /// The drawings whose part of a step the last Undo or Redo took with
    /// the drawing or symbol in front: the wires on their instances stand
    /// where the symbol now has the pins, and are not carried to them again.
    /// Runtime only.
    pub sheets_in_step: std::collections::BTreeSet<String>,
    /// The port names each schematic beside a hand-drawn symbol had at the
    /// last sync, by cellview key, so a port change is told from the first
    /// sight of the drawing. Runtime only.
    pub hand_drawn_symbol_ports: std::collections::BTreeMap<String, Vec<String>>,
    /// What the project's linked model files held on disk at the last
    /// look, which is taken on events. Runtime only: a saved verdict about
    /// bytes is a verdict about a moment that has passed.
    pub model_files_on_disk: ModelFilesOnDisk,
    /// What this session read from each library kept in a folder of its
    /// own, and the locks it holds there. Runtime only: opening a project
    /// reads the folders again.
    pub library_files: LibraryFileSession,
    /// The model the Models workspace is editing, while it has changes not
    /// saved, as the editor last left it: the project's autosave keeps it.
    /// Runtime only: the editor keeps it up to date.
    pub unsaved_model_edit: Option<UnsavedModelEdit>,
    /// A model edit a recovered autosave brought back, for the editor to
    /// open as it was left. Runtime only.
    pub recovered_model_edit: Option<UnsavedModelEdit>,
}

impl Model {
    /// Whether a canvas gesture is still editing the drawing in the editor:
    /// a drag, a stretch or a placement, from its first move to its drop.
    /// What reads the whole project for one answer — whether it holds
    /// unsaved work, the design hierarchy — keeps its last answer until the
    /// gesture ends, and answers once at the drop.
    pub fn canvas_gesture_in_progress(&self) -> bool {
        self.schematic.has_pending_operation()
    }

    /// Record an event in the Console and return its log id, as
    /// [`AppState::record`](super::AppState::record) states it.
    pub fn record(
        &mut self,
        severity: crate::diagnostics::LogSeverity,
        source: crate::diagnostics::LogSource,
        text: impl Into<String>,
    ) -> u64 {
        self.log_buffer.log(severity, source, text)
    }

    /// Say in the Console which runs the limit on kept runs dropped since it
    /// last said so.
    pub fn record_dropped_runs(&mut self) {
        for dropped in std::mem::take(&mut self.simulation.retained.dropped_by_limit) {
            let crate::state::DroppedRuns { test, limit, names } = dropped;
            let latest = match limit {
                1 => "latest run".to_owned(),
                limit => format!("latest {limit} runs"),
            };
            let kept = match test.map(|test| self.sim_setup.plan_name(test)) {
                Some(Some(test)) => format!("the test {} keeps its {latest}", test.as_str()),
                Some(None) => format!("its test keeps the {latest}"),
                None => format!("the project keeps the {latest} outside its tests"),
            };
            self.record(
                crate::diagnostics::LogSeverity::Info,
                crate::diagnostics::LogSource::Run,
                format!(
                    "Dropped {} from the run history: {kept}. The setting Runs kept says how many.",
                    names.join(", ")
                ),
            );
        }
    }

    /// [`Self::record`], with a place the Console row jumps to.
    pub fn record_anchored(
        &mut self,
        severity: crate::diagnostics::LogSeverity,
        source: crate::diagnostics::LogSource,
        text: impl Into<String>,
        anchor: crate::diagnostics::LogAnchor,
    ) -> u64 {
        self.log_buffer
            .log_anchored(severity, source, text, Some(anchor))
    }

    /// The cards a run of the active test reads at its nominal point: those
    /// of the model files the test reads, each file its run set's rows name
    /// at the sections the nominal point reads of it, every other at the
    /// sections the test chooses.
    pub fn run_reference_model_cards(&self) -> Result<Vec<String>, String> {
        self.model_library_manager
            .seal_execution_sources_for_plan(
                &self.sim_setup.model_file_choices,
                &self.nominal_sections(),
            )?
            .reference_model_cards()
    }

    /// The project's source data, as every netlist generator reads it: the
    /// stimuli its sources follow, the folder its data files resolve in, and
    /// the model files its S-parameter blocks may name.
    pub fn source_data(&self) -> rspice_simulation::netlist_gen::NetlistSourceData<'_> {
        crate::simulation::table_route::project_source_data(
            self.workspace.content.project.data_root(),
            &self.workspace.content.stimulus_library,
        )
        .with_model_files(self.model_library_manager.catalog())
    }

    /// The chain the project's `.include` and `.lib` files resolve through:
    /// its own search paths, then the library folders set in Preferences.
    pub fn include_search_chain(
        &self,
    ) -> rspice_simulation::netlist_preparation::IncludeSearchChain {
        rspice_simulation::netlist_preparation::IncludeSearchChain::for_project(
            &self.workspace.content.project,
            self.library_folders(),
        )
    }

    /// Exact immutable result currently selected in the Results workspace.
    pub fn active_specialized_viewer_cache_provenance(
        &self,
    ) -> Option<crate::state::SpecializedViewerCacheProvenance> {
        let run = self.simulation.active_run()?;
        let analysis = self.simulation.active_analysis()?;
        Some(crate::state::SpecializedViewerCacheProvenance::for_analysis(run.dataset_id, analysis))
    }

    /// The nets of the plan's simulation root and of every instance below
    /// it, root first, as the design names them: the nets an initial
    /// condition or nodeset can name. They are listed once per design and
    /// kept while it is unchanged, so a page that asks each frame lists a
    /// million instances once, not once a frame.
    pub fn simulation_occurrence_nets(
        &self,
    ) -> Result<
        std::sync::Arc<Vec<rspice_simulation::output_contract::selection::OccurrenceNets>>,
        String,
    > {
        use std::sync::Arc;
        type Listed = Arc<Vec<rspice_simulation::output_contract::selection::OccurrenceNets>>;
        thread_local! {
            /// The last design asked about, and what was listed for it.
            static LISTED: std::cell::RefCell<
                Option<(std::sync::Weak<rspice_design::projection::DesignProjection>, Listed)>,
            > = const { std::cell::RefCell::new(None) };
        }
        let projection = self
            .plan_execution_projection()
            .map_err(|error| error.to_string())?;
        let held = LISTED.with_borrow(|slot| {
            slot.as_ref()
                .filter(|(design, _)| std::ptr::eq(design.as_ptr(), Arc::as_ptr(&projection)))
                .map(|(_, listed)| Arc::clone(listed))
        });
        if let Some(listed) = held {
            return Ok(listed);
        }
        let catalog = self.library_manager.catalog();
        let root = rspice_design::connectivity::summary::projection_nets(
            catalog,
            &projection,
            &projection.root().key(),
        );
        let listed = Arc::new(
            rspice_simulation::output_contract::selection::projection_occurrence_nets(
                catalog,
                &projection,
                root,
            ),
        );
        // A list a stopped walk cut short is not kept.
        if !rspice_design::interrupt::interrupted() {
            LISTED.with_borrow_mut(|slot| {
                *slot = Some((Arc::downgrade(&projection), Arc::clone(&listed)));
            });
        }
        Ok(listed)
    }

    /// The folders searched for includes after every project's own paths.
    pub fn library_folders(&self) -> &[std::path::PathBuf] {
        self.preferences
            .folders(crate::workbench::preferences::FolderListPreference::LibraryFolders)
    }

    /// Measure and write the results of the runs from here on in the folder
    /// Preferences name, or in the user's cache folder. A browser keeps them
    /// in the tab.
    pub fn use_results_folder(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        rspice_simulation::results_store::use_results_folder(self.preferences.results_folder());
    }

    /// Invalidate byte-bound review evidence after any ownership or source
    /// edit: the latest validation's receipt and its failure.
    pub fn invalidate_source_evidence(&mut self) {
        self.netlist_artifacts.validation = None;
        self.netlist_artifacts.validation_error = None;
    }

    /// The datasets the project's saved result documents read from retained
    /// runs. A document that embeds its samples reads no run.
    #[must_use]
    pub fn document_read_datasets(&self) -> std::collections::HashSet<crate::product::DatasetId> {
        self.document_reads().map(|(_, dataset)| dataset).collect()
    }

    /// The titles of the saved result documents that read the run `dataset`,
    /// in the project's order.
    #[must_use]
    pub fn documents_reading(&self, dataset: crate::product::DatasetId) -> Vec<&str> {
        let mut titles: Vec<&str> = Vec::new();
        for (title, read) in self.document_reads() {
            if read == dataset && titles.last() != Some(&title) {
                titles.push(title);
            }
        }
        titles
    }

    /// Each saved result document's title with each retained run it reads.
    fn document_reads(&self) -> impl Iterator<Item = (&str, crate::product::DatasetId)> {
        self.workspace
            .content
            .visualization_documents
            .iter()
            // A working view follows the reader's runs; it is no saved document
            // and keeps no run from being cleared or pruned.
            .filter(|document| document.working_view().is_none())
            .flat_map(|document| {
                let datasets = document.datasets().iter();
                datasets
                    .filter(|dataset| dataset.run_source().is_some())
                    .map(move |dataset| (document.title(), dataset.binding().dataset_id))
            })
    }

    /// What the project keeps of its runs: the figures it sets in the Save
    /// panel's Storage section, else the ones Preferences set.
    #[must_use]
    pub fn run_retention(&self) -> rspice_simulation_contract::output_policy::RunRetention {
        let retained = &self.simulation.retained;
        rspice_simulation_contract::output_policy::RunRetention {
            runs_kept: retained
                .retained_dataset_limit
                .unwrap_or_else(|| self.preferences.runs_kept()),
            disk_per_run_bytes: retained
                .disk_per_run_bytes
                .or_else(|| self.preferences.disk_per_run_cap()),
        }
    }

    /// Restate which runs the project stands on, so that pruning keeps them.
    /// Called before anything that may prune.
    pub fn hold_datasets_in_use(&mut self) {
        self.simulation.retained.datasets_in_use = self.datasets_in_use();
    }

    /// Report a failure of something the user asked for, as
    /// [`AppState::report_failure`](super::AppState::report_failure) states it.
    pub fn report_failure(&mut self, title: impl Into<String>, detail: impl Into<String>) {
        self.report_failure_about(None, title, detail);
    }

    /// [`Self::report_failure`] of `subject`, whose next outcome answers it.
    pub fn report_failure_about(
        &mut self,
        subject: impl Into<Option<NoticeSubject>>,
        title: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.report(
            NoticeKind::Error,
            title.into(),
            detail.into(),
            None,
            NoticeOffer::default(),
            subject.into(),
        );
    }

    /// [`Self::report_failure_about`] for something Problems lists, which the
    /// notice leads to.
    pub fn report_listed_failure(
        &mut self,
        subject: Option<NoticeSubject>,
        title: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.report(
            NoticeKind::Error,
            title.into(),
            detail.into(),
            None,
            NoticeOffer::ShowInProblems,
            subject,
        );
    }

    /// [`Self::report_failure`], with the technical `cause` behind `detail`
    /// (what a file reader said) in the Console line only: the toast says
    /// what is wrong in the reader's terms and what to do.
    pub fn report_failure_with_cause(
        &mut self,
        title: impl Into<String>,
        detail: impl Into<String>,
        cause: Option<&str>,
    ) {
        self.report(
            NoticeKind::Error,
            title.into(),
            detail.into(),
            cause,
            NoticeOffer::default(),
            None,
        );
    }

    /// Report something that completed, but not the way the user asked: saved
    /// as a download, not kept for the next session.
    pub fn report_warning(&mut self, title: impl Into<String>, detail: impl Into<String>) {
        self.report_warning_about(None, title, detail);
    }

    /// [`Self::report_warning`] of `subject`, whose next outcome answers it.
    pub fn report_warning_about(
        &mut self,
        subject: impl Into<Option<NoticeSubject>>,
        title: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.report(
            NoticeKind::Warning,
            title.into(),
            detail.into(),
            None,
            NoticeOffer::default(),
            subject.into(),
        );
    }

    /// Say in one warning what the Console lists already, a line for each
    /// thing: it leads to `log_id`, one of those lines, and adds none.
    pub fn report_listed_warnings(
        &mut self,
        title: impl Into<String>,
        detail: impl Into<String>,
        log_id: u64,
    ) {
        self.notices.push(Notice {
            kind: NoticeKind::Warning,
            title: title.into(),
            detail: detail.into(),
            log_id,
            offer: NoticeOffer::default(),
            subject: None,
        });
    }

    /// Take back what the notices say of `subject`: it has been put right.
    /// The Console keeps their lines.
    pub fn withdraw_notices(&mut self, subject: NoticeSubject) {
        self.notices.withdraw(subject);
    }

    /// [`Self::report_warning`] of something `offer` puts right.
    pub fn report_warning_offering(
        &mut self,
        title: impl Into<String>,
        detail: impl Into<String>,
        offer: NoticeOffer,
    ) {
        self.report(
            NoticeKind::Warning,
            title.into(),
            detail.into(),
            None,
            offer,
            None,
        );
    }

    /// The line is written first, so its identity is the one the toast offers;
    /// the toast itself is raised by the shell's next
    /// [`AppState::drain_notices`](super::AppState::drain_notices).
    pub(super) fn report(
        &mut self,
        kind: NoticeKind,
        title: String,
        detail: String,
        cause: Option<&str>,
        offer: NoticeOffer,
        subject: Option<NoticeSubject>,
    ) {
        use crate::diagnostics::{LogSeverity, LogSource};

        let severity = match kind {
            NoticeKind::Error => LogSeverity::Error,
            NoticeKind::Warning => LogSeverity::Warning,
        };
        let line = match cause {
            Some(cause) => format!("{title}: {detail} ({cause})"),
            None => format!("{title}: {detail}"),
        };
        let log_id = self.record(severity, LogSource::Studio, line);
        self.notices.push(Notice {
            kind,
            title,
            detail,
            log_id,
            offer,
            subject,
        });
    }

    /// Carry the notices raised here and not yet shown into `candidate`, a
    /// copy of this model a transaction changed, ahead of any the transaction
    /// raised itself. A copy starts without them, so a candidate installed
    /// without this drops them.
    pub fn carry_unshown_notices_into(&mut self, candidate: &mut Model) {
        candidate.notices.prepend(std::mem::take(&mut self.notices));
    }

    /// Install `candidate`, a validated copy of this model a transaction
    /// changed, with the notices not yet shown carried across.
    pub fn install_candidate(&mut self, mut candidate: Model) {
        self.carry_unshown_notices_into(&mut candidate);
        *self = candidate;
    }

    /// Whether this project holds decks and no schematic yet: the empty one
    /// it started with, as every project does, is no document anyone made,
    /// opened or drew on.
    pub fn has_no_schematic_yet(&self) -> bool {
        let content = &self.workspace.content;
        let mut drawings = content.schematic_buffers.values();
        content.no_schematic_yet
            && !content.decks.is_empty()
            && content.schematic_buffers.len() <= 1
            && !self.schematic.document().holds_objects()
            && !drawings.any(|drawing| drawing.document().holds_objects())
    }

    /// Whether the Design page has no document to show, in a project that
    /// [has no schematic yet](Self::has_no_schematic_yet). A Verilog-A source
    /// or a symbol in front is a document, and shows as in any project.
    pub fn is_netlist_first_without_schematic(&self) -> bool {
        self.has_no_schematic_yet()
            && matches!(
                self.workspace.content.active_view_type(),
                None | Some(ViewType::Schematic | ViewType::Testbench)
            )
    }

    /// Whether Run runs the project's deck as written: the project holds
    /// decks, the open test names no cell to simulate, and the schematic its
    /// simulation starts from draws nothing.
    ///
    /// A schematic created beside the deck is one to draw on, not what runs:
    /// the deck runs until a drawn schematic is the top cell or the cell the
    /// test simulates, which is chosen, never guessed.
    pub fn runs_its_deck(&self) -> bool {
        !self.workspace.content.decks.is_empty()
            && self.sim_setup.simulated_cell.is_none()
            && self
                .workspace
                .schematic_of_root(
                    &self.plan_root_reference(),
                    &self.workspace.content.active_view,
                    &self.schematic,
                )
                .is_none_or(|root| !root.as_ref().holds_objects())
    }
}

/// What model code reads of the features' state.
///
/// The model never reaches up into a feature's slot for these. The caller
/// holding the whole application state reads them and hands them down with
/// the operation, read when the operation starts, which is when the model
/// read them before.
#[derive(Debug, Clone, Copy)]
pub struct SlotFacts {
    /// Whether what the run gate found stands: no edit has dropped its report
    /// since. The run it let start spends the report and edits nothing.
    pub preflight_findings_stand: bool,
}
