//! Cross-document design undo/redo.
//!
//! Ordinary schematic history intentionally owns one buffer. Hierarchy
//! extraction also creates a library cell, a child buffer, a generated symbol,
//! and a navigation transition, so it is retained here as one guarded project
//! transaction. Guards fail closed if either document or the target cell has
//! changed; no snapshot ever overwrites later work.
//!
//! Every record here shares one [`RecordHeader`] with the document histories'
//! entries: the same global sequence orders both, so Undo can act on the step
//! the user actually took last instead of guessing from which tab is in front.
//! Guards are therefore stated against the document a record names, never
//! against the active one — the active document is where the user is looking,
//! not what the record owns.
//!
//! A record owns documents, not the whole design. A step that also takes a
//! library cell away leaves placements of it standing in drawings it never
//! named, still carrying the copy of the master's netlist identity they were
//! placed with. Both directions therefore sweep every buffer once the record
//! has been applied, and each carries what its sweep cleared: that identity is
//! the one part of a project step neither side of the design can re-derive.

mod cell_parameters;
mod compensation;
mod component_rename;
mod configuration_edit;
mod copied_files;
mod design_policy_edit;
mod hierarchy_extraction;
mod instance_removal;
mod kept_records;
mod library_device;
mod library_operation;
mod library_reference_edit;
mod lost_names;
mod model_datasheet;
mod project_properties_edit;
mod reference_preparation;
mod renumber;
mod setup_rename;
mod simulation_setup;
mod standing;
mod stimulus_library;
mod stimulus_use;
mod test_catalog;
mod variable_rename;
mod veriloga_build;

pub use component_rename::RenameReach;
pub use hierarchy_extraction::validate_hierarchy_target_unreferenced;
#[cfg(any(test, feature = "test-support"))]
pub use library_operation::DRAWINGS_TAKEN;
pub use library_operation::LibraryOperationStart;
pub(in crate::workbench::app_state) use library_operation::reversal;
pub use lost_names::{LostName, Misfit};
pub use renumber::RenumberExtent;
pub use simulation_setup::{
    SetupParts, SetupSnapshot, TestChoosing, TestFollower, TestFollowers, TestFollowersMemo,
    project_models_read,
};
pub use stimulus_library::KeptFile;
pub use stimulus_use::{StimulusUseIndex, StimulusUseMemo, StimulusUser, StimulusUses};
pub use variable_rename::DrawnReaders;
pub use veriloga_build::{VerilogABuildSettingsHistoryEntry, VerilogAModuleBinding};

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::state::workspace::{ReferenceChanges, SchematicReferenceTransaction};
use compensation::{DocumentCompensation, RecordHeader};

use crate::product::ObjectRevision;
use crate::state::model_library::{ModelLibrary, ModelSourceAuthority, ProjectModelCommit};
use crate::state::{
    Cell, CellViewRef, ComponentType, DesignManagementCatalog, LibraryCellInstance, LibraryManager,
    ModelLibraryManager, OpenCellView, SchematicSnapshot, SchematicState, SymbolDocument,
    UndoSequence,
};
use rspice_project::registry::same_cell_content;

use crate::workbench::app_state::model::Model;
use rspice_design::schematic::history::newest_undo_sequence;
use rspice_design::schematic::kept::{HeldSteps, Kept, KeptDrawing, held_bytes, spelled_bytes};
use rspice_design::symbol::edit::SymbolHistory;

#[derive(Debug, Clone, Default)]
pub struct ProjectDesignHistory {
    pub undo: Vec<ProjectDesignRecord>,
    pub redo: Vec<ProjectDesignRecord>,
    /// The Simulate setup pages' own steps, each test's its own, taken by
    /// Undo and Redo on those pages and nowhere else.
    setup: simulation_setup::SetupHistories,
    /// Where the newest transaction committed here sits in the global order.
    /// Undo and redo only move records between the stacks, so they leave it.
    committed: Option<UndoSequence>,
    /// The newest step any history had taken when what they hold was last
    /// counted against their limit.
    counted: UndoSequence,
    /// Whether the next step each way can be taken, as last compared.
    standings: standing::Standings,
}

/// One project transaction: where it sits in the global undo order and which
/// documents it restores, beside the design content it restores them with.
#[derive(Debug, Clone)]
pub struct ProjectDesignRecord {
    pub header: RecordHeader,
    pub body: ProjectDesignBody,
    /// What the last application of this record cost the documents it does not
    /// own. Empty when the record is committed and refilled at every crossing;
    /// see [`StrandedPlacement`].
    stranded: Vec<StrandedPlacement>,
    /// What the record holds in memory, counted as it went onto its stack.
    held: Vec<kept_records::HeldPart>,
}

/// One placement a project transaction stranded, with the master identity the
/// repair took off it.
///
/// The repair is destructive on purpose — a placement whose master is gone must
/// stop claiming that it can be netlisted — and it edits documents the record
/// never named, so the step back has nothing to re-derive that identity from.
/// It is therefore retained on the record that cost it, and put back only onto
/// the same object of the same document, still naming the same master, once
/// that master exists again.
#[derive(Debug, Clone)]
struct StrandedPlacement {
    document: String,
    object: u64,
    binding: LibraryCellInstance,
}

#[derive(Debug, Clone)]
pub enum ProjectDesignBody {
    ComponentRename(Box<component_rename::ComponentRenameRecord>),
    HierarchyExtraction(Box<HierarchyExtractionRecord>),
    DesignManagement(Box<DesignManagementRecord>),
    LibraryOperation(Box<library_operation::LibraryOperationRecord>),
    SymbolDefinition(Box<SymbolDefinitionRecord>),
    ModelDefinition(Box<ModelDefinitionRecord>),
    ModelLibraries(Box<ModelLibrariesRecord>),
    LibraryDevice(Box<library_device::LibraryDeviceRecord>),
    CellParameters(Box<cell_parameters::CellParametersRecord>),
    VerilogABuildSettings(Box<veriloga_build::VerilogABuildSettingsRecord>),
    ConfigurationEdit(Box<configuration_edit::ConfigurationEditRecord>),
    ProjectPropertiesEdit(Box<project_properties_edit::ProjectPropertiesEditRecord>),
    LibraryReferenceEdit(Box<library_reference_edit::LibraryReferenceEditRecord>),
    DesignPolicyEdit(Box<design_policy_edit::DesignPolicyEditRecord>),
    StimulusLibrary(Box<stimulus_library::StimulusLibraryRecord>),
    CopiedFiles(Box<copied_files::CopiedFilesRecord>),
}

/// Reference-changing history is prepared exactly once before navigation or a
/// stack transition. Other project edits retain their existing commit paths.
enum PreparedReferenceMutation {
    ComponentRename(Box<component_rename::PreparedComponentRename>),
    DesignManagement(Box<reference_preparation::PreparedReferenceHistory>),
}

#[derive(Debug, Clone)]
pub struct HierarchyExtractionRecord {
    description: String,
    parent_ref: CellViewRef,
    target_schematic_ref: CellViewRef,
    target_open_ref: CellViewRef,
    before_parent: KeptDrawing,
    after_parent: KeptDrawing,
    child: KeptDrawing,
    child_template: SchematicState,
    target_cell: Cell,
    tabs_before: library_operation::Tabs,
    tabs_after: library_operation::Tabs,
}

/// One guarded, project-scoped design-management transaction. The catalogs
/// are immutable before/after values. The project's revision is none of them:
/// undo and redo each advance it.
#[derive(Debug, Clone)]
pub struct DesignManagementRecord {
    description: String,
    owner: CellViewRef,
    before: DesignManagementCatalog,
    after: DesignManagementCatalog,
    before_schematics: BTreeMap<String, KeptDrawing>,
    after_schematics: BTreeMap<String, KeptDrawing>,
    references: ReferenceChanges,
}

/// One guarded project-library symbol definition mutation.  Only the affected
/// cell is retained: importing a new definition and publishing a parameter
/// form are project-scoped edits, but neither operation owns unrelated
/// schematics or libraries.
#[derive(Debug, Clone)]
pub struct SymbolDefinitionRecord {
    description: String,
    library: String,
    cell: String,
    before: Option<Cell>,
    after: Option<Cell>,
    /// The model file the project took in with the symbol, which leaves with
    /// it.
    model_file: Option<ModelLibrary>,
}

/// One guarded project-owned model-source publication. Only the affected
/// model library is retained; manager filters, selection, and unrelated
/// libraries are presentation or independent domain state.
#[derive(Debug, Clone)]
pub struct ModelDefinitionRecord {
    description: String,
    library: String,
    model: String,
    before: Option<ModelLibrary>,
    after: Option<ModelLibrary>,
}

/// One guarded replacement of the complete loaded model-library set, which
/// holds each library that did not change once.
#[derive(Debug, Clone)]
pub struct ModelLibrariesRecord {
    description: String,
    before: Kept<ModelLibrary>,
    after: Kept<ModelLibrary>,
}

pub(crate) struct SymbolDefinitionHistoryEntry {
    pub(crate) description: String,
    pub(crate) library: String,
    pub(crate) cell: String,
    pub(crate) before: Option<Cell>,
    pub(crate) after: Option<Cell>,
    pub(crate) model_file: Option<ModelLibrary>,
}

