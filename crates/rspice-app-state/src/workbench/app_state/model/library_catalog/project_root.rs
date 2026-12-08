//! The project's top cell: the schematic runs start from when no
//! configuration is used for runs, and which cells can be it.
//!
//! The top cell is chosen, never guessed, with the view of it runs start
//! from (see [`Model::project_top_view`]). Outside a project's creation and
//! a rename that follows the cell or that view, it changes only here, as one
//! step of Undo.

use super::Model;
use crate::state::workspace::DEFAULT_SCHEMATIC_VIEW;
use crate::state::{CellViewRef, ViewType};

impl Model {
    /// Make `library`/`cell` the project's top cell, run from the view
    /// [`Self::project_top_view`] names, as one step of Undo.
    pub fn set_project_top(&mut self, library: &str, cell: &str) -> Result<(), String> {
        let mut candidate = self.workspace.content.project.properties();
        if (candidate.root_library.as_str(), candidate.top_cell.as_str()) == (library, cell) {
            return Err(format!("{library}/{cell} is already the project top."));
        }
        candidate.top_view = self.project_top_view_or_schematic(library, cell);
        candidate.root_library = library.to_owned();
        candidate.top_cell = cell.to_owned();
        self.publish_project_properties(candidate, format!("set project top to {library}/{cell}"))
    }

    /// The view of `library`/`cell` runs start from once the cell is the
    /// project's top: a view a run starts from, with a drawing the project
    /// holds. The cell's top view when it is the top already, else its
    /// schematic view, else the first such view by name, ignoring case;
    /// `None` when the cell has none.
    pub fn project_top_view(&self, library: &str, cell: &str) -> Option<String> {
        let found = self.library_manager.get_library(library)?.get_cell(cell)?;
        let runs = |view: &str| {
            found
                .get_view(view)
                .is_some_and(|found| runs_from(found.view_type))
                && self.holds_drawing(&CellViewRef::new(library, cell, view))
        };
        let project = &self.workspace.content.project;
        let current = ((project.root_library.as_str(), project.top_cell.as_str())
            == (library, cell))
            .then_some(project.top_view.as_str());
        if let Some(view) = current
            .into_iter()
            .chain([DEFAULT_SCHEMATIC_VIEW])
            .find(|view| runs(view))
        {
            return Some(view.to_owned());
        }
        found
            .views
            .keys()
            .filter(|view| runs(view))
            .min_by(|a, b| {
                a.to_lowercase()
                    .cmp(&b.to_lowercase())
                    .then_with(|| a.cmp(b))
            })
            .cloned()
    }

    /// The view [`Self::project_top_view`] names, or the schematic view when
    /// it names none, which the project then refuses to run from.
    pub fn project_top_view_or_schematic(&self, library: &str, cell: &str) -> String {
        self.project_top_view(library, cell)
            .unwrap_or_else(|| DEFAULT_SCHEMATIC_VIEW.to_owned())
    }

    /// Why the project cannot take `library`/`cell` as its top cell, or
    /// `None` when it can: runs start from the top cell, so it has to be a
    /// cell of the catalog with a view a run starts from (see
    /// [`Self::project_top_view`]).
    pub fn project_top_refusal(&self, library: &str, cell: &str) -> Option<String> {
        self.project_top_view_refusal(&CellViewRef::new(
            library,
            cell,
            self.project_top_view_or_schematic(library, cell),
        ))
    }

    /// Why runs cannot start from `top` as the project's top view, or `None`
    /// when they can: a view of a cell of the catalog that a run starts
    /// from, with a drawing the project holds.
    pub fn project_top_view_refusal(&self, top: &CellViewRef) -> Option<String> {
        let (library, cell, view) = (&top.library, &top.cell, &top.view);
        let Some(found) = self
            .library_manager
            .get_library(library)
            .and_then(|found| found.get_cell(cell))
        else {
            return Some(format!("{library}/{cell} is not a cell of this project."));
        };
        if !found
            .get_view(view)
            .is_some_and(|found| runs_from(found.view_type))
        {
            return Some(format!("{library}/{cell} has no {view} view to run from."));
        }
        (!self.holds_drawing(top))
            .then(|| format!("{library}/{cell} has no drawing in this project to run from."))
    }

    /// Every cell the project can take as its top cell, by library and then
    /// cell, ignoring case: what a picker of the top cell offers.
    pub fn project_top_candidates(&self) -> Vec<(String, String)> {
        let mut candidates = Vec::new();
        for (_, library) in self.library_manager.libraries_by_key() {
            for found in library.cells.values() {
                if self.project_top_view(&library.name, &found.name).is_some() {
                    candidates.push((library.name.clone(), found.name.clone()));
                }
            }
        }
        candidates
            .sort_by_cached_key(|(library, cell)| (library.to_lowercase(), cell.to_lowercase()));
        candidates
    }

    /// Whether the project holds a drawing for `reference`: the one in front
    /// or one of its schematic buffers.
    fn holds_drawing(&self, reference: &CellViewRef) -> bool {
        let key = reference.key();
        self.workspace
            .content
            .active_view
            .key()
            .eq_ignore_ascii_case(&key)
            || self.workspace.content.schematic_buffers.contains_key(&key)
    }
}

/// Whether a view of `view_type` is one a run can start from.
const fn runs_from(view_type: ViewType) -> bool {
    matches!(view_type, ViewType::Schematic | ViewType::Testbench)
}
