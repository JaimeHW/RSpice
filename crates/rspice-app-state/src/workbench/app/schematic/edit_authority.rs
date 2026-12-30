//! Immutable authority shared by mockup-owned schematic edit workflows.
//!
//! A modal may collect options and then hand control to the canvas. Both
//! phases validate this complete snapshot so a command can never commit into
//! a different document, view, grid policy, selection, or geometry revision.

use std::collections::BTreeMap;

use rspice_design::schematic::owned::ByOthers;
use rspice_schematic_editor::requests::EditorRequestSource;
use rspice_schematic_editor::session::tool::Tool;

use crate::state::write_policy::{LiveEditing, OpenedReadOnly};
use crate::state::{CellViewRef, SchematicDocumentPolicy, SchematicSnapshot, Selection};

use crate::workbench::app_state::model::Model;

/// Why a cell view refuses writes: one of its owners, each lifted a
/// different way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOnlyCause {
    /// Safe mode, or this window, opened the whole project read-only.
    Project,
    /// The view was opened as a read-only hierarchy reference, which the
    /// reader can make editable again.
    HierarchyReference,
    /// Another session holds the lock of the view's library file.
    LockedElsewhere,
    /// The view's library file holds another version than the one loaded
    /// here, which the reader has neither loaded nor chosen to write over.
    ChangedOnDisk,
    /// The view's library file is marked read-only.
    FileMarkedReadOnly,
    /// The user has no right to write the view's library file.
    FileNotWritable,
    /// The view is a master of a read-only library.
    ReadOnlyLibrary,
    /// The project is somebody else's, who hosts a live session.
    LiveSession,
}

impl Model {
    /// Whether the active cellview refuses writes, whatever kind of document
    /// it is.
    pub fn active_view_read_only(&self) -> bool {
        self.active_view_read_only_cause().is_some()
    }

    /// Which owner makes the active cellview refuse writes.
    pub fn active_view_read_only_cause(&self) -> Option<ReadOnlyCause> {
        self.view_read_only_cause(&self.workspace.content.active_view)
    }

    /// Which owner makes the cellview at `view` refuse writes, the first that
    /// holds in the order a refusal names them: the one answer for every
    /// document a cellview stores, its Verilog-A source and its waivers
    /// included.
    ///
    /// Safe mode is one of the owners of that refusal, alongside a live
    /// session, a read-only library master, a read-only hierarchy reference
    /// and a library file that another session holds the lock of, that changed
    /// on disk or that may not be written. It belongs here
    /// rather than only in the schematic gate because every document class
    /// — symbol, layout, hierarchy reference — writes into
    /// the same project that safe mode opened read-only.
    pub fn view_read_only_cause(&self, view: &CellViewRef) -> Option<ReadOnlyCause> {
        if self.safe_mode.safe_mode_read_only() {
            Some(ReadOnlyCause::Project)
        } else if self.live_session_keeps(view) {
            Some(ReadOnlyCause::LiveSession)
        } else if self.project_keeps_read_only(view) {
            Some(ReadOnlyCause::Project)
        } else if self.workspace.content.is_read_only_reference(view) {
            Some(ReadOnlyCause::HierarchyReference)
        } else if self.view_locked_elsewhere(view).is_some() {
            Some(ReadOnlyCause::LockedElsewhere)
        } else if let Some(cause) = self.view_refused_by_its_file(view) {
            Some(cause)
        } else if self
            .library_manager
            .get_library(&view.library)
            .is_some_and(|library| library.read_only)
        {
            Some(ReadOnlyCause::ReadOnlyLibrary)
        } else {
            None
        }
    }

    /// Whether the project is read-only and `view` with it. A guest in a live
    /// session edits sheets of a project that is otherwise the host's.
    pub fn project_keeps_read_only(&self, view: &CellViewRef) -> bool {
        self.safe_mode.safe_mode_read_only()
            || (self.safe_mode.opened_read_only.is_some() && !self.live_session_lets_draw(view))
    }

    /// Whether this is the project of a live session's host, who lets this
    /// window draw on `view`.
    fn live_session_lets_draw(&self, view: &CellViewRef) -> bool {
        let key = view.key();
        self.safe_mode.hosts_project()
            && self.live.may_edit
            && !self.live.removed.contains(&key)
            && self.workspace.content.schematic_buffers.contains_key(&key)
    }

    fn live_session_keeps(&self, view: &CellViewRef) -> bool {
        self.safe_mode.hosts_project() && !self.live_session_lets_draw(view)
    }