/// Publish an already validated model-manager candidate at the project
/// revision boundary and add one guarded global undo step.
pub(crate) fn publish_model_definition_candidate(
    state: &mut Model,
    candidate: ModelLibraryManager,
    commit: ProjectModelCommit,
    description: impl Into<String>,
) -> Result<ObjectRevision, String> {
    if !state.project_open.is_open() {
        return Err("Open a project before changing a model.".to_owned());
    }
    if state.safe_mode.project_read_only() {
        return Err("The project is open read-only, so its models cannot change.".to_owned());
    }
    let observed = state
        .model_library_manager
        .get_library(&commit.library_name);
    if !model_library_semantics_match(observed, commit.before.as_ref()) {
        return Err(format!(
            "'{}' changed while the model was being saved. Save it again.",
            commit.library_name
        ));
    }
    let candidate_library = candidate.get_library(&commit.library_name).ok_or_else(|| {
        format!(
            "The change to '{}' is incomplete, so it was not saved.",
            commit.library_name
        )
    })?;
    if !model_library_semantics_match(Some(candidate_library), Some(&commit.after)) {
        return Err(
            "The change does not match the model that was checked, so it was not saved.".to_owned(),
        );
    }
    let before_set = state.model_library_manager.library_snapshot();
    let after_set = candidate.library_snapshot();
    let unrelated_before = before_set
        .iter()
        .filter(|library| library.name != commit.library_name)
        .cloned()
        .collect::<Vec<_>>();
    let unrelated_after = after_set
        .iter()
        .filter(|library| library.name != commit.library_name)
        .cloned()
        .collect::<Vec<_>>();
    if !model_library_snapshots_match(&unrelated_before, &unrelated_after) {
        return Err(format!(
            "The change reaches model files besides '{}', so it was not saved.",
            commit.library_name
        ));
    }
    if !matches!(
        commit.after.source_authority,
        ModelSourceAuthority::ProjectOwned { .. }
    ) {
        return Err(
            "Only a model the project owns can be saved. Edit a copy in the project instead."
                .to_owned(),
        );
    }
    if model_library_semantics_match(commit.before.as_ref(), Some(&commit.after)) {
        return Err("The model has no changes to save.".to_owned());
    }

    let expected_revision = state
        .workspace
        .content
        .project
        .next_revision()
        .map_err(|error| error.to_string())?;
    let committed_revision = state
        .workspace
        .content
        .project
        .advance_revision()
        .map_err(|error| error.to_string())?;
    debug_assert_eq!(committed_revision, expected_revision);
    state.model_library_manager = candidate;
    state.workspace.content.project_metadata_dirty = true;
    if commit.affects_execution {
        state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
        state.netlist_artifacts.current_generation_input_digest = None;
    }
    state.record_model_definition_transaction(ModelDefinitionRecord {
        description: description.into(),
        library: commit.library_name,
        model: commit.model_name,
        before: commit.before,
        after: Some(commit.after),
    });
    Ok(committed_revision)
}

/// [`publish_model_library_candidate`] for a candidate that is the one
/// library `library`: it takes the place of the library of its name, and no
/// other model file of the project is copied to make it.
pub fn publish_model_library(
    state: &mut Model,
    library: ModelLibrary,
    description: impl Into<String>,
) -> Result<ObjectRevision, String> {
    if !state.project_open.is_open() {
        return Err("Open a project before changing its model files.".to_owned());
    }
    if state.safe_mode.project_read_only() {
        return Err("The project is open read-only, so its model files cannot change.".to_owned());
    }
    let library_name = library.name.clone();
    let before = state
        .model_library_manager
        .get_library(&library_name)
        .cloned();
    if model_library_semantics_match(before.as_ref(), Some(&library)) {
        return Err("The model file is as it was, so nothing changed.".to_owned());
    }
    let committed_revision = state
        .workspace
        .content
        .project
        .advance_revision()
        .map_err(|error| error.to_string())?;
    let after = Some(library.clone());
    state.model_library_manager.add_library(library);
    state.workspace.content.project_metadata_dirty = true;
    state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
    state.netlist_artifacts.current_generation_input_digest = None;
    state.record_model_definition_transaction(ModelDefinitionRecord {
        description: description.into(),
        library: library_name,
        model: "*".to_owned(),
        before,
        after,
    });
    Ok(committed_revision)
}

/// Publish one validated model-library attach, detach, or refresh as a guarded
/// project transaction. Unlike a model-definition edit, the affected library
/// may be externally sourced; its authenticated retained bytes and authority
/// still participate in undo conflict checks and execution invalidation.
pub fn publish_model_library_candidate(
    state: &mut Model,
    candidate: ModelLibraryManager,
    library_name: &str,
    description: impl Into<String>,
) -> Result<ObjectRevision, String> {
    if !state.project_open.is_open() {
        return Err("Open a project before changing its model files.".to_owned());
    }
    if state.safe_mode.project_read_only() {
        return Err("The project is open read-only, so its model files cannot change.".to_owned());
    }
    let before = state
        .model_library_manager
        .get_library(library_name)
        .cloned();
    let after = candidate.get_library(library_name).cloned();
    if model_library_semantics_match(before.as_ref(), after.as_ref()) {
        return Err("The model file is as it was, so nothing changed.".to_owned());
    }
    let before_set = state.model_library_manager.library_snapshot();
    let after_set = candidate.library_snapshot();
    let unrelated_before = before_set
        .iter()
        .filter(|library| library.name != library_name)
        .cloned()
        .collect::<Vec<_>>();
    let unrelated_after = after_set
        .iter()
        .filter(|library| library.name != library_name)
        .cloned()
        .collect::<Vec<_>>();
    if !model_library_snapshots_match(&unrelated_before, &unrelated_after) {
        return Err(format!(
            "The change reaches model files besides '{library_name}', so nothing changed."
        ));
    }
    let committed_revision = state
        .workspace
        .content
        .project
        .advance_revision()
        .map_err(|error| error.to_string())?;
    state.model_library_manager = candidate;
    state.workspace.content.project_metadata_dirty = true;
    state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
    state.netlist_artifacts.current_generation_input_digest = None;
    state.record_model_definition_transaction(ModelDefinitionRecord {
        description: description.into(),
        library: library_name.to_owned(),
        model: "*".to_owned(),
        before,
        after,
    });
    Ok(committed_revision)
}

/// Publish one validated multi-library replacement as a single project
/// revision and one guarded global Undo step.
pub fn publish_model_library_set_candidate(
    state: &mut Model,
    candidate: ModelLibraryManager,
    description: impl Into<String>,
) -> Result<Option<ObjectRevision>, String> {
    if !state.project_open.is_open() {
        return Err("Open a project before changing its model files.".to_owned());
    }
    if state.safe_mode.project_read_only() {
        return Err("The project is open read-only, so its model files cannot change.".to_owned());
    }
    let before = state.model_library_manager.library_snapshot();
    let after = candidate.library_snapshot();
    if model_library_snapshots_match(&before, &after) {
        return Ok(None);
    }
    let history = &state.project_design_history;
    let before = kept_records::keep_model_files(before, history.kept_model_files());
    let after = kept_records::keep_model_files(after, Some(&before));
    let committed_revision = state
        .workspace
        .content
        .project
        .advance_revision()
        .map_err(|error| error.to_string())?;
    state.model_library_manager = candidate;
    state.workspace.content.project_metadata_dirty = true;
    state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
    state.netlist_artifacts.current_generation_input_digest = None;
    state.record_model_libraries_transaction(ModelLibrariesRecord {
        description: description.into(),
        before,
        after,
    });
    Ok(Some(committed_revision))
}

/// Atomically publish a fully validated candidate library manager and record
/// the exact affected-cell transition in project Undo/Redo. Callers perform
/// all format, symbol, pin, form and netlist validation on `candidate` first;
/// this boundary owns authority/read-only checks and the monotonic project
/// revision.
pub fn publish_symbol_definition_candidate(
    state: &mut Model,
    candidate: LibraryManager,
    library_name: &str,
    cell_name: &str,
    description: impl Into<String>,
) -> Result<ObjectRevision, String> {
    publish_symbol_with_model_file(state, candidate, library_name, cell_name, None, description)
}

/// [`publish_symbol_definition_candidate`] for a symbol whose model file the
/// project does not have yet: `model_file` is added with it, and one step of
/// Undo takes both back.
pub fn publish_symbol_with_model_file(
    state: &mut Model,
    candidate: LibraryManager,
    library_name: &str,
    cell_name: &str,
    model_file: Option<ModelLibrary>,
    description: impl Into<String>,
) -> Result<ObjectRevision, String> {
    if !state.project_open.is_open() {
        return Err("Symbol definitions require an open project.".to_owned());
    }
    if state.safe_mode.project_read_only() {
        return Err("Symbol definitions cannot change while the project is read-only.".to_owned());
    }
    let source_library = state
        .library_manager
        .get_library(library_name)
        .ok_or_else(|| format!("Library '{library_name}' no longer exists."))?;
    if source_library.read_only {
        return Err(format!("Library '{library_name}' is read-only."));
    }
    let candidate_library = candidate.get_library(library_name).ok_or_else(|| {
        format!(
            "The change to the library '{library_name}' is incomplete, so the symbol was not saved."
        )
    })?;
    if candidate_library.read_only {
        return Err(format!(
            "The library '{library_name}' became read-only, so the symbol was not saved."
        ));
    }

    let before = source_library.get_cell(cell_name).cloned();
    let after = candidate_library.get_cell(cell_name).cloned();
    if after.is_none() {
        return Err(format!(
            "The cell '{library_name}/{cell_name}' is missing from the change, so the symbol was not saved."
        ));
    }
    if cell_semantics_match(before.as_ref(), after.as_ref()) {
        return Err("The symbol has no changes to save.".to_owned());
    }
    if let Some(file) = &model_file
        && (state.model_library_manager.get_library(&file.name)).is_some()
    {
        return Err(format!(
            "The project already has a model file '{}', so the symbol was not saved.",
            file.name
        ));
    }

    // `next_revision` proves the only fallible mutation before either live
    // owner changes. `advance_revision` cannot then fail in this transaction.
    let expected_revision = state
        .workspace
        .content
        .project
        .next_revision()
        .map_err(|error| error.to_string())?;
    let committed_revision = state
        .workspace
        .content
        .project
        .advance_revision()
        .map_err(|error| error.to_string())?;
    debug_assert_eq!(committed_revision, expected_revision);
    state.library_manager = candidate;
    if let Some(file) = &model_file {
        state.model_library_manager.add_library(file.clone());
        state.netlist_artifacts.current_generation_input_digest = None;
    }
    // The cell and the sheets that place it are one step of Undo.
    crate::state::one_undo_step(|| {
        // Every placed instance draws the cell as it now stands: kept pins
        // keep their wires, a new pin is unconnected, a pin that went leaves
        // its wire.
        if let Some((symbol, redrawn)) = drawn_symbol(after.as_ref(), library_name, cell_name) {
            let drawn = drawn_symbol(before.as_ref(), library_name, cell_name);
            state.carry_placed_instances(
                &symbol,
                drawn.as_ref().map(|(_, drawn)| drawn),
                Some(&redrawn),
                &BTreeMap::new(),
                super::model::SheetSteps::Own,
            );
        }
        state.workspace.content.project_metadata_dirty = true;
        state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
        state.record_symbol_definition_transaction(SymbolDefinitionHistoryEntry {
            description: description.into(),
            library: library_name.to_owned(),
            cell: cell_name.to_owned(),
            before,
            after,
            model_file,
        });
    });
    Ok(committed_revision)
}

