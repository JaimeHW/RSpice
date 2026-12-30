//! Workspace editor sessions and application adapters over project-owned content.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

mod design_intent;
mod design_projection;
mod hierarchy;
use rspice_design::hierarchy as hierarchy_resolver;
mod materialize;
mod open_documents;
mod plan_configuration;
pub use plan_configuration::{
    PlanConfigurationSets, PlanRootRefusal, RecordedConfigurationStanding,
    recorded_configuration_standing, recorded_configuration_words,
};
mod reference_preparation;
mod replaced_files;
pub use replaced_files::{ReplacedFile, write_replaced_files};
mod include_folders;
mod schematic_buffers;
mod veriloga_cells;
mod veriloga_copy;
#[cfg(not(target_arch = "wasm32"))]
mod veriloga_disk;
mod veriloga_starter;
pub use include_folders::{stored_include_path, stored_source_include_path};
pub use veriloga_cells::{
    DeclaredModule, ImportClosure, ImportClosureFile, ImportedInclude, VERILOGA_VIEW,
    declared_cell_interface, hdl_cell_for_module, hdl_view, place_veriloga_view,
    resolve_veriloga_import, resolve_veriloga_import_with_profile, survey_veriloga_bundle,
    veriloga_view,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use veriloga_copy::same_text;
pub use veriloga_copy::{VerilogACopy, WhenTaken};
#[cfg(not(target_arch = "wasm32"))]
pub use veriloga_disk::{
    ChangedSourceFile, DiskClosure, DiskInclude, DiskIncludeLine, SourceFilesRead,
    disk_include_folders, keep_bundle_in_file, keep_source_file_as_utf8, read_disk_closure,
    read_source_file, read_source_files, reload_source_file, source_files_changed_on_disk,
    source_files_outside_encoding, store_include_folders_from, write_new_source_file,
    write_source_files,
};

pub use veriloga_starter::{
    starter_hdl_source, starter_veriloga_source, verilog_module_name, verilog_port_declaration,
};

pub use design_intent::*;
pub use design_projection::*;
pub use hierarchy::*;
pub(crate) use reference_preparation::SchematicReferenceTransaction;
pub use rspice_design::deck::{
    DeckId, DeckSource, DeckText, DeckTextBody, ProjectDeck, StoredDeck, StoredDeckFile,
    TextEncoding, UnencodableCharacter, new_stored_deck_name,
};
pub use rspice_design::library::ProjectLibraryMutation;
pub use rspice_design::occurrence::DocumentOccurrence;
pub use rspice_project::*;
// The glob is crate-private: `materialize` is `pub(super)` throughout except
// the one binding lookup two workbench surfaces reach by path and the metadata
// lookup the Verilog-A views read a declared module with.
use materialize::*;
pub use materialize::{metadata_value, project_veriloga_binding_for_view};

#[cfg(any(test, feature = "test-support"))]
pub use rspice_simulation_contract::saved_output::SavedOutputDisplayIntent;
pub use rspice_simulation_contract::saved_output::{
    ComplexExpressionPolicy, OutputSelectionMode, SavedOutput, SavedOutputCompatibility,
    SavedOutputKind, SavedOutputOrigin,
};
use serde::{Deserialize, Serialize};

#[cfg(test)]
use crate::product::{AnalysisInstanceId, DesignVariableId, SimulationPlanId};
use crate::state::schematic::SchematicEditorRef;
#[cfg(test)]
use crate::state::{Cell, View};
use crate::state::{Library, LibraryCellInstance, LibraryManager, SchematicState, ViewType};
#[cfg(test)]
use rspice_vocabulary::hierarchy_path::InstancePath;
#[cfg(test)]
use uuid::Uuid;

pub use rspice_design_model::cell_view::{
    CellViewRef, DEFAULT_PROJECT_LIBRARY, DEFAULT_SCHEMATIC_VIEW, DEFAULT_TOP_CELL,
    validate_cell_view_name_segment,
};

fn is_schematic_like(view_type: ViewType) -> bool {
    matches!(view_type, ViewType::Schematic | ViewType::Testbench)
}

fn library_view_type(libraries: &LibraryManager, reference: &CellViewRef) -> Option<ViewType> {
    libraries
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .and_then(|cell| cell.get_view(&reference.view))
        .map(|view| view.view_type)
}

pub use rspice_simulation_contract::regression_policy::{
    RegressionComparisonMethod, RegressionComparisonWindow, RegressionTargetKind,
    RegressionTargetSelector, RegressionToleranceRule,
};

pub use rspice_simulation_contract::plan_payload::{
    SimulationPlanPayload, SimulationPlanPayloadRecord,
};

// The source bundle API, re-exported from its historical workspace path. This
// block used to carry the whole `project_sources` surface "so downstream
// integrations keep compiling" -- there are no downstream integrations; the
// crate is the application. What is left is what `state::workspace` callers
// actually name through this path.
pub use super::project_sources::ProjectSourceRegistry;
#[cfg(test)]
pub use super::project_sources::{MAX_PROJECT_CODE_SOURCE_BYTES, ProjectSourceBundle};
#[cfg(test)]
use super::project_sources::{ProjectSourceDocument, ProjectSourceError};

/// Application editor sessions over the project-owned workspace.
#[derive(Debug, Clone)]
pub struct ProjectWorkspace {
    /// The project's content, stamped: every mutable access names the
    /// content it leaves behind, so the answers derived from the whole of it
    /// — whether anything is unsaved — are reused exactly until it changes.
    /// Write a field only when its value changes: an access that changes
    /// nothing still costs the next query a capture of the whole project.
    /// A result view's transaction is the one write that issues no stamp:
    /// the view's revision names what it leaves behind.
    pub content: rspice_vocabulary::stamped::Stamped<rspice_project::ProjectWorkspace>,
    pub session: WorkspaceSession,
}

/// Runtime workspace state retained by application snapshots and editor sessions.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceSession {
    pub schematic_sessions: HashMap<String, crate::state::schematic::SchematicSession>,
    pub symbol_sessions:
        HashMap<String, rspice_schematic_editor::symbol_editor::session::SymbolEditorSession>,
    design_projection_cache: rspice_design::projection::DesignProjectionCache,
    /// The active plan's view of the configuration catalog when it runs in a
    /// configuration other than the one used for runs, and the projections
    /// made under it, kept apart so neither displaces the project's own.
    plan_configuration: plan_configuration::PlanConfigurationMemo,
    plan_projection_cache: rspice_design::projection::DesignProjectionCache,
    /// The schematics that have been in front this session, the one in
    /// front last first, each once.
    recent_schematics: Vec<CellViewRef>,
}