    /// Why a live session lets this window not edit `view`, as a sentence, or
    /// `None` while it does.
    pub fn live_session_refusal(&self, view: &CellViewRef) -> Option<String> {
        if !self.live_session_keeps(view) {
            return None;
        }
        let Some(OpenedReadOnly::LiveSession { host, .. }) = &self.safe_mode.opened_read_only
        else {
            return None;
        };
        let key = view.key();
        let is_drawing = self.workspace.content.schematic_buffers.contains_key(&key);
        Some(if self.live.removed.contains(&key) {
            format!("{host} removed this sheet.")
        } else if is_drawing && !self.live.may_edit {
            format!("This is {host}\u{2019}s project. {host} lets you look, but not edit.")
        } else {
            format!("This is {host}\u{2019}s project. Only {host} can change this.")
        })
    }

    /// Who else in the live session is changing something that is selected on
    /// the drawing in front, as a sentence. It is theirs until they are done;
    /// what is not about the selection, such as a new wire, is not refused.
    pub fn held_by_somebody_else(&self) -> Option<String> {
        if self.live.held.is_empty() {
            return None;
        }
        let editor = &self.schematic.session.editor;
        let held = self.held_in_front()?;
        if editor.tool != Tool::Select {
            return None;
        }
        let (id, name) = held
            .iter()
            .find(|(id, _)| editor.selection.has_object(**id))?;
        let object = self.schematic.document().object_name(*id);
        let object = object.as_deref().unwrap_or("this");
        Some(format!("{name} is changing {object}."))
    }

    /// Whether somebody else in the live session is changing the object `id`
    /// of the drawing in front.
    pub fn is_held_by_somebody_else(&self, id: u64) -> bool {
        (self.held_in_front()).is_some_and(|held| held.contains_key(&id))
    }

    fn held_in_front(&self) -> Option<&BTreeMap<u64, String>> {
        let front = self.workspace.content.active_schematic_reference().key();
        self.live.held.get(&front)
    }

    /// Why an edit of the drawing in front is refused on account of somebody
    /// else in the live session, as a sentence.
    pub fn refused_for_somebody_else(&self) -> Option<String> {
        self.live_session_refusal(&self.workspace.content.active_view)
            .or_else(|| self.held_by_somebody_else())
    }

    /// Whether the drawing of `view` takes no edit: the project is read-only,
    /// or the view's library is.
    pub fn drawing_read_only(&self, view: &CellViewRef) -> bool {
        self.project_keeps_read_only(view)
            || self
                .library_manager
                .get_library(&view.library)
                .is_some_and(|library| library.read_only)
    }

    /// Set why this window does not write the open project, `None` once it
    /// does. Every edit of a drawing asks the drawing, which holds the answer
    /// it was opened with, so each drawing already open takes the new one.
    pub fn set_opened_read_only(&mut self, why: Option<OpenedReadOnly>) {
        self.safe_mode.opened_read_only = why;
        self.answer_every_drawing();
    }

    /// Set how the project stands with the others in the live session.
    pub fn set_live_editing(&mut self, live: LiveEditing) {
        if self.live != live {
            self.live = live;
            self.answer_every_drawing();
        }
    }

    fn answer_every_drawing(&mut self) {
        let mut answers = std::collections::HashMap::new();
        for key in self.workspace.content.schematic_buffers.keys() {
            if let Some(view) = CellViewRef::from_key(key) {
                answers.insert(key.clone(), self.drawing_read_only(&view));
            }
        }
        self.workspace
            .for_each_schematic_editor_mut(|key, drawing| {
                if let Some(read_only) = answers.get(key) {
                    drawing.session.read_only = *read_only;
                }
            });
        self.schematic.session.read_only =
            self.drawing_read_only(&self.workspace.content.active_schematic_reference());
    }

    /// Whether the drawing in front takes no edit at all, not even one that
    /// leaves what is selected alone: another part, a wire, a paste or a step
    /// of Undo. For an edit of what is selected see
    /// [`Self::schematic_edit_read_only`].
    pub fn drawing_in_front_read_only(&self) -> bool {
        self.schematic.session.read_only || self.active_view_read_only()
    }

    /// Single late-bound authority for every schematic mutation surface.
    ///
    /// Safe mode can be activated after a tool or dialog was armed, so callers
    /// must not rely only on the persisted schematic flag captured earlier.
    /// Somebody else in a live session may be changing what is selected, too.
    pub fn schematic_edit_read_only(&self) -> bool {
        self.drawing_in_front_read_only() || self.held_by_somebody_else().is_some()
    }
}

/// The snapshot a schematic edit workflow captured, and the model it is
/// validated against again before it commits. Every entry point takes the
/// session that holds the model as `impl AsRef<Model>`.
#[derive(Debug, Clone)]
pub struct SchematicEditAuthority {
    pub source: EditorRequestSource,
    pub view_path: String,
    pub grid_size: i32,
    pub document_policy: SchematicDocumentPolicy,
    pub snapshot: SchematicSnapshot,
    by_others: ByOthers,
    pub selection: Selection,
}