/// The symbol an instance of `cell` draws, and the view that holds it.
fn drawn_symbol(
    cell: Option<&Cell>,
    library: &str,
    cell_name: &str,
) -> Option<(CellViewRef, SymbolDocument)> {
    let view = super::cell_usage::drawn_symbol_view(cell?)?;
    let document = SymbolDocument::load_from_view(view).ok()?;
    Some((CellViewRef::new(library, cell_name, &view.name), document))
}

pub struct DesignManagementHistoryEntry {
    pub description: String,
    pub owner: CellViewRef,
    pub before: DesignManagementCatalog,
    pub after: DesignManagementCatalog,
    pub before_schematics: BTreeMap<String, SchematicState>,
    pub after_schematics: BTreeMap<String, SchematicState>,
    pub references: ReferenceChanges,
}

pub struct HierarchyExtractionHistoryEntry {
    pub parent_ref: CellViewRef,
    pub target_schematic_ref: CellViewRef,
    pub target_open_ref: CellViewRef,
    pub before_parent: SchematicState,
    pub after_parent: SchematicState,
    pub child: SchematicState,
    pub target_cell: Cell,
    pub open_views_before: Vec<OpenCellView>,
    pub open_views_after: Vec<OpenCellView>,
}

impl Model {
    /// Atomically publish a fully validated project-owned model candidate and
    /// record the change in the project-wide undo/redo history.
    pub fn publish_project_model_candidate(
        &mut self,
        candidate: ModelLibraryManager,
        commit: ProjectModelCommit,
        description: impl Into<String>,
    ) -> Result<ObjectRevision, String> {
        publish_model_definition_candidate(self, candidate, commit, description)
    }

    /// Forget the project's steps, and the library operations that lead back
    /// to the saved project: another project, or the saved one, takes the
    /// open one's place.
    pub fn clear_project_design_history(&mut self) {
        self.project_design_history = ProjectDesignHistory::default();
        self.unsaved_library_operations.clear();
    }

    /// Push one freshly committed transaction, stamped into the global order
    /// by its header, and retire the redo stack the way any new step does.
    fn push_project_record(&mut self, header: RecordHeader, body: ProjectDesignBody) {
        let history = &mut self.project_design_history;
        history.committed = Some(header.sequence());
        let record = ProjectDesignRecord {
            header,
            body,
            stranded: Vec::new(),
            held: Vec::new(),
        };
        record.stack_on(&mut history.undo, true);
        history.redo.clear();
        history.forget_unreachable_setups();
    }

    /// Hold every history to the one limit they have together, a share of the
    /// machine's memory: the project's, every drawing's, every test's setup
    /// and, in `symbols`, every symbol's. Nothing is counted again until one
    /// of them takes a step.
    pub fn settle_histories(&mut self, symbols: &mut SymbolHistory) {
        let newest = newest_undo_sequence();
        if self.project_design_history.counted == newest {
            return;
        }
        self.project_design_history.counted = newest;
        self.keep_histories_within(symbols, simulation_setup::history_budget());
    }

    /// Drop the oldest steps, whichever history holds them, until those left
    /// hold no more than `budget` bytes. Undo and Redo hold one order over
    /// every history, so all of them drop their steps up to the same one:
    /// Undo never takes a step back while a newer one it stood on is gone, as
    /// a drawing step that brought back a source's link to a stimulus whose
    /// deletion can no longer be undone would.
    pub fn keep_histories_within(&mut self, symbols: &mut SymbolHistory, budget: usize) {
        let mut held = HeldSteps::default();
        self.schematic.history().count_steps(&mut held);
        for (_, drawing) in self.other_sheets() {
            drawing.count_steps(&mut held);
        }
        let history = &mut self.project_design_history;
        kept_records::count_steps(&history.undo, &mut held);
        kept_records::count_steps(&history.redo, &mut held);
        history.setup.count_steps(&mut held);
        symbols.count_steps(&mut held);
        let Some(horizon) = held.oldest_to_forget(budget) else {
            return;
        };
        for stack in [&mut history.undo, &mut history.redo] {
            stack.retain(|record| record.header.sequence() > horizon);
        }
        history.setup.forget_steps_through(horizon);
        history.forget_unreachable_setups();
        symbols.forget_steps_through(horizon);
        self.schematic.forget_steps_through(horizon);
        for drawing in self.workspace.content.schematic_buffers.values_mut() {
            drawing.forget_steps_through(horizon);
        }
    }

    pub fn record_hierarchy_extraction(&mut self, entry: HierarchyExtractionHistoryEntry) {
        // Extraction is the one transaction that moves objects out of one
        // document and into another, so the parent's sheet membership is
        // recorded: undoing it has to put those objects back where they were
        // drawn, not on whichever sheet is active when Undo is pressed.
        let header = RecordHeader::committed(
            vec![
                DocumentCompensation::with_recorded_sheets(self, entry.parent_ref.clone()),
                DocumentCompensation::naming(entry.target_schematic_ref.clone()),
            ],
            Some(entry.parent_ref.clone()),
            Some(entry.target_open_ref.clone()),
        );
        let parent = entry.parent_ref.key();
        let before_parent = KeptDrawing::keep(
            SchematicSnapshot::capture(entry.before_parent.document()),
            self.project_design_history.kept_drawing(&parent),
        );
        let after_parent = KeptDrawing::keep(
            SchematicSnapshot::capture(entry.after_parent.document()),
            Some(&before_parent),
        );
        self.push_project_record(
            header,
            ProjectDesignBody::HierarchyExtraction(Box::new(HierarchyExtractionRecord {
                description: "create hierarchical cell".to_owned(),
                tabs_before: library_operation::Tabs {
                    open: entry.open_views_before,
                    active: entry.parent_ref.clone(),
                },
                tabs_after: library_operation::Tabs {
                    open: entry.open_views_after,
                    active: entry.target_open_ref.clone(),
                },
                parent_ref: entry.parent_ref,
                target_schematic_ref: entry.target_schematic_ref,
                target_open_ref: entry.target_open_ref,
                before_parent,
                after_parent,
                child: KeptDrawing::keep(SchematicSnapshot::capture(entry.child.document()), None),
                child_template: entry.child,
                target_cell: entry.target_cell,
            })),
        );
    }

