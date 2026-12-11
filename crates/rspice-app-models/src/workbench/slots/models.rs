//! The models feature's session: the Models workspace and the model being
//! edited in it, and the model files being added.

/// What the models feature keeps between frames.
#[derive(Debug, Clone, Default)]
pub struct ModelsState {
    /// The Models workspace's view state that a session keeps: the catalog's
    /// filters and the library chosen.
    pub models_view: crate::workbench::models::workspace_state::ModelsWorkbenchViewState,
    /// Selected model name within the currently selected model library.
    pub selected_model: Option<String>,
    /// Add model file…: the files being read, then the sheet listing them.
    pub model_files: crate::workbench::models::model_files::ModelFilesState,
    /// Locate…: the file being read, then the question about the other
    /// files the same move found.
    pub locate: crate::workbench::models::locate::LocateState,
    /// The chosen part's characteristic curves: the bench and biases chosen,
    /// the answers drawn this session and the request solving now.
    pub(crate) model_curves: crate::workbench::surfaces::model_curves::ModelCurvesState,
    /// The Models workspace: where its parts come from, the part in hand,
    /// the model open for editing and its dialogs.
    pub workspace: crate::workbench::surfaces::workspace::ModelsWorkspace,
}

impl ModelsState {
    /// The model being edited has changes the project does not hold yet.
    #[must_use]
    pub(crate) fn model_editor_has_unsaved_changes(&self) -> bool {
        self.workspace
            .editing
            .as_ref()
            .is_some_and(crate::workbench::surfaces::workspace::ModelEdit::unsaved)
    }

    /// Keep the model being edited, while it has changes not saved, where
    /// the project's autosave reads it in `model`, opening first a model
    /// edit a recovered autosave brought back.
    pub fn keep_unsaved_model_edit(&mut self, model: &mut crate::workbench::app_state::Model) {
        crate::workbench::surfaces::workspace::keep_unsaved_model_edit(&mut self.workspace, model);
    }

    /// Leave no model selected, as a history step that took away the
    /// selected model's library asks.
    pub fn clear_selected_model(&mut self) {
        self.selected_model = None;
    }

    /// Let the model being edited go, with its changes, as a project
    /// replaced without saving does.
    pub fn clear_project_model_editor(&mut self) {
        self.workspace.editing = None;
        self.workspace.switching = None;
    }

    /// The open project is being replaced or closed: the model being edited
    /// and the parts on show belong to the project going away.
    pub fn on_project_changed(&mut self) {
        self.workspace = crate::workbench::surfaces::workspace::ModelsWorkspace::default();
        self.locate = crate::workbench::models::locate::LocateState::default();
    }
}

/// What another part reads of the models feature: the model being edited
/// and its selected model.
impl crate::workbench::framework::feature::ModelsPort for ModelsState {
    fn has_unsaved_authoring_changes(&self) -> bool {
        ModelsState::model_editor_has_unsaved_changes(self)
    }

    fn model_editor_has_unsaved_changes(&self) -> bool {
        ModelsState::model_editor_has_unsaved_changes(self)
    }

    fn selected_model(&self) -> Option<&str> {
        self.selected_model.as_deref()
    }
}
