//! The cells of the project's libraries as the shelf offers them, read once
//! for each change of what they are read from and found by name.

use super::*;

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use crate::state::CellViewRef;
use crate::workbench::app::dialogs::find_replace::drawings_stamp;

/// What the cells are read from. Equal reads give equal cells.
#[derive(Clone, PartialEq, Eq)]
struct CellsRead {
    libraries: u64,
    /// The drawings, whose ports are the pins of the cells they draw.
    drawings: u64,
    sources: u64,
    project: String,
    /// The view in front, whose own cell cannot be placed in it.
    front: CellViewRef,
}

/// Every view of a project cell the shelf lists, library by library.
#[derive(Default)]
pub struct ShelfCells {
    /// `None` for no cells at all.
    read: Option<CellsRead>,
    candidates: Vec<CellCandidate>,
    /// Each library, by name, with its run of the candidates.
    libraries: Vec<(String, Range<usize>)>,
    /// Each candidate's place, by the key of its cell view.
    places: HashMap<String, usize>,
}

impl CellsRead {
    /// `last` is what was read before: a canvas gesture stamps the drawing
    /// anew on every frame and changes no cell's pins until it ends.
    fn of(model: &Model, last: Option<&Self>) -> Self {
        let content = &model.workspace.content;
        let held = last.filter(|_| model.canvas_gesture_in_progress());
        Self {
            libraries: model.library_manager.catalog().stamp(),
            drawings: held.map_or_else(|| drawings_stamp(model), |last| last.drawings),
            sources: content.project_sources.stamp(),
            project: content.project.id().to_string(),
            front: content.active_view.clone(),
        }
    }
}

impl ShelfCells {
    fn read(model: &Model, read: CellsRead) -> Self {
        let candidates =
            library_cell_placement_candidates(&model.library_manager, &model.workspace);
        let mut libraries: Vec<(String, Range<usize>)> = Vec::new();
        let mut places = HashMap::with_capacity(candidates.len());
        for (at, candidate) in candidates.iter().enumerate() {
            match libraries.last_mut() {
                Some((library, run)) if *library == candidate.library => run.end = at + 1,
                _ => libraries.push((candidate.library.clone(), at..at + 1)),
            }
            let view = CellViewRef::new(&candidate.library, &candidate.cell, &candidate.view);
            places.insert(view.key(), at);
        }
        libraries.sort_by(|a, b| a.0.cmp(&b.0));
        Self {
            read: Some(read),
            candidates,
            libraries,
            places,
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &CellCandidate> {
        self.candidates.iter()
    }

    /// Each library that has a cell to list, with its cells.
    pub(super) fn libraries(&self) -> impl Iterator<Item = (&str, &[CellCandidate])> {
        self.libraries
            .iter()
            .map(|(library, run)| (library.as_str(), &self.candidates[run.clone()]))
    }

    pub(super) fn find(&self, library: &str, cell: &str, view: &str) -> Option<&CellCandidate> {
        let place = self
            .places
            .get(&CellViewRef::new(library, cell, view).key())?;
        self.candidates.get(*place)
    }
}

/// The cells of the project as they stand.
pub fn cell_candidates(model: &Model) -> ShelfCells {
    ShelfCells::read(model, CellsRead::of(model, None))
}

/// The cells of the project, from the last frame's while nothing they are
/// read from has changed.
pub(super) fn shelf_cells(ctx: &egui::Context, model: &Model) -> Arc<ShelfCells> {
    let id = egui::Id::new("workbench.design.component_shelf.cells");
    let held = ctx.data(|data| data.get_temp::<Arc<ShelfCells>>(id));
    let read = CellsRead::of(model, held.as_ref().and_then(|held| held.read.as_ref()));
    if let Some(held) = held
        && held.read.as_ref() == Some(&read)
    {
        return held;
    }
    let cells = Arc::new(ShelfCells::read(model, read));
    ctx.data_mut(|data| data.insert_temp(id, Arc::clone(&cells)));
    cells
}