    pub fn record_design_management_transaction(&mut self, entry: DesignManagementHistoryEntry) {
        if entry.before == entry.after {
            return;
        }
        // The catalog this record restores carries its own sheet membership,
        // so the compensation only names the document; reconciling it again
        // would be a second owner of the same fact.
        let documents = entry
            .before_schematics
            .keys()
            .chain(entry.after_schematics.keys())
            .cloned()
            .chain(std::iter::once(entry.owner.key()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|key| {
                DocumentCompensation::naming(
                    reference_preparation::reference_from_key(&key)
                        .expect("validated schematic document key"),
                )
            })
            .collect();
        let header = RecordHeader::committed(
            documents,
            Some(entry.owner.clone()),
            Some(entry.owner.clone()),
        );
        let (before_schematics, after_schematics) = kept_records::keep_new_drawings(
            &self.project_design_history,
            entry.before_schematics,
            entry.after_schematics,
        );
        self.push_project_record(
            header,
            ProjectDesignBody::DesignManagement(Box::new(DesignManagementRecord {
                description: entry.description,
                owner: entry.owner,
                before: entry.before,
                after: entry.after,
                before_schematics,
                after_schematics,
                references: entry.references,
            })),
        );
    }

    pub(crate) fn record_symbol_definition_transaction(
        &mut self,
        entry: SymbolDefinitionHistoryEntry,
    ) {
        if cell_semantics_match(entry.before.as_ref(), entry.after.as_ref()) {
            return;
        }
        // A published symbol definition owns a library cell, not a tab, so it
        // names no document and never moves the operator.
        let header = RecordHeader::committed(Vec::new(), None, None);
        self.push_project_record(
            header,
            ProjectDesignBody::SymbolDefinition(Box::new(SymbolDefinitionRecord {
                description: entry.description,
                library: entry.library,
                cell: entry.cell,
                before: entry.before,
                after: entry.after,
                model_file: entry.model_file,
            })),
        );
    }

    fn record_model_definition_transaction(&mut self, record: ModelDefinitionRecord) {
        if model_library_semantics_match(record.before.as_ref(), record.after.as_ref()) {
            return;
        }
        self.push_project_record(
            RecordHeader::project_only(),
            ProjectDesignBody::ModelDefinition(Box::new(record)),
        );
    }

    fn record_model_libraries_transaction(&mut self, record: ModelLibrariesRecord) {
        self.push_project_record(
            RecordHeader::project_only(),
            ProjectDesignBody::ModelLibraries(Box::new(record)),
        );
    }

    pub fn can_undo_project_design(&self) -> bool {
        self.project_step_standing(true)
            .is_some_and(|step| step.available())
    }

    /// Whether the project history's next step that way (Undo when `undo`,
    /// else Redo) is held back because its document or references changed
    /// since it was recorded, as staging it finds: it stays, and Undo or Redo
    /// cannot reach past it. A redo step a newer edit replaced is retired
    /// before any step is taken, so it holds nothing back.
    pub fn project_step_document_changed(&self, undo: bool) -> bool {
        (undo || !self.project_redo_is_replaced())
            && self
                .project_step_standing(undo)
                .is_some_and(|step| !step.stands)
    }

    pub fn can_redo_project_design(&self) -> bool {
        !self.project_redo_is_replaced()
            && self
                .project_step_standing(false)
                .is_some_and(|step| step.available())
    }

    /// Why the project history's next step that way cannot be taken although
    /// its document is as it left it: the project or the drawing is
    /// read-only, say.
    pub fn project_step_refusal(&self, undo: bool) -> Option<String> {
        self.project_step_standing(undo)?.refusal
    }

    /// What the project history's next step that way did, as the edit that
    /// recorded it named it: "create configuration Sign-off".
    pub fn project_step_description(&self, undo: bool) -> Option<&str> {
        let history = &self.project_design_history;
        let steps = if undo { &history.undo } else { &history.redo };
        steps.last().map(|record| record.body.description())
    }

    /// Whether the active schematic has a step to redo that no newer step
    /// replaced.
    pub fn can_redo_active_schematic(&self) -> bool {
        self.schematic.can_redo() && !self.schematic_redo_is_replaced()
    }

    /// Drop the redo steps a newer step replaced.
    ///
    /// The project history and the active document's history are one
    /// timeline, and a redo step is the way forward only while nothing new
    /// has been done since it was undone. Each history drops its own redo
    /// steps when it commits; a step committed in the other one replaces
    /// them as well, or Redo would replay an undone step over the newer edit.
    pub fn retire_replaced_redo_steps(&mut self) {
        if self.project_redo_is_replaced() {
            self.project_design_history.redo.clear();
        }
        if self.schematic_redo_is_replaced() {
            self.schematic.clear_schematic_redo();
        }
    }

    /// Whether the active schematic committed a step after the next project
    /// redo step was undone.
    fn project_redo_is_replaced(&self) -> bool {
        self.project_redo_sequence()
            .zip(self.schematic.history().commit_sequence())
            .is_some_and(|(undone, committed)| committed > undone)
    }

    /// [`Self::project_redo_sequence`] as Redo arbitrates it: none once a
    /// newer step replaced it, which [`Self::retire_replaced_redo_steps`]
    /// drops before the step is taken.
    pub fn live_project_redo_sequence(&self) -> Option<UndoSequence> {
        self.project_redo_sequence()
            .filter(|_| !self.project_redo_is_replaced())
    }

    /// The open drawing other than the one in front, by its key, whose next
    /// step that way carries `sequence`.
    pub fn another_sheet_in_step(&self, sequence: UndoSequence, undo: bool) -> Option<&str> {
        self.other_sheets().find_map(|(key, history)| {
            let next = if undo {
                history.undo_sequence()
            } else {
                history.redo_sequence()
            };
            (next == Some(sequence)).then_some(key)
        })
    }

    /// An open drawing, other than the one in front, whose step carrying
    /// `sequence` lies under a newer one that way, and that newer one's
    /// description: the one to take first.
    pub fn another_sheets_step_over(
        &self,
        sequence: UndoSequence,
        undo: bool,
    ) -> Option<(&str, &str)> {
        self.other_sheets()
            .find_map(|(key, history)| Some((key, history.step_over(sequence, undo)?)))
    }

    /// The history of each open drawing but the one in front, by its key.
    fn other_sheets(
        &self,
    ) -> impl Iterator<Item = (&str, &rspice_design::schematic::history::SchematicHistory)> {
        let active = self.workspace.content.active_schematic_reference().key();
        self.workspace
            .content
            .schematic_buffers
            .iter()
            .filter(move |(key, _)| **key != active)
            .map(|(key, drawing)| (key.as_str(), drawing.history()))
    }

    /// Take, in every open drawing but the one in front, the next step that
    /// way when it carries `sequence`: what one gesture recorded there beside
    /// the step just taken, as a symbol edit's wires on the sheets placing
    /// it, so one Undo or Redo takes all of it. A cell whose ports came or
    /// went with its step gets the symbol generated from them. Whether any
    /// was taken.
    pub fn take_joined_sheet_steps(&mut self, sequence: UndoSequence, undo: bool) -> bool {
        let active = self.workspace.content.active_schematic_reference().key();
        let mut taken = BTreeSet::new();
        self.workspace
            .for_each_schematic_editor_mut(|key, schematic| {
                if key == active {
                    return;
                }
                let history = schematic.history();
                let next = if undo {
                    history.undo_sequence()
                } else {
                    history.redo_sequence()
                };
                let stepped = next == Some(sequence)
                    && if undo {
                        schematic.undo()
                    } else {
                        schematic.redo()
                    };
                if stepped {
                    taken.insert(key.to_owned());
                }
            });
        for reference in taken.iter().filter_map(|key| CellViewRef::from_key(key)) {
            // The instances' part of the step is taken here too, so only the
            // symbol itself is left to draw.
            let Some((ports, named)) = self.declared_ports(&reference) else {
                continue;
            };
            if let Err(error) = self.redraw_generated_symbol(&reference, &ports, named) {
                self.report_warning("Symbol not generated", error);
            }
        }
        let any = !taken.is_empty();
        self.sheets_in_step = taken;
        any
    }

    /// The active schematic's next redo step in the global order as Redo
    /// arbitrates it: none once a newer project step replaced it.
    pub fn live_schematic_redo_sequence(&self) -> Option<UndoSequence> {
        self.schematic
            .history()
            .redo_sequence()
            .filter(|_| !self.schematic_redo_is_replaced())
    }

    /// Whether the project committed a transaction after the active
    /// schematic's next redo step was undone.
    fn schematic_redo_is_replaced(&self) -> bool {
        self.schematic
            .history()
            .redo_sequence()
            .zip(self.project_design_history.committed)
            .is_some_and(|(undone, committed)| committed > undone)
    }

    /// Where the next project undo step sits in the global order, for
    /// arbitration against the active document's own history.
    pub fn project_undo_sequence(&self) -> Option<UndoSequence> {
        self.project_design_history
            .undo
            .last()
            .map(|record| record.header.sequence())
    }

    /// Where the next project redo step sits in the global order.
    pub fn project_redo_sequence(&self) -> Option<UndoSequence> {
        self.project_design_history
            .redo
            .last()
            .map(|record| record.header.sequence())
    }

    /// The first part of an undo: whether the step on top of the undo stack
    /// can be taken, and what taking it needs. Nothing changes here.
    pub fn stage_project_undo(&self) -> Result<Option<StagedProjectStep>, String> {
        let Some(record) = self.project_design_history.undo.last() else {
            return Ok(None);
        };
        if !record.after_design_matches(self) {
            return Ok(None);
        }
        let prepared = record.body.prepare_reference_mutation(self, false)?;
        if prepared.is_none() {
            record.validate_mutation(self, "undone")?;
            record.body.validate_crossing(self, false)?;
        }
        let destination = record.header.undo_activates().cloned();
        Ok(Some(StagedProjectStep {
            forward: false,
            prepared,
            destination,
        }))
    }

    /// The first part of a redo, as [`Self::stage_project_undo`] states it.
    pub fn stage_project_redo(&self) -> Result<Option<StagedProjectStep>, String> {
        let Some(record) = self.project_design_history.redo.last() else {
            return Ok(None);
        };
        if !record.before_design_matches(self) {
            return Ok(None);
        }
        let prepared = record.body.prepare_reference_mutation(self, true)?;
        if prepared.is_none() {
            record.validate_mutation(self, "redone")?;
            record.body.validate_crossing(self, true)?;
        }
        let destination = record.header.redo_activates().cloned();
        Ok(Some(StagedProjectStep {
            forward: true,
            prepared,
            destination,
        }))
    }

    /// Apply a staged step's record, once the document it names is in front.
    ///
    /// `selected_model` is the model the reader has selected. What applying
    /// the record leaves for the application is added to `effects` as the
    /// record reaches it, so it stands even where the record then fails.
    pub fn apply_project_step(
        &mut self,
        staged: StagedProjectStep,
        selected_model: Option<&str>,
        effects: &mut HistoryEffects,
    ) -> Result<AppliedProjectStep, String> {
        let StagedProjectStep {
            forward, prepared, ..
        } = staged;
        let stack = if forward {
            &mut self.project_design_history.redo
        } else {
            &mut self.project_design_history.undo
        };
        let mut record = stack
            .pop()
            .expect("the guarded project transaction remains present");
        let cells_before = library_cell_keys(self);
        let applied = if let Some(prepared) = prepared {
            (record.body).apply_prepared_reference(self, prepared, forward)
        } else if forward {
            record.body.apply_after(self, selected_model, effects)
        } else {
            record.body.apply_before(self, selected_model, effects)
        };
        if let Err(why) = applied {
            // This one left everything as it was, so it can be taken later.
            if matches!(record.body, ProjectDesignBody::CopiedFiles(_)) {
                let history = &mut self.project_design_history;
                match forward {
                    true => history.redo.push(record),
                    false => history.undo.push(record),
                }
            }
            return Err(why);
        }
        Ok(AppliedProjectStep {
            forward,
            record,
            cells_before,
        })
    }

    /// Finish an applied step, once the application has done what applying
    /// it asked: an undone step's documents go back on their recorded sheets,
    /// the placements the catalog left stranded are repaired, and the record
    /// moves to the other stack. Returns the step's description.
    pub fn finish_project_step(&mut self, applied: AppliedProjectStep) -> Result<String, String> {
        let AppliedProjectStep {
            forward,
            mut record,
            cells_before,
        } = applied;
        record.body.include_reference_documents(&mut record.header);
        if !forward {
            for document in record.header.documents() {
                document.restore_recorded_sheets(self)?;
            }
        }
        self.restore_stranded_placements(std::mem::take(&mut record.stranded));
        record.stranded = self.repair_placements_stranded_since(&cells_before);
        if let ProjectDesignBody::LibraryOperation(operation) = &record.body {
            operation.restore_selection(self, forward);
        }
        record.header.restamp();
        let description = record.body.description().to_owned();
        let history = &mut self.project_design_history;
        let stack = if forward {
            &mut history.undo
        } else {
            &mut history.redo
        };
        record.stack_on(stack, forward);
        Ok(description)
    }

    /// Bring every drawing back into step with the cell catalog a history step
    /// just rewrote, and hand back what doing so cost them.
    ///
    /// A project transaction restores only the documents its record names. When
    /// applying it also takes a library cell away, placements of that cell in
    /// every other buffer keep the copy of the master's netlist identity they
    /// were placed with, and go on reading as resolved against a master that is
    /// no longer in the project — the one route by which a cell nothing can
    /// open still reaches a deck. The sweep therefore lives here, at the seam
    /// both directions pass through, rather than inside the one record type
    /// known to remove cells today.
    fn repair_placements_stranded_since(
        &mut self,
        cells_before: &BTreeSet<(String, String)>,
    ) -> Vec<StrandedPlacement> {
        let cells_after = library_cell_keys(self);
        let removed = cells_before
            .difference(&cells_after)
            .cloned()
            .collect::<Vec<_>>();
        if removed.is_empty() {
            return Vec::new();
        }
        // For the length of the repair the active drawing is a workspace
        // document like any other, so the sweep and the compensation it returns
        // describe the same design.
        self.workspace.save_active_schematic(&self.schematic);
        let stranded = placements_of_masters(&self.workspace.content, &removed);
        self.prune_workspace_after_history_removed_cells(&removed);
        stranded
    }

    /// Put back, on each placement of one of `masters` that the drawings of
    /// `saved` hold as well, the identity it has there: a master deleted
    /// since took it from every placement, and the master is back.
    pub fn restore_placements_from(
        &mut self,
        saved: &rspice_project::ProjectWorkspace,
        masters: &[(String, String)],
    ) {
        self.restore_stranded_placements(placements_of_masters(saved, masters));
    }

    /// Put back the master identities the opposite direction's repair cleared.
    ///
    /// Only onto the same object of the same document, only while it still
    /// names the same master, and only once that master is in the project
    /// again. Anything else is a drawing the reader has changed since, and a
    /// history step never overwrites that.
    fn restore_stranded_placements(&mut self, stranded: Vec<StrandedPlacement>) {
        if stranded.is_empty() {
            return;
        }
        let active = self.workspace.content.active_schematic_reference().key();
        for placement in &stranded {
            if self
                .library_manager
                .get_library(&placement.binding.library)
                .and_then(|library| library.get_cell(&placement.binding.cell))
                .is_none()
            {
                continue;
            }
            if let Some(mut schematic) = self.workspace.schematic_editor_mut(&placement.document) {
                restore_placement_binding(&mut schematic.editor, placement);
            }
            // The active drawing is a copy of its buffer, and a history step
            // must not reload it from the workspace: that would re-derive
            // connectivity and republish the browser selection while the
            // step's own restore is still in flight.
            if placement.document == active {
                restore_placement_binding(&mut self.schematic, placement);
            }
        }
    }

    /// Bring the document a history step is about to restore to the front.
    ///
    /// A step whose compensation names a background tab must never mutate it
    /// where the operator cannot see it, so the tab is activated first — at
    /// the occurrence it was opened at — and the console says so. A document
    /// that is no longer open is left to the step's own guards, which fail
    /// closed rather than reopening it.
    ///
    /// The swap moves buffers and derives nothing. Re-deriving connectivity
    /// here would rewrite the very content the step is about to compare its
    /// retained snapshot against; the step's own restore does that afterwards,
    /// once the design is the one it recorded.
    ///
    /// Returns whether the document was brought to the front: the editor then
    /// takes up its new active drawing, and the console says so.
    pub fn activate_history_document(&mut self, reference: &CellViewRef) -> bool {
        if self.workspace.content.active_view == *reference {
            return false;
        }
        let Some(view_type) = self
            .workspace
            .content
            .open_views
            .iter()
            .find(|open| open.reference == *reference)
            .map(|open| open.view_type)
        else {
            return false;
        };
        self.workspace.save_active_schematic(&self.schematic);
        self.workspace.activate_view(reference.clone(), view_type);
        let key = self.workspace.content.active_schematic_reference().key();
        if let Some(buffer) = self.workspace.clone_schematic_editor(&key) {
            self.schematic = buffer;
        }
        true
    }

    /// Take the cells a project-history step removed out of the workspace,
    /// all in one pass: the active drawing is revalidated once, however many
    /// cells the step took away.
    ///
    /// Three things the deletion command does are wrong at this seam, because
    /// the step is still in flight. Synchronizing the active drawing reconciles
    /// sheet membership — which can record a project transaction of its own —
    /// and republishes the active cell's generated symbol view; reloading it
    /// afterwards re-derives connectivity and republishes the browser
    /// selection; and re-deciding focus retires every tab whose cell view does
    /// not exist yet. All three rewrite the design the step's guards are stated
    /// against. Focus is the record's own business in any case: a symbol record
    /// is guarded against removing a cell any open view belongs to, and an
    /// extraction restores tabs, breadcrumbs and the active view itself. What
    /// is left is the part no record covers — the placements standing in
    /// drawings the record never named, the active one included.
    fn prune_workspace_after_history_removed_cells(&mut self, removed: &[(String, String)]) {
        self.drop_workspace_references_to_cells(removed);
        self.schematic
            .revalidate_instance_bindings(&self.library_manager);
    }
}

/// A history step that can be taken, staged before the document it restores
/// is brought to the front.
pub struct StagedProjectStep {
    forward: bool,
    prepared: Option<PreparedReferenceMutation>,
    destination: Option<CellViewRef>,
}

impl StagedProjectStep {
    /// The document the step restores, where that is not the active one.
    pub fn destination(&self) -> Option<&CellViewRef> {
        self.destination.as_ref()
    }
}

/// A history step whose record has been applied, still to be finished.
pub struct AppliedProjectStep {
    forward: bool,
    record: ProjectDesignRecord,
    cells_before: BTreeSet<(String, String)>,
}

/// What applying a history step leaves for the application, set as the step
/// reaches each.
#[derive(Debug, Default)]
pub struct HistoryEffects {
    /// The selected model left the selected model library.
    pub clear_selected_model: bool,
    /// A Verilog-A source was restored, so what it compiled to is void.
    pub void_veriloga_evidence: bool,
    /// A netlist of the project is kept in another file now: where it is
    /// open, it goes by that file.
    pub moved_decks: bool,
    /// The step restored the active document: the editor reloads it from
    /// the workspace.
    pub restore_active_schematic: bool,
}

impl ProjectDesignRecord {
    fn after_design_matches(&self, state: &Model) -> bool {
        self.body.after_design_matches(state)
    }

