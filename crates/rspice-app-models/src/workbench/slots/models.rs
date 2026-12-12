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
    /// The parts' filter takes the keyboard when the parts next draw, as
    /// Find part… asks.
    pub(crate) find_part: bool,
    /// The schematic takes the keyboard at the next dialog step, as Place
    /// part asks: the part is on the pointer, and its keys are the canvas's.
    pub(crate) focus_schematic: bool,
    /// The model file read again at the next dialog step, as Reload asks, by
    /// its library.
    pub(crate) reload: Option<String>,
}

impl ModelsState {
    /// Whether model files are being read, or wait on the sheet that lists
    /// them: one read at a time changes the project.
    pub(crate) fn reading_model_files(&self) -> bool {
        self.locate.is_reading()
            || self.models_view.model_import_in_progress
            || self.model_files.is_open()
    }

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
        self.find_part = false;
        self.focus_schematic = false;
        self.reload = None;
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
