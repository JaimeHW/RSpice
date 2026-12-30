//! What the design feature's own tests run against: the design feature's
//! state, the shared model, the workbench session and the runs.
//!
//! Each field carries the name `AppState` gives the same value, so a test
//! body reads the same against either and only its constructor differs. A
//! test that reads another slot, the session's other parts or the command
//! registry, or draws a frame, runs against the whole application instead.

#[cfg(test)]
use crate::diagnostics::LogAnchor;
use crate::properties::PropertyEditorSchema;
#[cfg(test)]
use crate::schematic::view::{CanvasFacts, canvas_facts_lent};
use crate::schematic::view::{CanvasParts, canvas_parts_lent};
use crate::state::{CellViewRef, SymbolDocument, SymbolEditorMetadata};
#[cfg(test)]
use crate::state::{SchematicState, SheetDefinition};
#[cfg(test)]
use crate::workbench::app::actions::workspace::new_schematic_document;
#[cfg(test)]
use crate::workbench::app::actions::workspace::symbol_document::{
    can_undo_active_symbol_document, redo_active_symbol_document, undo_active_symbol_document,
};
use crate::workbench::app::actions::workspace::symbol_document::{
    store_active_symbol_document, store_active_symbol_editor_bundle,
};
use crate::workbench::app::actions::workspace::{NavigationParts, sync_active_schematic};
use crate::workbench::app_state::Model;
#[cfg(test)]
use crate::workbench::app_state::SlotFacts;
#[cfg(test)]
use crate::workbench::app_state::diagnostic_store::{BatchStanding, DiagnosticBatch};
use crate::workbench::framework::command_registry::Registry;
use crate::workbench::framework::feature::harness::{fresh_session_code, fresh_session_results};
use crate::workbench::slots::{DesignState, RunsState};
use crate::workbench::state::WorkbenchSession;

/// The design feature's state, the shared model, the workbench session and
/// the runs, under the names `AppState` gives them.
#[derive(Clone)]
pub struct DesignTestHost {
    pub design: Box<DesignState>,
    pub model: Model,
    pub workbench: Box<WorkbenchSession>,
    pub runs: Box<RunsState>,
}

impl Default for DesignTestHost {
    /// What a new session starts with, as `AppState::default()` builds these
    /// four: the model over the empty PDK configuration a test session reads,
    /// the design state with the property schema and the model's snap grid,
    /// a new workbench session and new runs.
    fn default() -> Self {
        let model = Model::session_start();
        let mut design = Box::<DesignState>::default();
        design.property_registry = PropertyEditorSchema::new();
        design.schematic_snap.grid_size = model
            .schematic
            .document()
            .document_policy
            .grid_pitch
            .canvas_grid_size();
        Self {
            design,
            model,
            workbench: Box::default(),
            runs: Box::default(),
        }
    }
}

impl DesignTestHost {
    /// `AppState::sync_active_schematic_to_workspace`, the same one line:
    /// [`sync_active_schematic`] over the model and the session.
    pub(crate) fn sync_active_schematic_to_workspace(&mut self) {
        sync_active_schematic(&mut self.model, &mut self.workbench);
    }

    /// Give the drawing a second sheet that holds the objects `ids`, with
    /// everything else on the first, and bring it to the front.
    #[cfg(test)]
    pub(crate) fn move_to_a_second_sheet(&mut self, ids: &[u64]) {
        let content = &mut self.model.workspace.content;
        let key = content.active_schematic_reference().key();
        let first = content
            .design_management
            .bootstrap_for_cell_view(&key, "Sheet 1", [])
            .expect("a first sheet");
        let sheets = content.design_management.sheet_catalog_mut(&key);
        let sheets = sheets.expect("the catalog");
        let name = "Sheet 2".to_owned();
        let second = sheets
            .create_sheet(SheetDefinition { name }, Some(first))
            .expect("a second sheet");
        sheets.set_active(first).expect("the first in front");
        self.sync_active_schematic_to_workspace();
        let content = &mut self.model.workspace.content;
        let sheets = content.design_management.sheet_catalog_mut(&key);
        let sheets = sheets.expect("the catalog");
        sheets
            .assign_objects(sheets.revision(), second, ids.iter().copied())
            .expect("on the second sheet");
        sheets.set_active(second).expect("the second in front");
    }

    /// `AppState::open_workspace_view`, the same one line:
    /// [`NavigationParts::open_workspace_view`] over [`Self::navigation`].
    pub(crate) fn open_workspace_view(&mut self, reference: CellViewRef) {
        self.navigation().open_workspace_view(reference);
    }