    fn before_design_matches(&self, state: &Model) -> bool {
        self.body.before_design_matches(state)
    }

    fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        self.body.validate_mutation(state, operation)
    }
}

impl ProjectDesignBody {
    fn prepare_reference_mutation(
        &self,
        state: &Model,
        forward: bool,
    ) -> Result<Option<PreparedReferenceMutation>, String> {
        match self {
            Self::ComponentRename(record) => record.prepare(state, forward).map(|prepared| {
                Some(PreparedReferenceMutation::ComponentRename(Box::new(
                    prepared,
                )))
            }),
            Self::DesignManagement(record) => {
                record.prepare_history(state, forward).map(|prepared| {
                    Some(PreparedReferenceMutation::DesignManagement(Box::new(
                        prepared,
                    )))
                })
            }
            _ => Ok(None),
        }
    }

    fn apply_prepared_reference(
        &mut self,
        state: &mut Model,
        prepared: PreparedReferenceMutation,
        forward: bool,
    ) -> Result<(), String> {
        match (self, prepared) {
            (
                Self::ComponentRename(record),
                PreparedReferenceMutation::ComponentRename(prepared),
            ) => {
                **record = prepared.publish(state, forward)?;
                Ok(())
            }
            (
                Self::DesignManagement(record),
                PreparedReferenceMutation::DesignManagement(history),
            ) => {
                if forward {
                    record.apply_after(state, *history)
                } else {
                    record.apply_before(state, *history)
                }
            }
            _ => unreachable!("reference history preparation retains its record kind"),
        }
    }

    /// The exact check a step makes when it is taken, beyond the one the
    /// Edit menu asks on every frame: only a library operation's is not the
    /// same check.
    fn validate_crossing(&self, state: &Model, forward: bool) -> Result<(), String> {
        match self {
            Self::LibraryOperation(record) => record.validate_crossing(state, forward),
            Self::LibraryReferenceEdit(record) => record.validate_crossing(state, forward),
            _ => Ok(()),
        }
    }

    fn include_reference_documents(&self, header: &mut RecordHeader) {
        let schematics = match self {
            Self::ComponentRename(record) => record.reference_schematics(),
            Self::DesignManagement(record) => &record.after_schematics,
            _ => return,
        };
        for key in schematics.keys() {
            header.include_reference_document(
                reference_preparation::reference_from_key(key)
                    .expect("prepared reference document key"),
            );
        }
    }