impl SchematicEditAuthority {
    pub fn capture(state: &impl AsRef<Model>) -> Self {
        let model = state.as_ref();
        Self {
            source: schematic_editor_request_source(state),
            view_path: model.workspace.content.active_view.display_path(),
            grid_size: model.schematic.document().grid_size,
            document_policy: model.schematic.document().document_policy,
            snapshot: SchematicSnapshot::capture(model.schematic.document()),
            by_others: model.schematic.by_others(),
            selection: model.schematic.session.editor.selection.clone(),
        }
    }

    /// Geometry and scope are shared; each workflow validates the library masters it uses.
    pub fn matches_source(&self, current: &EditorRequestSource) -> bool {
        self.source.project == current.project
            && self.source.document == current.document
            && self.source.occurrence == current.occurrence
            && self.source.design_epoch == current.design_epoch
            && self.source.document_epoch == current.document_epoch
            && self.source.content_version == current.content_version
            && self.source.topology_version == current.topology_version
            && self.source.sheet == current.sheet
    }

    /// Whether nothing was drawn since but what others drew, away from what
    /// is selected: their edits of that move the counters of
    /// [`Self::source`].
    pub fn drawing_stands(&self, model: &Model) -> bool {
        self.by_others != model.schematic.by_others()
            || self.snapshot.is_equal_document(model.schematic.document())
    }

    pub fn validate(&self, state: &impl AsRef<Model>, command: &str) -> Result<(), String> {
        let model = state.as_ref();
        if model.schematic_edit_read_only() {
            return Err((model.refused_for_somebody_else())
                .unwrap_or_else(|| "The active schematic is read-only.".to_owned()));
        }
        self.validate_presentation(state, command)
    }

    /// Validate an operation which changes only runtime presentation state.
    ///
    /// Selection is deliberately available in read-only cell views, but it
    /// must still be bound to the exact document, hierarchy owner, geometry,
    /// and prior selection reviewed by the user.
    pub fn validate_presentation(
        &self,
        state: &impl AsRef<Model>,
        command: &str,
    ) -> Result<(), String> {
        let model = state.as_ref();
        let current = schematic_editor_request_source(state);
        let reopen = |reason: &str| format!("{reason}. Close and reopen {command}.");
        if self.source.design_epoch != current.design_epoch {
            return Err(reopen("The design document changed"));
        }
        if self.source.document_epoch != current.document_epoch {
            return Err(reopen("The active schematic buffer changed"));
        }
        if self.source.topology_version != current.topology_version {
            return Err(reopen("The schematic topology changed"));
        }
        if self.view_path != model.workspace.content.active_view.display_path() {
            return Err(reopen("The active cell/view changed"));
        }
        if !self.matches_source(&current) {
            return Err(reopen("The schematic source or editing scope changed"));
        }
        if self.grid_size != model.schematic.document().grid_size
            || self.document_policy != model.schematic.document().document_policy
        {
            return Err(reopen("The schematic grid or editing policy changed"));
        }
        if self.selection != model.schematic.session.editor.selection {
            return Err(reopen("The selected-object set changed"));
        }
        if !self.drawing_stands(model) {
            return Err(reopen("The schematic geometry changed"));
        }
        Ok(())
    }
}

/// Source identity shared by editor requests and retained edit workflows. It
/// stays the same while others only draw elsewhere on the drawing.
pub fn schematic_editor_request_source(state: &impl AsRef<Model>) -> EditorRequestSource {
    let model = state.as_ref();
    let document = model.workspace.content.active_schematic_reference();
    let document_key = document.key();
    let sheet = model
        .workspace
        .content
        .design_management
        .sheet_catalog(&document_key)
        .map(|catalog| {
            let by_others = model.schematic.by_others().pages;
            let own = catalog.revision().wrapping_sub(by_others);
            (catalog.active_sheet_id(), own)
        });
    EditorRequestSource {
        project: model.workspace.content.project.id(),
        document,
        occurrence: model.workspace.content.active_occurrence().cloned(),
        design_epoch: model.design_execution_epoch,
        document_epoch: model.active_schematic_epoch,
        content_version: model.schematic.own_content_version(),
        topology_version: model.schematic.own_topology_version(),
        symbol_revision: model.own_symbol_revision(),
        sheet,
    }
}

/// [`Model::symbol_context_revision`] for any holder of the model.
pub fn symbol_context_revision(state: &impl AsRef<Model>) -> u64 {
    state.as_ref().symbol_context_revision()
}
