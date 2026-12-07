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

mod compensation;
mod component_rename;
mod configuration_edit;
mod design_policy_edit;
mod hierarchy_extraction;
mod instance_removal;
mod library_operation;
mod library_reference_edit;
mod project_properties_edit;
mod reference_preparation;
mod renumber;
mod setup_rename;
mod simulation_setup;
mod stimulus_readoption;
mod test_catalog;
mod veriloga_build;

pub use hierarchy_extraction::validate_hierarchy_target_unreferenced;
#[cfg(any(test, feature = "test-support"))]
pub use library_operation::DRAWINGS_TAKEN;
pub use library_operation::LibraryOperationStart;
pub use renumber::RenumberExtent;
pub use simulation_setup::{SetupParts, SetupSnapshot};
pub use veriloga_build::{VerilogABuildSettingsHistoryEntry, VerilogAModuleBinding};

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::state::workspace::{ReferenceChanges, SchematicReferenceTransaction};
use compensation::{DocumentCompensation, RecordHeader};

use crate::product::ObjectRevision;
use crate::state::model_library::{ModelLibrary, ModelSourceAuthority, ProjectModelCommit};
use crate::state::{
    Cell, CellViewRef, ComponentType, DesignManagementCatalog, LibraryCellInstance, LibraryManager,
    ModelLibraryManager, OpenCellView, SchematicSnapshot, SchematicState, SymbolDocument,
    UndoSequence, ViewType,
};
use rspice_design::symbol::generated::GENERATED_SYMBOL_VIEW;

use crate::workbench::app_state::model::Model;

const MAX_PROJECT_DESIGN_STEPS: usize = 32;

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
    ModelResolutions(Box<ModelResolutionRecordsRecord>),
    VerilogABuildSettings(Box<veriloga_build::VerilogABuildSettingsRecord>),
    ConfigurationEdit(Box<configuration_edit::ConfigurationEditRecord>),
    ProjectPropertiesEdit(Box<project_properties_edit::ProjectPropertiesEditRecord>),
    LibraryReferenceEdit(Box<library_reference_edit::LibraryReferenceEditRecord>),
    DesignPolicyEdit(Box<design_policy_edit::DesignPolicyEditRecord>),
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
    before_parent: SchematicSnapshot,
    after_parent: SchematicSnapshot,
    child: SchematicSnapshot,
    child_template: SchematicState,
    target_cell: Cell,
    pub open_views_before: Vec<OpenCellView>,
    hierarchy_stack_before: Vec<CellViewRef>,
    hierarchy_instances_before: Vec<String>,
    pub open_views_after: Vec<OpenCellView>,
    hierarchy_stack_after: Vec<CellViewRef>,
    hierarchy_instances_after: Vec<String>,
}

/// One guarded, project-scoped design-management transaction. The catalogs
/// are immutable before/after values; logical project revisions are guards,
/// not values to restore, so undo and redo each advance revision monotonically.
#[derive(Debug, Clone)]
pub struct DesignManagementRecord {
    description: String,
    owner: CellViewRef,
    before: DesignManagementCatalog,
    after: DesignManagementCatalog,
    before_schematics: BTreeMap<String, SchematicSnapshot>,
    after_schematics: BTreeMap<String, SchematicSnapshot>,
    references: ReferenceChanges,
    before_project_revision: ObjectRevision,
    undo_guard_revision: ObjectRevision,
    redo_guard_revision: Option<ObjectRevision>,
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
    undo_guard_revision: ObjectRevision,
    redo_guard_revision: Option<ObjectRevision>,
    fixture: Option<SymbolDefinitionFixtureRecord>,
}

#[derive(Debug, Clone)]
struct SymbolDefinitionFixtureRecord {
    reference: CellViewRef,
    before: Option<SchematicState>,
    after: Option<SchematicState>,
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
    undo_guard_revision: ObjectRevision,
    redo_guard_revision: Option<ObjectRevision>,
}

/// One guarded replacement of the complete loaded model-library set.
#[derive(Debug, Clone)]
pub struct ModelLibrariesRecord {
    description: String,
    before: Vec<ModelLibrary>,
    after: Vec<ModelLibrary>,
    undo_guard_revision: ObjectRevision,
    redo_guard_revision: Option<ObjectRevision>,
}

#[derive(Debug, Clone)]
pub struct ModelResolutionRecordsRecord {
    description: String,
    before: Vec<crate::state::model_library::ModelResolutionRecord>,
    after: Vec<crate::state::model_library::ModelResolutionRecord>,
    undo_guard_revision: ObjectRevision,
    redo_guard_revision: Option<ObjectRevision>,
}

/// Optional real schematic-buffer delta published together with a symbol
/// definition. Create Symbol uses this for its generated simulation fixture;
/// import and parameter-form edits pass `None`.
#[derive(Debug, Clone)]
pub struct SymbolDefinitionFixtureDelta {
    pub reference: CellViewRef,
    pub before: Option<SchematicState>,
    pub after: Option<SchematicState>,
}

pub(crate) struct SymbolDefinitionHistoryEntry {
    pub(crate) description: String,
    pub(crate) library: String,
    pub(crate) cell: String,
    pub(crate) before: Option<Cell>,
    pub(crate) after: Option<Cell>,
    pub(crate) committed_revision: ObjectRevision,
    fixture: Option<SymbolDefinitionFixtureRecord>,
}