    fn after_design_matches(&self, state: &Model) -> bool {
        match self {
            Self::ComponentRename(record) => record.after_design_matches(state),
            Self::HierarchyExtraction(record) => record.after_design_matches(state),
            Self::DesignManagement(record) => record.after_design_matches(state),
            Self::LibraryOperation(record) => record.after_design_matches(state),
            Self::SymbolDefinition(record) => record.after_design_matches(state),
            Self::ModelDefinition(record) => record.after_design_matches(state),
            Self::ModelLibraries(record) => record.after_design_matches(state),
            Self::LibraryDevice(record) => record.after_design_matches(state),
            Self::CellParameters(record) => record.after_design_matches(state),
            Self::VerilogABuildSettings(record) => record.after_design_matches(state),
            Self::ConfigurationEdit(record) => record.after_design_matches(state),
            Self::ProjectPropertiesEdit(record) => record.after_design_matches(state),
            Self::LibraryReferenceEdit(record) => record.after_design_matches(state),
            Self::DesignPolicyEdit(record) => record.after_design_matches(state),
            Self::StimulusLibrary(record) => record.after_design_matches(state),
            Self::CopiedFiles(record) => record.after_design_matches(state),
        }
    }

    fn before_design_matches(&self, state: &Model) -> bool {
        match self {
            Self::ComponentRename(record) => record.before_design_matches(state),
            Self::HierarchyExtraction(record) => record.before_design_matches(state),
            Self::DesignManagement(record) => record.before_design_matches(state),
            Self::LibraryOperation(record) => record.before_design_matches(state),
            Self::SymbolDefinition(record) => record.before_design_matches(state),
            Self::ModelDefinition(record) => record.before_design_matches(state),
            Self::ModelLibraries(record) => record.before_design_matches(state),
            Self::LibraryDevice(record) => record.before_design_matches(state),
            Self::CellParameters(record) => record.before_design_matches(state),
            Self::VerilogABuildSettings(record) => record.before_design_matches(state),
            Self::ConfigurationEdit(record) => record.before_design_matches(state),
            Self::ProjectPropertiesEdit(record) => record.before_design_matches(state),
            Self::LibraryReferenceEdit(record) => record.before_design_matches(state),
            Self::DesignPolicyEdit(record) => record.before_design_matches(state),
            Self::StimulusLibrary(record) => record.before_design_matches(state),
            Self::CopiedFiles(record) => record.before_design_matches(state),
        }
    }

    fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        match self {
            Self::ComponentRename(record) => record.validate_mutation(state, operation),
            Self::HierarchyExtraction(record) => record.validate_mutation(state, operation),
            Self::DesignManagement(record) => record.validate_mutation(state, operation),
            Self::LibraryOperation(record) => record.validate_mutation(state, operation),
            Self::SymbolDefinition(record) => record.validate_mutation(state, operation),
            Self::ModelDefinition(record) => record.validate_mutation(state, operation),
            Self::ModelLibraries(record) => record.validate_mutation(state, operation),
            Self::LibraryDevice(record) => record.validate_mutation(state, operation),
            Self::CellParameters(record) => record.validate_mutation(state, operation),
            Self::VerilogABuildSettings(record) => record.validate_mutation(state, operation),
            Self::ConfigurationEdit(record) => record.validate_mutation(state, operation),
            Self::ProjectPropertiesEdit(record) => record.validate_mutation(state, operation),
            Self::LibraryReferenceEdit(record) => record.validate_mutation(state, operation),
            Self::DesignPolicyEdit(record) => record.validate_mutation(state, operation),
            Self::StimulusLibrary(record) => record.validate_mutation(state, operation),
            Self::CopiedFiles(record) => record.validate_mutation(state),
        }
    }

    fn description(&self) -> &str {
        match self {
            Self::ComponentRename(record) => &record.description,
            Self::HierarchyExtraction(record) => &record.description,
            Self::DesignManagement(record) => &record.description,
            Self::LibraryOperation(record) => &record.description,
            Self::SymbolDefinition(record) => &record.description,
            Self::ModelDefinition(record) => &record.description,
            Self::ModelLibraries(record) => &record.description,
            Self::LibraryDevice(record) => record.description(),
            Self::CellParameters(record) => record.description(),
            Self::VerilogABuildSettings(record) => &record.description,
            Self::ConfigurationEdit(record) => record.description(),
            Self::ProjectPropertiesEdit(record) => record.description(),
            Self::LibraryReferenceEdit(record) => record.description(),
            Self::DesignPolicyEdit(record) => record.description(),
            Self::StimulusLibrary(record) => record.description(),
            Self::CopiedFiles(record) => record.description(),
        }
    }

    fn apply_before(
        &mut self,
        state: &mut Model,
        selected_model: Option<&str>,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        match self {
            Self::HierarchyExtraction(record) => record.apply_before(state, effects),
            Self::ComponentRename(_) | Self::DesignManagement(_) => {
                unreachable!("reference history is prepared before applying")
            }
            Self::LibraryOperation(record) => record.apply(state, false, effects),
            Self::SymbolDefinition(record) => record.apply_before(state, selected_model, effects),
            Self::ModelDefinition(record) => record.apply_before(state, selected_model, effects),
            Self::ModelLibraries(record) => record.apply_before(state),
            Self::LibraryDevice(record) => record.apply_before(state),
            Self::CellParameters(record) => record.apply_before(state),
            Self::VerilogABuildSettings(record) => record.apply_before(state, effects),
            Self::ConfigurationEdit(record) => record.apply_before(state),
            Self::ProjectPropertiesEdit(record) => record.apply_before(state),
            Self::LibraryReferenceEdit(record) => record.apply_before(state),
            Self::DesignPolicyEdit(record) => record.apply_before(state),
            Self::StimulusLibrary(record) => record.apply_before(state),
            Self::CopiedFiles(record) => record.apply(state, false, selected_model, effects),
        }
    }

    fn apply_after(
        &mut self,
        state: &mut Model,
        selected_model: Option<&str>,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        match self {
            Self::HierarchyExtraction(record) => record.apply_after(state, effects),
            Self::ComponentRename(_) | Self::DesignManagement(_) => {
                unreachable!("reference history is prepared before applying")
            }
            Self::LibraryOperation(record) => record.apply(state, true, effects),
            Self::SymbolDefinition(record) => record.apply_after(state, selected_model, effects),
            Self::ModelDefinition(record) => record.apply_after(state, selected_model, effects),
            Self::ModelLibraries(record) => record.apply_after(state),
            Self::LibraryDevice(record) => record.apply_after(state),
            Self::CellParameters(record) => record.apply_after(state),
            Self::VerilogABuildSettings(record) => record.apply_after(state, effects),
            Self::ConfigurationEdit(record) => record.apply_after(state),
            Self::ProjectPropertiesEdit(record) => record.apply_after(state),
            Self::LibraryReferenceEdit(record) => record.apply_after(state),
            Self::DesignPolicyEdit(record) => record.apply_after(state),
            Self::StimulusLibrary(record) => record.apply_after(state),
            Self::CopiedFiles(record) => record.apply(state, true, selected_model, effects),
        }
    }
}

impl ModelLibrariesRecord {
    fn after_design_matches(&self, state: &Model) -> bool {
        model_library_snapshots_match(
            state.model_library_manager.catalog().libraries(),
            self.after.iter(),
        )
    }

    fn before_design_matches(&self, state: &Model) -> bool {
        model_library_snapshots_match(
            state.model_library_manager.catalog().libraries(),
            self.before.iter(),
        )
    }

    fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        if !state.project_open.is_open() {
            return Err(format!(
                "The change to the model files cannot be {operation} without an open project."
            ));
        }
        if state.safe_mode.project_read_only() {
            return Err(format!(
                "The change to the model files cannot be {operation} while the project is read-only."
            ));
        }
        Ok(())
    }

    fn apply_before(&mut self, state: &mut Model) -> Result<(), String> {
        if !self.after_design_matches(state) {
            return Err(
                "The model files changed since, so the change to them cannot be undone.".to_owned(),
            );
        }
        self.validate_mutation(state, "undone")?;
        replace_model_library_snapshot(state, self.before.to_vec())
    }

    fn apply_after(&mut self, state: &mut Model) -> Result<(), String> {
        if !self.before_design_matches(state) {
            return Err(
                "The model files changed since, so the change to them cannot be redone.".to_owned(),
            );
        }
        self.validate_mutation(state, "redone")?;
        replace_model_library_snapshot(state, self.after.to_vec())
    }
}

impl ModelDefinitionRecord {
    fn after_design_matches(&self, state: &Model) -> bool {
        model_library_semantics_match(
            state.model_library_manager.get_library(&self.library),
            self.after.as_ref(),
        )
    }

    fn before_design_matches(&self, state: &Model) -> bool {
        model_library_semantics_match(
            state.model_library_manager.get_library(&self.library),
            self.before.as_ref(),
        )
    }

    fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        if !state.project_open.is_open() {
            return Err(format!(
                "The model's edit cannot be {operation} without an open project."
            ));
        }
        if state.safe_mode.project_read_only() {
            return Err(format!(
                "The model's edit cannot be {operation} while the project is read-only."
            ));
        }
        Ok(())
    }

    fn apply_before(
        &mut self,
        state: &mut Model,
        selected_model: Option<&str>,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        if !self.after_design_matches(state) {
            return Err(format!(
                "The model '{}' changed since, so its edit cannot be undone.",
                self.model
            ));
        }
        self.validate_mutation(state, "undone")?;
        replace_model_library(
            state,
            &self.library,
            self.before.as_ref(),
            selected_model,
            effects,
        )
    }

    fn apply_after(
        &mut self,
        state: &mut Model,
        selected_model: Option<&str>,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        if !self.before_design_matches(state) {
            return Err(format!(
                "The model '{}' changed since, so its edit cannot be redone.",
                self.model
            ));
        }
        self.validate_mutation(state, "redone")?;
        replace_model_library(
            state,
            &self.library,
            self.after.as_ref(),
            selected_model,
            effects,
        )
    }
}

fn model_library_semantics_match(
    observed: Option<&ModelLibrary>,
    expected: Option<&ModelLibrary>,
) -> bool {
    model_library_sources_match(observed, expected)
        && observed.map(|library| &library.datasheets)
            == expected.map(|library| &library.datasheets)
}

