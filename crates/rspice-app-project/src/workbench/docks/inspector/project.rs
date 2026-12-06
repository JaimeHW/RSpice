//! The Project workspace's inspector: the project itself while nothing on
//! the page is selected, and otherwise the selected library, cell view,
//! dependency; the configuration on the Configuration page.

pub mod configuration;
mod dependency;
mod library;
mod properties;

use egui::Ui;
use rspice_app_state::veriloga_library::BuiltinVerilogAModel;

use crate::state::command_catalog::CommandKey;
use crate::workbench::app_state::{Model, SlotFacts};
use crate::workbench::lifecycle::project_lifecycle::LifecycleView;
use crate::workbench::project::DependencyLibrary;
use crate::workbench::project::commands::ProjectRequest;
use crate::workbench::project::configuration_state::{
    ConfigurationPageState, ConfigurationSelection,
};
use crate::workbench::project::properties::ProjectPropertiesEdit;
use crate::workbench::project::workspace_state::ProjectPage;

use dependency::project_dependency;
pub use library::project_library;
use properties::project_properties;

/// What the Project workspace's inspector reads and writes: the project
/// feature's page and the selections its rails keep, the configuration
/// page, and the model, with what the design checks
/// read of the other features' state and the project as its lifecycle reads
/// it.
pub struct ProjectInspector<'a> {
    pub page: ProjectPage,
    pub configuration: &'a mut ConfigurationPageState,
    pub dependency_selection: &'a Option<DependencyLibrary>,
    /// Whether the Library page shows the built-in Verilog-A library rather
    /// than one of the project's.
    pub builtin_library_open: bool,
    /// The model selected in that library.
    pub builtin_model: Option<&'static BuiltinVerilogAModel>,
    /// Which of the Library page's selected cell and view its find lists.
    pub library_shown: LibraryShown,
    pub model: &'a Model,
    pub facts: SlotFacts,
    /// Read for how many documents a save would write.
    pub lifecycle: LifecycleView<'a>,
    /// Whether the project's Name takes the keys as the inspector draws:
    /// File > Project properties… asked for it.
    pub focus_name: bool,
    /// What the deck a deck-driven project runs says of itself, where its
    /// text is at hand.
    pub deck: Option<std::sync::Arc<crate::workbench::surfaces::project::overview::DeckSummary>>,
}

/// Which of the Library page's selected cell and view its find lists. A
/// filter can hide either; the page does not act on what it hides, and the
/// inspector does not describe it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibraryShown {
    pub cell: bool,
    pub view: bool,
}

impl LibraryShown {
    /// No filter hides anything.
    pub const ALL: Self = Self {
        cell: true,
        view: true,
    };
}

/// What the reader asked of the inspector this frame, raised once it has
/// drawn.
pub enum ProjectInspectorAction {
    /// Run the command this key names.
    Execute(CommandKey),
    /// Use this configuration for runs. The feature commits it as the
    /// inspector returns, and its refusal is stated on the Configuration
    /// page.
    UseForRuns(ConfigurationSelection),
    /// Hand the shell what only it carries out.
    Shell(ProjectRequest),
    /// Apply this edit of the project's properties.
    Properties(ProjectPropertiesEdit),
    /// Open this dependency where it is edited, as its row's Open does.
    OpenDependency(DependencyLibrary),
    /// Apply this description to a library, or with `cell` to that cell, as
    /// its properties are applied.
    LibraryDescription {
        library: String,
        cell: Option<String>,
        description: String,
    },
    /// A command over a library kept in a folder of its own: its mode, or
    /// Break lock… on one of its files.
    LibraryFile(crate::workbench::project::library_dialogs::library_files::LibraryFileIntent),
}

pub(in crate::workbench) fn project(
    ui: &mut Ui,
    inspector: &mut ProjectInspector<'_>,
) -> Option<ProjectInspectorAction> {
    let nothing_selected = inspects_project(
        inspector.page,
        inspector.model,
        inspector.builtin_library_open,
        inspector.dependency_selection,
    );
    match inspector.page {
        ProjectPage::Overview => project_properties(ui, inspector),
        ProjectPage::Configuration => {
            configuration::project_configuration(ui, inspector.configuration, inspector.model);
            None
        }
        _ if nothing_selected => project_properties(ui, inspector),
        ProjectPage::Library => project_library(ui, inspector),
        ProjectPage::Dependencies => project_dependency(ui, inspector),
    }
}

/// Whether the inspector beside `page` shows the project itself: always on
/// the Overview; on the Library Manager and Dependencies while nothing on
/// the page is selected. The Configuration page shows its
/// configuration instead.
pub fn inspects_project(
    page: ProjectPage,
    model: &Model,
    builtin_library_open: bool,
    dependency_selection: &Option<DependencyLibrary>,
) -> bool {
    match page {
        ProjectPage::Overview => true,
        ProjectPage::Library => {
            !builtin_library_open && model.library_manager.current_library().is_none()
        }
        ProjectPage::Configuration => false,
        ProjectPage::Dependencies => dependency_selection.is_none(),
    }
}