fn require_unchanged_valid_model_resolution_ledger(
    state: &Model,
    candidate: &ModelLibraryManager,
    transaction: &str,
) -> Result<(), String> {
    let expected = state.model_library_manager.owned_model_resolution_records();
    if candidate.owned_model_resolution_records() != expected {
        return Err(format!(
            "{transaction} cannot change model provider decisions; publish that ledger as a separate guarded transaction"
        ));
    }
    let mut validated = candidate.clone();
    validated
        .restore_model_resolution_records(expected)
        .map_err(|error| {
            format!(
                "{transaction} would invalidate an existing model provider decision: {error}. Clear or replace that decision first"
            )
        })
}

/// Publish an already validated model-manager candidate at the project
/// revision boundary and add one guarded global undo step.
pub(crate) fn publish_model_definition_candidate(
    state: &mut Model,
    mut candidate: ModelLibraryManager,
    commit: ProjectModelCommit,
    description: impl Into<String>,
) -> Result<ObjectRevision, String> {
    if !state.project_open.is_open() {
        return Err("Model definitions require an open project.".to_owned());
    }
    if state.safe_mode.project_read_only() {
        return Err("Model definitions cannot change while the project is read-only.".to_owned());
    }
    let observed = state
        .model_library_manager
        .get_library(&commit.library_name);
    if !model_library_semantics_match(observed, commit.before.as_ref()) {
        return Err(format!(
            "Model library '{}' changed before the candidate could be published.",
            commit.library_name
        ));
    }
    let candidate_library = candidate.get_library(&commit.library_name).ok_or_else(|| {
        format!(
            "Candidate model library '{}' is unavailable.",
            commit.library_name
        )
    })?;
    if !model_library_semantics_match(Some(candidate_library), Some(&commit.after)) {
        return Err("Candidate model manager does not contain the validated commit.".to_owned());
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
            "Candidate model manager changes libraries outside '{}'",
            commit.library_name
        ));
    }
    require_unchanged_valid_model_resolution_ledger(
        state,
        &candidate,
        "The model-definition transaction",
    )?;
    if !matches!(
        commit.after.source_authority,
        ModelSourceAuthority::ProjectOwned { .. }
    ) {
        return Err("Only project-owned model definitions can be published.".to_owned());
    }
    if model_library_semantics_match(commit.before.as_ref(), Some(&commit.after)) {
        return Err("The model definition has no changes to publish.".to_owned());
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
    candidate.invalidate_model_validation_receipt();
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
        undo_guard_revision: committed_revision,
        redo_guard_revision: None,
    });
    Ok(committed_revision)
}

/// Publish one validated model-library attach, detach, or refresh as a guarded
/// project transaction. Unlike a model-definition edit, the affected library
/// may be externally sourced; its authenticated retained bytes and authority
/// still participate in undo conflict checks and execution invalidation.
pub fn publish_model_library_candidate(
    state: &mut Model,
    mut candidate: ModelLibraryManager,
    library_name: &str,
    description: impl Into<String>,
) -> Result<ObjectRevision, String> {
    if !state.project_open.is_open() {
        return Err("Model libraries require an open project.".to_owned());
    }
    if state.safe_mode.project_read_only() {
        return Err("Model libraries cannot change while the project is read-only.".to_owned());
    }
    let before = state
        .model_library_manager
        .get_library(library_name)
        .cloned();
    let after = candidate.get_library(library_name).cloned();
    if model_library_semantics_match(before.as_ref(), after.as_ref()) {
        return Err("The model-library transaction has no changes to publish.".to_owned());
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
            "Candidate model manager changes libraries outside '{library_name}'"
        ));
    }
    require_unchanged_valid_model_resolution_ledger(
        state,
        &candidate,
        "The model-library transaction",
    )?;
    let committed_revision = state
        .workspace
        .content
        .project
        .advance_revision()
        .map_err(|error| error.to_string())?;
    candidate.invalidate_model_validation_receipt();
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
        undo_guard_revision: committed_revision,
        redo_guard_revision: None,
    });
    Ok(committed_revision)
}

/// Publish one validated multi-library replacement as a single project
/// revision and one guarded global Undo step.
pub fn publish_model_library_set_candidate(
    state: &mut Model,
    mut candidate: ModelLibraryManager,
    description: impl Into<String>,
) -> Result<Option<ObjectRevision>, String> {
    if !state.project_open.is_open() {
        return Err("Model libraries require an open project.".to_owned());
    }
    if state.safe_mode.project_read_only() {
        return Err("Model libraries cannot change while the project is read-only.".to_owned());
    }
    let before = state.model_library_manager.library_snapshot();
    let after = candidate.library_snapshot();
    require_unchanged_valid_model_resolution_ledger(
        state,
        &candidate,
        "The model-library-set transaction",
    )?;
    if model_library_snapshots_match(&before, &after) {
        return Ok(None);
    }
    let committed_revision = state
        .workspace
        .content
        .project
        .advance_revision()
        .map_err(|error| error.to_string())?;
    candidate.invalidate_model_validation_receipt();
    state.model_library_manager = candidate;
    state.workspace.content.project_metadata_dirty = true;
    state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
    state.netlist_artifacts.current_generation_input_digest = None;
    state.record_model_libraries_transaction(ModelLibrariesRecord {
        description: description.into(),
        before,
        after,
        undo_guard_revision: committed_revision,
        redo_guard_revision: None,
    });
    Ok(Some(committed_revision))
}