/// Whether two states of a library read the same, in a run and on the page:
/// everything but the datasheet points the project keeps beside it.
fn model_library_sources_match(
    observed: Option<&ModelLibrary>,
    expected: Option<&ModelLibrary>,
) -> bool {
    match (observed, expected) {
        (None, None) => true,
        (Some(observed), Some(expected)) => {
            observed.name == expected.name
                && observed.pdk_name == expected.pdk_name
                && observed.technology_node == expected.technology_node
                && observed.root_path == expected.root_path
                && observed.source_authority == expected.source_authority
                && observed.source_closure == expected.source_closure
                && observed.source_contents == expected.source_contents
                && observed.source_edges == expected.source_edges
                && observed.models == expected.models
                && observed.model_definition_metadata == expected.model_definition_metadata
                && observed.corners == expected.corners
                && observed.declared_sections == expected.declared_sections
                && observed.version == expected.version
        }
        _ => false,
    }
}

fn model_library_snapshots_match<'a>(
    observed: impl IntoIterator<Item = &'a ModelLibrary>,
    expected: impl IntoIterator<Item = &'a ModelLibrary>,
) -> bool {
    let mut expected = expected.into_iter();
    observed.into_iter().all(|observed| {
        expected.next().is_some_and(|expected| {
            observed.name == expected.name
                && model_library_semantics_match(Some(observed), Some(expected))
        })
    }) && expected.next().is_none()
}

fn replace_model_library_snapshot(
    state: &mut Model,
    replacement: Vec<ModelLibrary>,
) -> Result<(), String> {
    let revision = state
        .workspace
        .content
        .project
        .next_revision()
        .map_err(|error| error.to_string())?;
    state
        .model_library_manager
        .replace_library_snapshot(replacement)?;
    state
        .workspace
        .content
        .project
        .advance_revision()
        .map_err(|error| error.to_string())?;
    debug_assert_eq!(state.workspace.content.project.revision(), revision);
    state.workspace.content.project_metadata_dirty = true;
    state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
    state.netlist_artifacts.current_generation_input_digest = None;
    Ok(())
}

/// Put `library_name` back as `replacement`, or take it out with none.
/// `selected_model` is the model the reader has selected; where the library
/// no longer holds it, `effects` asks for the selection to go.
fn replace_model_library(
    state: &mut Model,
    library_name: &str,
    replacement: Option<&ModelLibrary>,
    selected_model: Option<&str>,
    effects: &mut HistoryEffects,
) -> Result<(), String> {
    let revision = state
        .workspace
        .content
        .project
        .next_revision()
        .map_err(|error| error.to_string())?;
    let runs_alike = model_library_sources_match(
        state.model_library_manager.get_library(library_name),
        replacement,
    );
    match replacement {
        Some(replacement) => {
            state.model_library_manager.add_library(replacement.clone());
            if state.model_library_manager.selected_library.as_deref() == Some(library_name)
                && selected_model.is_some_and(|model| {
                    state
                        .model_library_manager
                        .get_library(library_name)
                        .is_none_or(|library| !library.models.contains_key(model))
                })
            {
                effects.clear_selected_model = true;
            }
        }
        None => {
            if state
                .model_library_manager
                .remove_library(library_name)
                .is_none()
            {
                return Err(format!(
                    "The project no longer has the model file '{library_name}'."
                ));
            }
            if state.model_library_manager.selected_library.as_deref() == Some(library_name) {
                state.model_library_manager.selected_library = None;
                effects.clear_selected_model = true;
            }
        }
    }
    state
        .workspace
        .content
        .project
        .advance_revision()
        .map_err(|error| error.to_string())?;
    debug_assert_eq!(state.workspace.content.project.revision(), revision);
    state.workspace.content.project_metadata_dirty = true;
    if !runs_alike {
        state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
        state.netlist_artifacts.current_generation_input_digest = None;
    }
    Ok(())
}

impl SymbolDefinitionRecord {
    fn after_design_matches(&self, state: &Model) -> bool {
        self.cell_matches(state, self.after.as_ref()) && self.model_file_matches(state, true)
    }

    fn before_design_matches(&self, state: &Model) -> bool {
        self.cell_matches(state, self.before.as_ref()) && self.model_file_matches(state, false)
    }

    fn cell_matches(&self, state: &Model, expected: Option<&Cell>) -> bool {
        cell_semantics_match(symbol_cell(state, &self.library, &self.cell), expected)
    }

    /// Whether the model file that came with the symbol is in the project as
    /// it came, or `there` is false and it is not in the project.
    fn model_file_matches(&self, state: &Model, there: bool) -> bool {
        self.model_file.as_ref().is_none_or(|file| {
            model_library_semantics_match(
                state.model_library_manager.get_library(&file.name),
                there.then_some(file),
            )
        })
    }

    /// Why the step cannot be `operation`: what of it changed since.
    fn changed_since(&self, cell_changed: bool, operation: &str) -> String {
        match &self.model_file {
            Some(file) if !cell_changed => format!(
                "The import of the symbol '{}/{}' cannot be {operation} because its model file \
                 '{}' changed since.",
                self.library, self.cell, file.name
            ),
            _ => format!(
                "Symbol definition cannot be {operation} because the cell '{}/{}' changed since.",
                self.library, self.cell
            ),
        }
    }

    fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        if !state.project_open.is_open() {
            return Err(format!(
                "Symbol definition cannot be {operation} without an open project."
            ));
        }
        if state.safe_mode.project_read_only() {
            return Err(format!(
                "Symbol definition cannot be {operation} while the project is read-only."
            ));
        }
        let library = state
            .library_manager
            .get_library(&self.library)
            .ok_or_else(|| format!("Library '{}' no longer exists.", self.library))?;
        if library.read_only {
            return Err(format!(
                "Symbol definition cannot be {operation} because library '{}' is read-only.",
                self.library
            ));
        }
        if self.before.is_none()
            && state.workspace.content.open_views.iter().any(|open| {
                open.reference.library.eq_ignore_ascii_case(&self.library)
                    && open.reference.cell.eq_ignore_ascii_case(&self.cell)
            })
        {
            return Err(format!(
                "Close {} first. The step that made this cell cannot be {operation} while the \
                 cell is open.",
                self.cell
            ));
        }
        Ok(())
    }

    fn apply_before(
        &mut self,
        state: &mut Model,
        selected_model: Option<&str>,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        if !self.after_design_matches(state) {
            let cell_changed = !self.cell_matches(state, self.after.as_ref());
            return Err(self.changed_since(cell_changed, "undone"));
        }
        self.validate_mutation(state, "undone")?;
        replace_symbol_cell(state, &self.library, &self.cell, self.before.as_ref())?;
        if let Some(file) = &self.model_file {
            replace_model_library(state, &file.name, None, selected_model, effects)?;
        }
        Ok(())
    }

    fn apply_after(
        &mut self,
        state: &mut Model,
        selected_model: Option<&str>,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        if !self.before_design_matches(state) {
            let cell_changed = !self.cell_matches(state, self.before.as_ref());
            return Err(self.changed_since(cell_changed, "redone"));
        }
        self.validate_mutation(state, "redone")?;
        if let Some(file) = &self.model_file {
            replace_model_library(state, &file.name, Some(file), selected_model, effects)?;
        }
        replace_symbol_cell(state, &self.library, &self.cell, self.after.as_ref())
    }
}

/// Every project cell the libraries hold, so a history step can be asked what
/// applying it took away. Read-only libraries are included: a placement does
/// not care who owns its master, only whether the master is there.
fn library_cell_keys(state: &Model) -> BTreeSet<(String, String)> {
    let mut keys = BTreeSet::new();
    for (_, library) in state.library_manager.libraries_by_key() {
        for cell in library.cells_sorted() {
            keys.insert((library.name.clone(), cell.name.clone()));
        }
    }
    keys
}

/// Put one recorded identity back on the placement it was taken from, while
/// that placement is still the same object naming the same master.
fn restore_placement_binding(schematic: &mut SchematicState, placement: &StrandedPlacement) {
    schematic.restore_placement_binding(placement.object, &placement.binding);
}

/// Every placement of one of `masters` in the drawings of `content`, with the
/// identity it carries there. In the open project that is the exact set the
/// sweep for those masters will clear.
fn placements_of_masters(
    content: &rspice_project::ProjectWorkspace,
    masters: &[(String, String)],
) -> Vec<StrandedPlacement> {
    let masters = masters
        .iter()
        .map(|(library, cell)| (library.as_str(), cell.as_str()))
        .collect::<HashSet<_>>();
    let mut stranded = Vec::new();
    for (document, schematic) in &content.schematic_buffers {
        for component in &schematic.document().components {
            if component.kind != ComponentType::CellInstance {
                continue;
            }
            let Some(binding) = component.library_cell.as_ref() else {
                continue;
            };
            if !masters.contains(&(binding.library.as_str(), binding.cell.as_str())) {
                continue;
            }
            stranded.push(StrandedPlacement {
                document: document.clone(),
                object: component.id,
                binding: binding.clone(),
            });
        }
    }
    stranded
}

fn symbol_cell<'a>(state: &'a Model, library: &str, cell: &str) -> Option<&'a Cell> {
    state
        .library_manager
        .get_library(library)
        .and_then(|library| library.get_cell(cell))
}

/// Whether two states of a cell are the same design, for every step that
/// changes one: what a save writes into a cell is no edit of it.
fn cell_semantics_match(left: Option<&Cell>, right: Option<&Cell>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => same_cell_content(left, right),
        _ => false,
    }
}

pub fn schematic_for_reference<'a>(
    state: &'a Model,
    reference: &CellViewRef,
) -> Option<crate::state::SchematicEditorRef<'a>> {
    if state.workspace.content.active_schematic_reference() == *reference {
        Some(state.schematic.editor_ref())
    } else {
        state.workspace.schematic_editor(&reference.key())
    }
}