    /// `AppState::navigation`, the same one line: the design state's
    /// navigation parts over the model, the session and the runs.
    pub(crate) fn navigation(&mut self) -> NavigationParts<'_> {
        self.design
            .navigation_parts(&mut self.model, &mut self.workbench, &self.runs)
    }

    /// `AppState::new_schematic_document`, the same one line.
    #[cfg(test)]
    pub(crate) fn new_schematic_document(&self) -> SchematicState {
        new_schematic_document(
            &self.model,
            &self.design.schematic_snap,
            self.design.schematic_routing_mode,
        )
    }

    /// `AppState::jump_to_log_anchor`, the same one line.
    #[cfg(test)]
    pub(crate) fn jump_to_log_anchor(&mut self, anchor: LogAnchor) {
        self.navigation().navigate_to_log_anchor(anchor);
    }

    /// `AppState::store_active_symbol_document`, the same one line.
    pub(crate) fn store_active_symbol_document(
        &mut self,
        document: &SymbolDocument,
    ) -> Result<(), String> {
        store_active_symbol_document(&mut self.design.symbol, &mut self.model, document)
    }

    /// `AppState::store_active_symbol_editor_bundle`, the same one line.
    pub(crate) fn store_active_symbol_editor_bundle(
        &mut self,
        document: &SymbolDocument,
        metadata: &SymbolEditorMetadata,
    ) -> Result<(), String> {
        store_active_symbol_editor_bundle(
            &mut self.design.symbol,
            &mut self.model,
            &mut self.workbench,
            document,
            metadata,
        )
    }

    /// `AppState::can_undo_active_symbol_document`, the same one line.
    #[cfg(test)]
    pub(crate) fn can_undo_active_symbol_document(&self) -> bool {
        can_undo_active_symbol_document(&self.design.symbol, &self.model)
    }

    /// `AppState::undo_active_symbol_document`, the same one line.
    #[cfg(test)]
    pub(crate) fn undo_active_symbol_document(&mut self) -> Result<bool, String> {
        undo_active_symbol_document(&mut self.design.symbol, &mut self.model)
    }

    /// `AppState::redo_active_symbol_document`, the same one line.
    #[cfg(test)]
    pub(crate) fn redo_active_symbol_document(&mut self) -> Result<bool, String> {
        redo_active_symbol_document(&mut self.design.symbol, &mut self.model)
    }

    /// `AppState::slot_facts`, the same one line: what model code reads of
    /// the runs and the design state.
    #[cfg(test)]
    pub(crate) fn slot_facts(&self) -> SlotFacts {
        self.runs.slot_facts()
    }

    /// `AppState::diagnostic_batch_standing`, the same one line.
    #[cfg(test)]
    pub(crate) fn diagnostic_batch_standing(&self, batch: &DiagnosticBatch) -> BatchStanding {
        self.model
            .diagnostic_batch_standing(batch, self.slot_facts())
    }

    /// `AppState::prompt_text`, the same one line.
    #[cfg(test)]
    pub(crate) fn prompt_text(&self) -> Option<&str> {
        self.workbench
            .prompt
            .as_ref()
            .map(|prompt| prompt.text.as_str())
    }
}

/// The canvas's parts of the host, as `canvas_parts` takes them of the
/// whole application. The host holds no other feature's slot, so no foreign
/// dialog is open: both modal facts are lent as closed, and a dialog of the
/// design feature's own or one the surface asked for still counts. The
/// results workspace and the source feature answer as a fresh session's do.
pub(crate) fn canvas_parts(host: &mut DesignTestHost) -> CanvasParts<'_> {
    canvas_parts_lent(
        &mut host.design,
        &mut host.model,
        &mut host.workbench,
        &mut host.runs,
        fresh_session_results(),
        fresh_session_code(),
        no_commands(),
        false,
        false,
    )
}

/// The canvas's facts from the host, as `canvas_facts` reads them from the
/// whole application, with the results workspace and the source feature
/// answering as a fresh session's do.
#[cfg(test)]
pub(crate) fn canvas_facts(host: &DesignTestHost) -> CanvasFacts<'_> {
    canvas_facts_lent(
        &host.design,
        &host.model,
        &host.workbench,
        &host.runs,
        fresh_session_results(),
        fresh_session_code(),
        no_commands(),
    )
}

/// The commands the host's parts carry: none. A shortcut label reads the
/// application's registry, so a test that reads one runs through the whole
/// application in feature_tests/design.
fn no_commands() -> &'static Registry {
    static NONE: std::sync::LazyLock<Registry> =
        std::sync::LazyLock::new(|| Registry::new(&[], Vec::new()));
    &NONE
}

/// The shared model, as `AppState` lends it.
impl AsRef<Model> for DesignTestHost {
    fn as_ref(&self) -> &Model {
        &self.model
    }
}