/// Publish source-qualified contested-definition decisions as one guarded
/// project transaction. The loaded libraries must remain byte-for-byte the
/// same; only the durable provider ledger may change.
pub fn publish_model_resolution_candidate(
    state: &mut Model,
    mut candidate: ModelLibraryManager,
    description: impl Into<String>,
) -> Result<ObjectRevision, String> {
    if !state.project_open.is_open() {
        return Err("Model provider decisions require an open project.".to_owned());
    }
    if state.safe_mode.project_read_only() {
        return Err(
            "Model provider decisions cannot change while the project is read-only.".to_owned(),
        );
    }
    let before_libraries = state.model_library_manager.library_snapshot();
    let after_libraries = candidate.library_snapshot();
    if !model_library_snapshots_match(&before_libraries, &after_libraries) {
        return Err("A provider-decision candidate cannot change model libraries.".to_owned());
    }
    let before = state.model_library_manager.owned_model_resolution_records();
    let after = candidate.owned_model_resolution_records();
    if before == after {
        return Err("The model provider decision has no changes to publish.".to_owned());
    }
    // Re-run record/catalog validation at the publication boundary.
    let mut validated = candidate.clone();
    validated.restore_model_resolution_records(after.clone())?;
    let committed_revision = state
        .workspace
        .content
        .project
        .advance_revision()
        .map_err(|error| error.to_string())?;
    candidate.invalidate_model_validation_receipt();
    state.model_library_manager = candidate;
    state.workspace.content.project_metadata_dirty = true;
    state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
    state.netlist_artifacts.current_generation_input_digest = None;
    state.record_model_resolution_transaction(ModelResolutionRecordsRecord {
        description: description.into(),
        before,
        after,
        undo_guard_revision: committed_revision,
        redo_guard_revision: None,
    });
    Ok(committed_revision)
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
    publish_symbol_definition_candidate_with_fixture(
        state,
        candidate,
        library_name,
        cell_name,
        description,
        None,
    )
}