impl Serialize for ProjectWorkspace {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.content.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ProjectWorkspace {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self {
            content: Deserialize::deserialize(deserializer)?,
            session: WorkspaceSession::default(),
        })
    }
}

impl Default for ProjectWorkspace {
    fn default() -> Self {
        let content = rspice_project::ProjectWorkspace::default();
        let schematic_sessions =
            HashMap::from([(content.active_view.key(), SchematicState::default().session)]);
        Self {
            content: content.into(),
            session: WorkspaceSession {
                schematic_sessions,
                ..Default::default()
            },
        }
    }
}

impl ProjectWorkspace {
    pub fn from_parts(
        content: rspice_project::ProjectWorkspace,
        session: WorkspaceSession,
    ) -> Self {
        Self {
            content: content.into(),
            session,
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn into_parts(self) -> (rspice_project::ProjectWorkspace, WorkspaceSession) {
        (self.content.into_inner(), self.session)
    }

    /// Who owns the source bundle the editor is showing.
    ///
    /// One owner for one fact, read by every host, command, dialog, and dock.
    /// Every Verilog-family source is a cell view, so the source in front of
    /// the reader is the active cell view's bundle, and there is none while
    /// the active view is not a Verilog, Verilog-A or Verilog-AMS view.
    pub fn active_source_owner(&self) -> Option<crate::state::ProjectSourceOwner> {
        self.content
            .active_view_type()
            .is_some_and(|view_type| view_type.is_hdl_source())
            .then(|| crate::state::ProjectSourceOwner::cell_view(self.content.active_view.clone()))
    }

    /// The bundle [`Self::active_source_owner`] names, when the project holds
    /// one.
    pub fn active_source_bundle(&self) -> Option<&crate::state::ProjectSourceBundle> {
        self.content
            .project_sources
            .bundle_for_owner(&self.active_source_owner()?)
    }
}

#[cfg(test)]
mod tests;