fn replace_symbol_cell(
    state: &mut Model,
    library_name: &str,
    cell_name: &str,
    replacement: Option<&Cell>,
) -> Result<(), String> {
    let revision = state
        .workspace
        .content
        .project
        .next_revision()
        .map_err(|error| error.to_string())?;
    let mut library = state
        .library_manager
        .edit_library(library_name)
        .ok_or_else(|| format!("Library '{library_name}' no longer exists."))?;
    if library.library().read_only {
        return Err(format!("Library '{library_name}' is read-only."));
    }
    match replacement {
        Some(cell) => {
            library.add_cell(cell.clone());
        }
        None => {
            if !library.remove_cell(cell_name) {
                return Err(format!(
                    "Cell '{library_name}/{cell_name}' no longer exists."
                ));
            }
            if state.library_manager.selected_library.as_deref() == Some(library_name)
                && state.library_manager.selected_cell.as_deref() == Some(cell_name)
            {
                state.library_manager.selected_cell = None;
                state.library_manager.selected_view = None;
            }
        }
    }
    state
        .workspace
        .content
        .project
        .advance_revision()
        .map_err(|error| error.to_string())?;
    debug_assert_eq!(state.workspace.content.project.revision(), revision);
    state.workspace.content.project_metadata_dirty = true;
    state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
    Ok(())
}

impl DesignManagementRecord {
    fn after_design_matches(&self, state: &Model) -> bool {
        design_management_matches(&state.workspace.content.design_management, &self.after)
            && schematic_map_matches(state, &self.after_schematics)
            && self.references.matches(&state.workspace.content, false)
    }

    fn before_design_matches(&self, state: &Model) -> bool {
        design_management_matches(&state.workspace.content.design_management, &self.before)
            && schematic_map_matches(state, &self.before_schematics)
            && self.references.matches(&state.workspace.content, true)
    }

    fn validate_authority(&self, state: &Model, forward: bool) -> Result<(), String> {
        let operation = if forward { "redone" } else { "undone" };
        if !state.project_open.is_open() {
            return Err(format!(
                "Design management cannot be {operation} without an open project."
            ));
        }
        if document_read_only(state, &self.owner) {
            return Err(format!(
                "Design management cannot be {operation} while '{}' is read-only.",
                self.owner.display_path()
            ));
        }
        for key in self.before_schematics.keys() {
            let reference = reference_preparation::reference_from_key(key)?;
            let source = schematic_for_reference(state, &reference)
                .ok_or_else(|| format!("Reference document '{key}' is unavailable."))?;
            reference_preparation::validate_reference_document(state, key, source)?;
        }
        self.references.prepare(&state.workspace.content, forward)?;
        let current = &state.workspace.content.design_management;
        let mut prepared_catalog = current.clone();
        prepared_catalog
            .publish_reviewed_candidate(
                current.revision(),
                if forward { &self.after } else { &self.before }.clone(),
            )
            .map_err(|error| error.to_string())?;
        state
            .workspace
            .content
            .project
            .revision()
            .next()
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn prepare_history(
        &self,
        state: &Model,
        forward: bool,
    ) -> Result<reference_preparation::PreparedReferenceHistory, String> {
        self.validate_authority(state, forward)?;
        state.prepare_reference_history(&self.before_schematics, &self.after_schematics, forward)
    }

    fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        self.validate_authority(state, operation != "undone")
    }

    fn apply_before(
        &mut self,
        state: &mut Model,
        history: reference_preparation::PreparedReferenceHistory,
    ) -> Result<(), String> {
        state
            .workspace
            .content
            .replace_design_management(self.before.clone())
            .map_err(|error| error.to_string())?;
        apply_schematic_map(state, &history.before, false)?;
        history.references.publish(&mut state.workspace.content);
        self.before_schematics = history.before;
        self.after_schematics = history.after;
        self.references = history.changes;
        state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
        Ok(())
    }

    fn apply_after(
        &mut self,
        state: &mut Model,
        history: reference_preparation::PreparedReferenceHistory,
    ) -> Result<(), String> {
        state
            .workspace
            .content
            .replace_design_management(self.after.clone())
            .map_err(|error| error.to_string())?;
        apply_schematic_map(state, &history.after, false)?;
        history.references.publish(&mut state.workspace.content);
        self.before_schematics = history.before;
        self.after_schematics = history.after;
        self.references = history.changes;
        state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
        Ok(())
    }
}

/// Whether each drawing `expected` names holds the design recorded for it.
/// The wire-to-pin connections are no part of the design: they are rebuilt
/// whenever a drawing is opened.
fn schematic_map_matches(state: &Model, expected: &BTreeMap<String, KeptDrawing>) -> bool {
    let active_key = state.workspace.content.active_schematic_reference().key();
    expected.iter().all(|(key, snapshot)| {
        if key.eq_ignore_ascii_case(&active_key) {
            snapshot.is_equal_document(state.schematic.document())
        } else {
            state
                .workspace
                .content
                .schematic_buffers
                .iter()
                .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
                .is_some_and(|(_, schematic)| snapshot.is_equal_document(schematic.document()))
        }
    })
}

fn apply_schematic_map(
    state: &mut Model,
    drawings: &BTreeMap<String, KeptDrawing>,
    preserve_selection: bool,
) -> Result<(), String> {
    let active_key = state.workspace.content.active_schematic_reference().key();
    for (key, drawing) in drawings {
        let snapshot = &drawing.snapshot();
        if key.eq_ignore_ascii_case(&active_key) {
            let selection =
                preserve_selection.then(|| state.schematic.session.editor.selection.clone());
            state.schematic.apply_snapshot(snapshot);
            if let Some(selection) = selection {
                state.schematic.session.editor.selection = selection;
            }
            state
                .workspace
                .insert_schematic_editor(active_key.clone(), state.schematic.clone());
            continue;
        }
        let Some(existing_key) = state
            .workspace
            .content
            .schematic_buffers
            .keys()
            .find(|candidate| candidate.eq_ignore_ascii_case(key))
            .cloned()
        else {
            return Err(format!(
                "Design management cannot restore schematic '{key}' because it is no longer open."
            ));
        };
        let mut stored = state
            .workspace
            .schematic_editor_mut(&existing_key)
            .expect("the retained schematic key remains present");
        let schematic = &mut stored.editor;
        let selection = preserve_selection.then(|| schematic.session.editor.selection.clone());
        schematic.apply_snapshot(snapshot);
        if let Some(selection) = selection {
            schematic.session.editor.selection = selection;
        }
    }
    for open in &mut state.workspace.content.open_views {
        if drawings
            .keys()
            .any(|key| key.eq_ignore_ascii_case(&open.reference.key()))
        {
            open.dirty = true;
        }
    }
    Ok(())
}

/// Whether two catalogs hold the same design. How many times a sheet catalog
/// was published is not part of it: membership is republished as objects come
/// and go, and an undo that takes an object away again leaves the catalog as
/// it was.
pub fn design_management_semantics_match(
    left: &DesignManagementCatalog,
    right: &DesignManagementCatalog,
) -> bool {
    matches!(
        (
            left.content_digest_across_revisions(),
            right.content_digest_across_revisions(),
        ),
        (Ok(left), Ok(right)) if left == right
    )
}

/// Whether two catalogs hold the same sheets and the same project settings:
/// everything a design-management step replaces.
fn design_management_matches(
    left: &DesignManagementCatalog,
    right: &DesignManagementCatalog,
) -> bool {
    left.drawing_sheet_settings() == right.drawing_sheet_settings()
        && design_management_semantics_match(left, right)
}

fn schematic_read_only(state: &Model, reference: &CellViewRef) -> bool {
    if state.workspace.content.active_schematic_reference() == *reference {
        state.schematic.session.read_only
    } else {
        state
            .workspace
            .schematic_editor(&reference.key())
            .is_some_and(|schematic| schematic.read_only())
    }
}

impl Model {
    /// Why the drawing `reference` cannot be changed at all, as a sentence,
    /// whether or not it is the one in the editor: no project is open, or
    /// the project, its library or the drawing is read-only.
    #[must_use]
    pub fn drawing_read_only_refusal(&self, reference: &CellViewRef) -> Option<String> {
        let cell = &reference.cell;
        if !self.project_open.is_open() {
            return Some("No project is open.".to_owned());
        }
        if let Some(refusal) = self.live_session_refusal(reference) {
            return Some(refusal);
        }
        if self.project_keeps_read_only(reference) {
            return Some("The project is open read-only.".to_owned());
        }
        if self
            .library_manager
            .get_library(&reference.library)
            .is_some_and(|library| library.read_only)
        {
            return Some(format!(
                "{cell} is in {}, which is a read-only library.",
                reference.library
            ));
        }
        document_read_only(self, reference).then(|| format!("{cell} is open read-only."))
    }

    /// Why the components of the drawing `reference` cannot be changed now,
    /// as a sentence: it cannot be changed at all, or an edit of it is under
    /// way.
    #[must_use]
    pub fn drawing_edit_refusal(&self, reference: &CellViewRef) -> Option<String> {
        if let Some(refusal) = self.drawing_read_only_refusal(reference) {
            return Some(refusal);
        }
        let cell = &reference.cell;
        let in_editor = self.workspace.content.active_schematic_reference() == *reference;
        (in_editor && self.canvas_gesture_in_progress())
            .then(|| format!("Finish or cancel the edit under way in {cell} first."))
    }
}

/// Whether the document `reference` names refuses writes.
///
/// The owners of that refusal are the same ones the active-document gate
/// consults — safe mode, a live session, a read-only hierarchy reference, a
/// read-only library master — asked about the document a record owns rather
/// than the
/// one in front of the operator. A record must fail closed on its own
/// document, and must not fail on someone else's.
fn document_read_only(state: &Model, reference: &CellViewRef) -> bool {
    state.project_keeps_read_only(reference)
        || state
            .workspace
            .content
            .open_views
            .iter()
            .any(|open| open.reference == *reference && open.read_only_reference)
        || state
            .library_manager
            .get_library(&reference.library)
            .is_some_and(|library| library.read_only)
        || schematic_read_only(state, reference)
}