pub fn publish_symbol_definition_candidate_with_fixture(
    state: &mut Model,
    candidate: LibraryManager,
    library_name: &str,
    cell_name: &str,
    description: impl Into<String>,
    fixture: Option<SymbolDefinitionFixtureDelta>,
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
    let candidate_library = candidate
        .get_library(library_name)
        .ok_or_else(|| format!("Candidate library '{library_name}' is unavailable."))?;
    if candidate_library.read_only {
        return Err(format!("Candidate library '{library_name}' is read-only."));
    }

    let before = source_library.get_cell(cell_name).cloned();
    let after = candidate_library.get_cell(cell_name).cloned();
    if after.is_none() {
        return Err(format!(
            "Candidate symbol cell '{library_name}/{cell_name}' is unavailable."
        ));
    }
    if cell_semantics_match(before.as_ref(), after.as_ref())
        && fixture.as_ref().is_none_or(|fixture| {
            schematic_option_matches(fixture.before.as_ref(), fixture.after.as_ref())
        })
    {
        return Err("The symbol definition has no changes to publish.".to_owned());
    }
    if let Some(fixture) = fixture.as_ref() {
        if !fixture.reference.library.eq_ignore_ascii_case(library_name)
            || !fixture.reference.cell.eq_ignore_ascii_case(cell_name)
        {
            return Err(
                "The generated fixture must belong to the published symbol cell.".to_owned(),
            );
        }
        let observed = schematic_for_reference(state, &fixture.reference);
        if !schematic_option_matches(observed, fixture.before.as_ref()) {
            return Err(
                "The generated fixture target changed before symbol publication.".to_owned(),
            );
        }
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
    if let Some(fixture) = fixture.as_ref() {
        apply_symbol_fixture(state, &fixture.reference, fixture.after.as_ref());
    }
    // Every placed instance draws the cell as it now stands: kept pins keep
    // their wires, a new pin is unconnected, a pin that went leaves its wire.
    if let Some((symbol, redrawn)) = drawn_symbol(after.as_ref(), library_name, cell_name) {
        let drawn = drawn_symbol(before.as_ref(), library_name, cell_name);
        state.carry_placed_instances(
            &symbol,
            drawn.as_ref().map(|(_, drawn)| drawn),
            Some(&redrawn),
            &BTreeMap::new(),
            None,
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
        committed_revision,
        fixture: fixture.map(|fixture| SymbolDefinitionFixtureRecord {
            reference: fixture.reference,
            before: fixture.before,
            after: fixture.after,
        }),
    });
    Ok(committed_revision)
}

/// The symbol an instance of `cell` draws, and the view that holds it: the
/// one named for symbols, else the first symbol view, as the resolver reads.
fn drawn_symbol(
    cell: Option<&Cell>,
    library: &str,
    cell_name: &str,
) -> Option<(CellViewRef, SymbolDocument)> {
    let cell = cell?;
    let view = cell
        .get_view(GENERATED_SYMBOL_VIEW)
        .filter(|view| view.view_type == ViewType::Symbol)
        .or_else(|| {
            cell.views_sorted()
                .into_iter()
                .find(|view| view.view_type == ViewType::Symbol)
        })?;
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
    pub committed_revision: ObjectRevision,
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
    pub hierarchy_stack_before: Vec<CellViewRef>,
    pub hierarchy_instances_before: Vec<String>,
    pub open_views_after: Vec<OpenCellView>,
    pub hierarchy_stack_after: Vec<CellViewRef>,
    pub hierarchy_instances_after: Vec<String>,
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

    pub fn clear_project_design_history(&mut self) {
        self.project_design_history = ProjectDesignHistory::default();
    }

    /// Push one freshly committed transaction, stamped into the global order
    /// by its header, and retire the redo stack the way any new step does.
    fn push_project_record(&mut self, header: RecordHeader, body: ProjectDesignBody) {
        self.project_design_history.committed = Some(header.sequence());
        self.project_design_history.undo.push(ProjectDesignRecord {
            header,
            body,
            stranded: Vec::new(),
        });
        if self.project_design_history.undo.len() > MAX_PROJECT_DESIGN_STEPS {
            self.project_design_history.undo.remove(0);
        }
        self.project_design_history.redo.clear();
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
        self.push_project_record(
            header,
            ProjectDesignBody::HierarchyExtraction(Box::new(HierarchyExtractionRecord {
                description: "create hierarchical cell".to_owned(),
                parent_ref: entry.parent_ref,
                target_schematic_ref: entry.target_schematic_ref,
                target_open_ref: entry.target_open_ref,
                before_parent: SchematicSnapshot::capture(entry.before_parent.document()),
                after_parent: SchematicSnapshot::capture(entry.after_parent.document()),
                child: SchematicSnapshot::capture(entry.child.document()),
                child_template: entry.child,
                target_cell: entry.target_cell,
                open_views_before: entry.open_views_before,
                hierarchy_stack_before: entry.hierarchy_stack_before,
                hierarchy_instances_before: entry.hierarchy_instances_before,
                open_views_after: entry.open_views_after,
                hierarchy_stack_after: entry.hierarchy_stack_after,
                hierarchy_instances_after: entry.hierarchy_instances_after,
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
        self.push_project_record(
            header,
            ProjectDesignBody::DesignManagement(Box::new(DesignManagementRecord {
                description: entry.description,
                owner: entry.owner,
                before: entry.before,
                after: entry.after,
                before_schematics: capture_schematic_map(entry.before_schematics),
                after_schematics: capture_schematic_map(entry.after_schematics),
                references: entry.references,
                before_project_revision: ObjectRevision::new(entry.committed_revision.get() - 1)
                    .expect("design-management publication advances the project revision once"),
                undo_guard_revision: entry.committed_revision,
                redo_guard_revision: None,
            })),
        );
    }

    /// Carry the project steps recorded before a save over the revision the
    /// save published, when that save only gave an untitled project its path.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn carry_project_history_over_save_descriptor(
        &mut self,
        published: &crate::state::ProjectDescriptor,
    ) {
        let Some(path) = &published.path else {
            return;
        };
        let before = self.workspace.content.project.revision();
        if before == published.revision() {
            return;
        }
        let mut expected = self.workspace.content.project.clone();
        expected.set_path(path.clone());
        // A first save can name an untitled project. Only that exact descriptor
        // transition may carry the guards forward; delayed saves or unrelated
        // descriptor changes must not acquire authority over newer edits.
        if matches!(
            (serde_json::to_value(&expected), serde_json::to_value(published)),
            (Ok(expected), Ok(published)) if expected == published
        ) {
            self.carry_design_management_history_revision(before, published.revision());
        }
    }

    /// Carry the design-management steps that name `previous` over to
    /// `replacement`. Unrelated external revision changes still fail their
    /// guards; they never call this history-only operation.
    fn carry_design_management_history_revision(
        &mut self,
        previous: ObjectRevision,
        replacement: ObjectRevision,
    ) {
        if previous == replacement {
            return;
        }
        for record in self
            .project_design_history
            .undo
            .iter_mut()
            .chain(&mut self.project_design_history.redo)
        {
            if let ProjectDesignBody::DesignManagement(record) = &mut record.body {
                for revision in [
                    &mut record.before_project_revision,
                    &mut record.undo_guard_revision,
                ] {
                    if *revision == previous {
                        *revision = replacement;
                    }
                }
                if record.redo_guard_revision == Some(previous) {
                    record.redo_guard_revision = Some(replacement);
                }
            }
        }
    }

    /// Carry the project steps recorded before a sheet-membership update over
    /// the revision it published.
    ///
    /// Membership follows the drawing: a sync gives objects drawn since then
    /// the active sheet, and one after an undo takes away the membership of
    /// the objects the undo removed. Neither is a step of its own, so neither
    /// may leave the steps before it unable to undo. Each still has to find
    /// the catalog it restores, membership included, and the drawings it
    /// names exactly as it left them.
    pub fn carry_project_history_over_sheet_membership(
        &mut self,
        previous: ObjectRevision,
        published: ObjectRevision,
    ) {
        self.carry_design_management_history_revision(previous, published);
    }

    /// Carry the project steps recorded before a library operation, an undo
    /// or redo of one, or a publication over the revision it published.
    ///
    /// A step that names the revision it left refuses once anything else
    /// advances the project. A library operation is a step of its own, and
    /// Undo crosses the steps in order, so each still finds the design it
    /// left; a publication changes no design at all. Neither may leave the
    /// steps before it unable to undo.
    pub fn carry_project_history_over_revision(
        &mut self,
        previous: ObjectRevision,
        published: ObjectRevision,
    ) {
        if previous == published {
            return;
        }
        self.carry_design_management_history_revision(previous, published);
        let carry = |undo: &mut ObjectRevision, redo: &mut Option<ObjectRevision>| {
            if *undo == previous {
                *undo = published;
            }
            if *redo == Some(previous) {
                *redo = Some(published);
            }
        };
        let history = &mut self.project_design_history;
        for record in history.undo.iter_mut().chain(&mut history.redo) {
            match &mut record.body {
                ProjectDesignBody::SymbolDefinition(record) => {
                    carry(
                        &mut record.undo_guard_revision,
                        &mut record.redo_guard_revision,
                    );
                }
                ProjectDesignBody::ModelDefinition(record) => {
                    carry(
                        &mut record.undo_guard_revision,
                        &mut record.redo_guard_revision,
                    );
                }
                ProjectDesignBody::ModelLibraries(record) => {
                    carry(
                        &mut record.undo_guard_revision,
                        &mut record.redo_guard_revision,
                    );
                }
                ProjectDesignBody::ModelResolutions(record) => {
                    carry(
                        &mut record.undo_guard_revision,
                        &mut record.redo_guard_revision,
                    );
                }
                _ => {}
            }
        }
    }

    pub(crate) fn record_symbol_definition_transaction(
        &mut self,
        entry: SymbolDefinitionHistoryEntry,
    ) {
        if cell_semantics_match(entry.before.as_ref(), entry.after.as_ref())
            && entry.fixture.as_ref().is_none_or(|fixture| {
                schematic_option_matches(fixture.before.as_ref(), fixture.after.as_ref())
            })
        {
            return;
        }
        // A published symbol definition owns a library cell, not a tab, so it
        // names only the generated fixture it may have written and never
        // moves the operator.
        let header = RecordHeader::committed(
            entry
                .fixture
                .as_ref()
                .map(|fixture| DocumentCompensation::naming(fixture.reference.clone()))
                .into_iter()
                .collect(),
            None,
            None,
        );
        self.push_project_record(
            header,
            ProjectDesignBody::SymbolDefinition(Box::new(SymbolDefinitionRecord {
                description: entry.description,
                library: entry.library,
                cell: entry.cell,
                before: entry.before,
                after: entry.after,
                undo_guard_revision: entry.committed_revision,
                redo_guard_revision: None,
                fixture: entry.fixture,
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
        if model_library_snapshots_match(&record.before, &record.after) {
            return;
        }
        self.push_project_record(
            RecordHeader::project_only(),
            ProjectDesignBody::ModelLibraries(Box::new(record)),
        );
    }

    fn record_model_resolution_transaction(&mut self, record: ModelResolutionRecordsRecord) {
        if record.before == record.after {
            return;
        }
        self.push_project_record(
            RecordHeader::project_only(),
            ProjectDesignBody::ModelResolutions(Box::new(record)),
        );
    }

    pub fn can_undo_project_design(&self) -> bool {
        self.project_design_history
            .undo
            .last()
            .is_some_and(|record| {
                record.after_design_matches(self)
                    && record.validate_mutation(self, "undone").is_ok()
            })
    }

    pub fn can_redo_project_design(&self) -> bool {
        !self.project_redo_is_replaced()
            && self
                .project_design_history
                .redo
                .last()
                .is_some_and(|record| {
                    record.before_design_matches(self)
                        && record.validate_mutation(self, "redone").is_ok()
                })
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

    /// The active schematic's next redo step in the global order as Redo
    /// arbitrates it: none once a newer project step replaced it.
    /// Take, in every open drawing but the one in front, the next step that
    /// way when it carries `sequence`: what one gesture recorded there beside
    /// the step just taken, as a symbol edit's wires on the sheets placing
    /// it, so one Undo or Redo takes all of it. Whether any was taken.
    pub fn take_joined_sheet_steps(&mut self, sequence: UndoSequence, undo: bool) -> bool {
        let active = self.workspace.content.active_schematic_reference().key();
        let mut taken = false;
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
                if next == Some(sequence) {
                    taken |= if undo {
                        schematic.undo()
                    } else {
                        schematic.redo()
                    };
                }
            });
        taken
    }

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
        if let Some(prepared) = prepared {
            record
                .body
                .apply_prepared_reference(self, prepared, forward)?;
        } else if forward {
            record.body.apply_after(self, selected_model, effects)?;
        } else {
            record.body.apply_before(self, selected_model, effects)?;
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
        if forward {
            self.project_design_history.undo.push(record);
        } else {
            self.project_design_history.redo.push(record);
        }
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
        let stranded = placements_of_masters(self, &removed);
        self.prune_workspace_after_history_removed_cells(&removed);
        stranded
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
            Self::ModelResolutions(record) => record.after_design_matches(state),
            Self::VerilogABuildSettings(record) => record.after_design_matches(state),
            Self::ConfigurationEdit(record) => record.after_design_matches(state),
            Self::ProjectPropertiesEdit(record) => record.after_design_matches(state),
            Self::LibraryReferenceEdit(record) => record.after_design_matches(state),
            Self::DesignPolicyEdit(record) => record.after_design_matches(state),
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
            Self::ModelResolutions(record) => record.before_design_matches(state),
            Self::VerilogABuildSettings(record) => record.before_design_matches(state),
            Self::ConfigurationEdit(record) => record.before_design_matches(state),
            Self::ProjectPropertiesEdit(record) => record.before_design_matches(state),
            Self::LibraryReferenceEdit(record) => record.before_design_matches(state),
            Self::DesignPolicyEdit(record) => record.before_design_matches(state),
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
            Self::ModelResolutions(record) => record.validate_mutation(state, operation),
            Self::VerilogABuildSettings(record) => record.validate_mutation(state, operation),
            Self::ConfigurationEdit(record) => record.validate_mutation(state, operation),
            Self::ProjectPropertiesEdit(record) => record.validate_mutation(state, operation),
            Self::LibraryReferenceEdit(record) => record.validate_mutation(state, operation),
            Self::DesignPolicyEdit(record) => record.validate_mutation(state, operation),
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
            Self::ModelResolutions(record) => &record.description,
            Self::VerilogABuildSettings(record) => &record.description,
            Self::ConfigurationEdit(record) => record.description(),
            Self::ProjectPropertiesEdit(record) => record.description(),
            Self::LibraryReferenceEdit(record) => record.description(),
            Self::DesignPolicyEdit(record) => record.description(),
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
            Self::SymbolDefinition(record) => record.apply_before(state),
            Self::ModelDefinition(record) => record.apply_before(state, selected_model, effects),
            Self::ModelLibraries(record) => record.apply_before(state),
            Self::ModelResolutions(record) => record.apply_before(state),
            Self::VerilogABuildSettings(record) => record.apply_before(state, effects),
            Self::ConfigurationEdit(record) => record.apply_before(state),
            Self::ProjectPropertiesEdit(record) => record.apply_before(state),
            Self::LibraryReferenceEdit(record) => record.apply_before(state),
            Self::DesignPolicyEdit(record) => record.apply_before(state),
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
            Self::SymbolDefinition(record) => record.apply_after(state),
            Self::ModelDefinition(record) => record.apply_after(state, selected_model, effects),
            Self::ModelLibraries(record) => record.apply_after(state),
            Self::ModelResolutions(record) => record.apply_after(state),
            Self::VerilogABuildSettings(record) => record.apply_after(state, effects),
            Self::ConfigurationEdit(record) => record.apply_after(state),
            Self::ProjectPropertiesEdit(record) => record.apply_after(state),
            Self::LibraryReferenceEdit(record) => record.apply_after(state),
            Self::DesignPolicyEdit(record) => record.apply_after(state),
        }
    }
}

impl ModelLibrariesRecord {
    fn after_design_matches(&self, state: &Model) -> bool {
        model_library_snapshots_match(&state.model_library_manager.library_snapshot(), &self.after)
            && state.workspace.content.project.revision() == self.undo_guard_revision
    }

    fn before_design_matches(&self, state: &Model) -> bool {
        model_library_snapshots_match(
            &state.model_library_manager.library_snapshot(),
            &self.before,
        ) && self
            .redo_guard_revision
            .is_some_and(|revision| state.workspace.content.project.revision() == revision)
    }

    fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        if !state.project_open.is_open() {
            return Err(format!(
                "Model libraries cannot be {operation} without an open project."
            ));
        }
        if state.safe_mode.project_read_only() {
            return Err(format!(
                "Model libraries cannot be {operation} while the project is read-only."
            ));
        }
        Ok(())
    }

    fn apply_before(&mut self, state: &mut Model) -> Result<(), String> {
        if !self.after_design_matches(state) {
            return Err(
                "Model libraries cannot be undone because their sources or project revision changed."
                    .to_owned(),
            );
        }
        self.validate_mutation(state, "undone")?;
        self.redo_guard_revision = Some(replace_model_library_snapshot(state, &self.before)?);
        Ok(())
    }

    fn apply_after(&mut self, state: &mut Model) -> Result<(), String> {
        if !self.before_design_matches(state) {
            return Err(
                "Model libraries cannot be redone because their sources or project revision changed."
                    .to_owned(),
            );
        }
        self.validate_mutation(state, "redone")?;
        self.undo_guard_revision = replace_model_library_snapshot(state, &self.after)?;
        Ok(())
    }
}

impl ModelResolutionRecordsRecord {
    fn after_design_matches(&self, state: &Model) -> bool {
        state.model_library_manager.owned_model_resolution_records() == self.after
            && state.workspace.content.project.revision() == self.undo_guard_revision
    }

    fn before_design_matches(&self, state: &Model) -> bool {
        state.model_library_manager.owned_model_resolution_records() == self.before
            && self
                .redo_guard_revision
                .is_some_and(|revision| state.workspace.content.project.revision() == revision)
    }

    fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        if !state.project_open.is_open() {
            return Err(format!(
                "Model provider decisions cannot be {operation} without an open project."
            ));
        }
        if state.safe_mode.project_read_only() {
            return Err(format!(
                "Model provider decisions cannot be {operation} while the project is read-only."
            ));
        }
        Ok(())
    }

    fn apply_before(&mut self, state: &mut Model) -> Result<(), String> {
        if !self.after_design_matches(state) {
            return Err(
                "Model provider decisions cannot be undone because their catalog or project revision changed."
                    .to_owned(),
            );
        }
        self.validate_mutation(state, "undone")?;
        self.redo_guard_revision = Some(replace_model_resolution_records(state, &self.before)?);
        Ok(())
    }

    fn apply_after(&mut self, state: &mut Model) -> Result<(), String> {
        if !self.before_design_matches(state) {
            return Err(
                "Model provider decisions cannot be redone because their catalog or project revision changed."
                    .to_owned(),
            );
        }
        self.validate_mutation(state, "redone")?;
        self.undo_guard_revision = replace_model_resolution_records(state, &self.after)?;
        Ok(())
    }
}

impl ModelDefinitionRecord {
    fn after_design_matches(&self, state: &Model) -> bool {
        model_library_semantics_match(
            state.model_library_manager.get_library(&self.library),
            self.after.as_ref(),
        ) && state.workspace.content.project.revision() == self.undo_guard_revision
    }

    fn before_design_matches(&self, state: &Model) -> bool {
        model_library_semantics_match(
            state.model_library_manager.get_library(&self.library),
            self.before.as_ref(),
        ) && self
            .redo_guard_revision
            .is_some_and(|revision| state.workspace.content.project.revision() == revision)
    }

    fn validate_mutation(&self, state: &Model, operation: &str) -> Result<(), String> {
        if !state.project_open.is_open() {
            return Err(format!(
                "Model definition cannot be {operation} without an open project."
            ));
        }
        if state.safe_mode.project_read_only() {
            return Err(format!(
                "Model definition cannot be {operation} while the project is read-only."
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
                "Model '{}' cannot be undone because its source or project revision changed.",
                self.model
            ));
        }
        self.validate_mutation(state, "undone")?;
        self.redo_guard_revision = Some(replace_model_library(
            state,
            &self.library,
            self.before.as_ref(),
            selected_model,
            effects,
        )?);
        Ok(())
    }

    fn apply_after(
        &mut self,
        state: &mut Model,
        selected_model: Option<&str>,
        effects: &mut HistoryEffects,
    ) -> Result<(), String> {
        if !self.before_design_matches(state) {
            return Err(format!(
                "Model '{}' cannot be redone because its source or project revision changed.",
                self.model
            ));
        }
        self.validate_mutation(state, "redone")?;
        self.undo_guard_revision = replace_model_library(
            state,
            &self.library,
            self.after.as_ref(),
            selected_model,
            effects,
        )?;
        Ok(())
    }
}

fn model_library_semantics_match(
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
                && observed.selected_corner == expected.selected_corner
                && observed.version == expected.version
        }
        _ => false,
    }
}

fn model_library_snapshots_match(observed: &[ModelLibrary], expected: &[ModelLibrary]) -> bool {
    observed.len() == expected.len()
        && observed.iter().zip(expected).all(|(observed, expected)| {
            observed.name == expected.name
                && model_library_semantics_match(Some(observed), Some(expected))
        })
}

fn replace_model_library_snapshot(
    state: &mut Model,
    replacement: &[ModelLibrary],
) -> Result<ObjectRevision, String> {
    let revision = state
        .workspace
        .content
        .project
        .next_revision()
        .map_err(|error| error.to_string())?;
    state
        .model_library_manager
        .replace_library_snapshot(replacement.to_vec())?;
    state
        .model_library_manager
        .invalidate_model_validation_receipt();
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
    Ok(revision)
}

fn replace_model_resolution_records(
    state: &mut Model,
    replacement: &[crate::state::model_library::ModelResolutionRecord],
) -> Result<ObjectRevision, String> {
    let revision = state
        .workspace
        .content
        .project
        .next_revision()
        .map_err(|error| error.to_string())?;
    state
        .model_library_manager
        .restore_model_resolution_records(replacement.to_vec())?;
    state
        .model_library_manager
        .invalidate_model_validation_receipt();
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
    Ok(revision)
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
) -> Result<ObjectRevision, String> {
    let revision = state
        .workspace
        .content
        .project
        .next_revision()
        .map_err(|error| error.to_string())?;
    match replacement {
        Some(replacement) => {
            let mut replacement = replacement.clone();
            if let Some(current) = state.model_library_manager.get_library(library_name) {
                replacement.expanded = current.expanded;
            }
            state.model_library_manager.add_library(replacement);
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
                return Err(format!("Model library '{library_name}' no longer exists."));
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
    state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
    state.netlist_artifacts.current_generation_input_digest = None;
    Ok(revision)
}

impl SymbolDefinitionRecord {
    fn after_design_matches(&self, state: &Model) -> bool {
        cell_semantics_match(
            symbol_cell(state, &self.library, &self.cell),
            self.after.as_ref(),
        ) && self.fixture.as_ref().is_none_or(|fixture| {
            schematic_option_matches(
                schematic_for_reference(state, &fixture.reference),
                fixture.after.as_ref(),
            )
        }) && state.workspace.content.project.revision() == self.undo_guard_revision
    }

    fn before_design_matches(&self, state: &Model) -> bool {
        cell_semantics_match(
            symbol_cell(state, &self.library, &self.cell),
            self.before.as_ref(),
        ) && self.fixture.as_ref().is_none_or(|fixture| {
            schematic_option_matches(
                schematic_for_reference(state, &fixture.reference),
                fixture.before.as_ref(),
            )
        }) && self
            .redo_guard_revision
            .is_some_and(|revision| state.workspace.content.project.revision() == revision)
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
                "Imported symbol cannot be {operation} while a view from '{}/{}' is open.",
                self.library, self.cell
            ));
        }
        let fixture_removed = self
            .fixture
            .as_ref()
            .is_some_and(|fixture| match operation {
                "undone" => fixture.before.is_none(),
                "redone" => fixture.after.is_none(),
                _ => false,
            });
        if fixture_removed
            && self.fixture.as_ref().is_some_and(|fixture| {
                state.workspace.content.active_schematic_reference() == fixture.reference
                    || state
                        .workspace
                        .content
                        .open_views
                        .iter()
                        .any(|open| open.reference == fixture.reference)
            })
        {
            let fixture = self.fixture.as_ref().expect("fixture removal was checked");
            return Err(format!(
                "Generated fixture '{}' cannot be {operation} while it is open.",
                fixture.reference.display_path()
            ));
        }
        Ok(())
    }

    fn apply_before(&mut self, state: &mut Model) -> Result<(), String> {
        if !self.after_design_matches(state) {
            return Err(
                "Symbol definition cannot be undone because the target cell or project revision changed."
                    .to_owned(),
            );
        }
        self.validate_mutation(state, "undone")?;
        let revision = replace_symbol_cell(state, &self.library, &self.cell, self.before.as_ref())?;
        if let Some(fixture) = &self.fixture {
            apply_symbol_fixture(state, &fixture.reference, fixture.before.as_ref());
        }
        self.redo_guard_revision = Some(revision);
        Ok(())
    }

    fn apply_after(&mut self, state: &mut Model) -> Result<(), String> {
        if !self.before_design_matches(state) {
            return Err(
                "Symbol definition cannot be redone because the target cell or project revision changed."
                    .to_owned(),
            );
        }
        self.validate_mutation(state, "redone")?;
        self.undo_guard_revision =
            replace_symbol_cell(state, &self.library, &self.cell, self.after.as_ref())?;
        if let Some(fixture) = &self.fixture {
            apply_symbol_fixture(state, &fixture.reference, fixture.after.as_ref());
        }
        Ok(())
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

/// Every placement of one of `masters` in the workspace, with the identity it
/// currently carries — the exact set the sweep for those masters will clear.
fn placements_of_masters(state: &Model, masters: &[(String, String)]) -> Vec<StrandedPlacement> {
    let masters = masters
        .iter()
        .map(|(library, cell)| (library.as_str(), cell.as_str()))
        .collect::<HashSet<_>>();
    let mut stranded = Vec::new();
    for (document, schematic) in &state.workspace.content.schematic_buffers {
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

fn cell_semantics_match(left: Option<&Cell>, right: Option<&Cell>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            matches!(
                (serde_json::to_vec(left), serde_json::to_vec(right)),
                (Ok(left), Ok(right)) if left == right
            )
        }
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

fn schematic_option_matches(
    observed: Option<impl AsRef<rspice_design::schematic::document::SchematicDocument>>,
    expected: Option<&SchematicState>,
) -> bool {
    match (observed, expected) {
        (None, None) => true,
        (Some(observed), Some(expected)) => {
            SchematicSnapshot::capture(expected.document()).is_equal_document(observed.as_ref())
        }
        _ => false,
    }
}

fn apply_symbol_fixture(
    state: &mut Model,
    reference: &CellViewRef,
    replacement: Option<&SchematicState>,
) {
    let key = reference.key();
    match replacement {
        Some(schematic) => {
            state
                .workspace
                .insert_schematic_editor(key.clone(), schematic.clone());
            if state.workspace.content.active_schematic_reference() == *reference {
                state.schematic = schematic.clone();
            }
            if let Some(open) = state
                .workspace
                .content
                .open_views
                .iter_mut()
                .find(|open| open.reference == *reference)
            {
                open.dirty = schematic.session.is_dirty;
            }
        }
        None => {
            state.workspace.remove_schematic_editor(&key);
        }
    }
}

fn replace_symbol_cell(
    state: &mut Model,
    library_name: &str,
    cell_name: &str,
    replacement: Option<&Cell>,
) -> Result<ObjectRevision, String> {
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
    Ok(revision)
}

impl DesignManagementRecord {
    fn after_design_matches(&self, state: &Model) -> bool {
        design_management_semantics_match(&state.workspace.content.design_management, &self.after)
            && schematic_map_matches(state, &self.after_schematics)
            && self.references.matches(&state.workspace.content, false)
            && state.workspace.content.project.revision() == self.undo_guard_revision
    }

    fn before_design_matches(&self, state: &Model) -> bool {
        design_management_semantics_match(&state.workspace.content.design_management, &self.before)
            && schematic_map_matches(state, &self.before_schematics)
            && self.references.matches(&state.workspace.content, true)
            && self
                .redo_guard_revision
                .is_some_and(|revision| state.workspace.content.project.revision() == revision)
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
        let revision = state
            .workspace
            .content
            .replace_design_management(self.before.clone())
            .map_err(|error| error.to_string())?;
        apply_schematic_map(state, &history.before, false)?;
        history.references.publish(&mut state.workspace.content);
        self.before_schematics = history.before;
        self.after_schematics = history.after;
        self.references = history.changes;
        state.carry_design_management_history_revision(self.before_project_revision, revision);
        self.before_project_revision = revision;
        self.redo_guard_revision = Some(revision);
        state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
        Ok(())
    }

    fn apply_after(
        &mut self,
        state: &mut Model,
        history: reference_preparation::PreparedReferenceHistory,
    ) -> Result<(), String> {
        let revision = state
            .workspace
            .content
            .replace_design_management(self.after.clone())
            .map_err(|error| error.to_string())?;
        apply_schematic_map(state, &history.after, false)?;
        history.references.publish(&mut state.workspace.content);
        self.before_schematics = history.before;
        self.after_schematics = history.after;
        self.references = history.changes;
        state.carry_design_management_history_revision(self.undo_guard_revision, revision);
        self.undo_guard_revision = revision;
        state.design_execution_epoch = state.design_execution_epoch.wrapping_add(1);
        Ok(())
    }
}

fn capture_schematic_map(
    schematics: BTreeMap<String, SchematicState>,
) -> BTreeMap<String, SchematicSnapshot> {
    schematics
        .into_iter()
        .map(|(key, schematic)| (key, SchematicSnapshot::capture(schematic.document())))
        .collect()
}

fn schematic_map_matches(state: &Model, expected: &BTreeMap<String, SchematicSnapshot>) -> bool {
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
    snapshots: &BTreeMap<String, SchematicSnapshot>,
    preserve_selection: bool,
) -> Result<(), String> {
    let active_key = state.workspace.content.active_schematic_reference().key();
    for (key, snapshot) in snapshots {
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
        if snapshots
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

/// Whether the document `reference` names refuses writes.
///
/// The three owners of that refusal are the same ones the active-document
/// gate consults — safe mode, a read-only hierarchy reference, a read-only
/// library master — asked about the document a record owns rather than the
/// one in front of the operator. A record must fail closed on its own
/// document, and must not fail on someone else's.
fn document_read_only(state: &Model, reference: &CellViewRef) -> bool {
    state.safe_mode.project_read_only()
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
