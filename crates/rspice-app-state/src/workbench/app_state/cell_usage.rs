//! The project's drawings, and where a library cell is placed in them.
//!
//! The library's Where used report, the inspector's consumer count, the
//! deletion reviews and the Verilog-A navigator's Used in section ask where
//! a cell is placed, and the parts index which components use a model, so
//! the drawings are walked one way, by [`Model::drawings`]. Every schematic
//! of the project is in the workspace's buffers; the one open in the editor
//! is read from the editor instead, because its buffer is only brought up to
//! date when the view is left.
//!
//! The panels that show an answer ask it every frame, and an answer walks
//! every component of every drawing. So each answer is remembered with the
//! [stamps](rspice_design::stamped) of the drawings it was read from, and is
//! read again only once one of them has moved.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rspice_design::schematic::document::SchematicDocument;
use rspice_project::ProjectWorkspace;

use crate::state::{Cell, CellViewRef, Component, View, ViewType};
use crate::workbench::app_state::model::Model;
use rspice_design::symbol::generated::GENERATED_SYMBOL_VIEW;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Times this thread walked the project's drawings for a placement.
    pub static CELL_USAGE_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Times this thread walked the project's drawings for anything.
    pub static DRAWING_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One drawing of the project, as a walk over them all reads it.
pub struct Drawing<'a> {
    /// The cell view it is.
    pub cell_view: CellViewRef,
    pub document: &'a SchematicDocument,
    /// Its [stamp](rspice_design::stamped), which every edit moves.
    pub stamp: u64,
    /// Whether it is the one in the editor.
    pub in_editor: bool,
}

/// Where one cell, or one view of it, is placed.
#[derive(Debug, Default)]
struct CellUses {
    /// Every placed instance, by schematic and then by instance name.
    instances: Vec<CellInstanceUse>,
    /// The schematics it is placed in, each once, as paths.
    consumers: Arc<[String]>,
}

/// One question: a library, a cell and, for one view of it, the view.
type Query = (String, String, Option<String>);

/// The answers given since the drawings last moved, and the stamps of the
/// drawings they were read from.
#[derive(Default)]
struct UsageMemo {
    drawings: DrawingStamps,
    answers: Vec<(Query, Arc<CellUses>)>,
}

thread_local! {
    static MEMO: RefCell<UsageMemo> = RefCell::default();
}

/// Every drawing an answer reads, by its stamp: the one open in the editor
/// with its reference and every buffer by its key.
#[derive(Default)]
pub(super) struct DrawingStamps {
    live: Option<(CellViewRef, u64)>,
    buffers: HashMap<String, u64>,
}

impl DrawingStamps {
    pub(super) fn of(model: &Model) -> Self {
        Self {
            live: live_drawing(&model.workspace.content)
                .map(|reference| (reference.clone(), model.schematic.content_stamp())),
            buffers: model
                .workspace
                .content
                .schematic_buffers
                .iter()
                .map(|(key, schematic)| (key.clone(), schematic.content_stamp()))
                .collect(),
        }
    }

    /// Whether every drawing still stands as it was read, without copying
    /// a key.
    pub(super) fn stand(&self, model: &Model) -> bool {
        let content = &model.workspace.content;
        let live = match (&self.live, live_drawing(content)) {
            (None, None) => true,
            (Some((reference, stamp)), Some(active)) => {
                reference == active && *stamp == model.schematic.content_stamp()
            }
            _ => false,
        };
        live && self.buffers.len() == content.schematic_buffers.len()
            && content
                .schematic_buffers
                .iter()
                .all(|(key, schematic)| self.buffers.get(key) == Some(&schematic.content_stamp()))
    }
}

/// The drawing the editor holds, when it holds a schematic: its reference is
/// the active view's.
fn live_drawing(content: &ProjectWorkspace) -> Option<&CellViewRef> {
    matches!(
        content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    )
    .then_some(&content.active_view)
}

/// One placed instance of a library cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellInstanceUse {
    /// The schematic the instance is placed in.
    pub schematic: CellViewRef,
    /// The instance's name in that schematic, `I3`.
    pub instance: String,
    /// The instance's component identity in that schematic.
    pub component_id: u64,
}

impl Model {
    /// Every drawing of the project, each once: the one in the editor first,
    /// then the rest in the order of their cell views' keys.
    #[must_use]
    pub fn drawings(&self) -> Vec<Drawing<'_>> {
        #[cfg(any(test, feature = "test-support"))]
        DRAWING_WALKS.with(|walks| walks.set(walks.get() + 1));
        let content = &self.workspace.content;
        let live = live_drawing(content);
        let live_key = live.map(CellViewRef::key);
        let mut drawings = content
            .schematic_buffers
            .iter()
            .filter(|(key, _)| {
                live_key
                    .as_deref()
                    .is_none_or(|live| !live.eq_ignore_ascii_case(key))
            })
            .filter_map(|(key, schematic)| {
                Some(Drawing {
                    cell_view: CellViewRef::from_key(key)?,
                    document: schematic.document(),
                    stamp: schematic.content_stamp(),
                    in_editor: false,
                })
            })
            .collect::<Vec<_>>();
        drawings.sort_by_cached_key(|drawing| {
            let key = drawing.cell_view.key();
            (key.to_ascii_lowercase(), key)
        });
        if let Some(cell_view) = live {
            drawings.insert(
                0,
                Drawing {
                    cell_view: cell_view.clone(),
                    document: self.schematic.document(),
                    stamp: self.schematic.content_stamp(),
                    in_editor: true,
                },
            );
        }
        drawings
    }

    /// Every instance in the project that binds `library`/`cell`, ordered by
    /// schematic and then by instance name.
    ///
    /// With `view` it counts only instances bound to that view. Without one it
    /// counts every view of the cell: an instance placed from a cell's symbol
    /// is still an instance of the cell its Verilog-A view describes.
    pub fn cell_instances(
        &self,
        library: &str,
        cell: &str,
        view: Option<&str>,
    ) -> Vec<CellInstanceUse> {
        self.cell_uses(library, cell, view).instances.clone()
    }

    /// Count placements without cloning the per-instance paths and names.
    pub(super) fn cell_instance_count(&self, library: &str, cell: &str) -> usize {
        self.cell_uses(library, cell, None).instances.len()
    }

    /// Every instance that shows `view`: those bound to it and, where it is
    /// the symbol its cell's instances draw, every instance of the cell.
    pub fn view_placements(&self, view: &CellViewRef) -> Vec<CellInstanceUse> {
        let drawn = self
            .library_manager
            .get_library(&view.library)
            .and_then(|library| library.get_cell(&view.cell))
            .and_then(drawn_symbol_view)
            .is_some_and(|drawn| drawn.name.eq_ignore_ascii_case(&view.view));
        self.cell_instances(
            &view.library,
            &view.cell,
            (!drawn).then_some(view.view.as_str()),
        )
    }

    /// Every placement of a cell of `library` made from outside it: the
    /// schematic instances with the cell each places, by schematic and then
    /// by instance name. A library's own cells placing each other is its own
    /// hierarchy and is not counted.
    pub fn library_external_placements(&self, library: &str) -> Vec<(String, CellInstanceUse)> {
        let Some(found) = self.library_manager.get_library(library) else {
            return Vec::new();
        };
        let outside = |reference: &CellViewRef| !reference.library.eq_ignore_ascii_case(library);
        let mut instances = Vec::new();
        for cell in found.cells.values() {
            let uses = self.cell_uses(library, &cell.name, None);
            instances.extend(
                uses.instances
                    .iter()
                    .filter(|usage| outside(&usage.schematic))
                    .map(|usage| (cell.name.clone(), usage.clone())),
            );
        }
        instances.sort_by_key(|(_, usage)| {
            (
                usage.schematic.key().to_ascii_lowercase(),
                usage.instance.to_ascii_lowercase(),
            )
        });
        instances
    }

    /// The schematics that place `reference`, each once, as the paths the panels print.
    pub fn cell_view_consumers(&self, reference: &CellViewRef) -> Arc<[String]> {
        Arc::clone(
            &self
                .cell_uses(&reference.library, &reference.cell, Some(&reference.view))
                .consumers,
        )
    }

    /// The answer for one question: remembered while every drawing it was
    /// read from stands, read afresh otherwise.
    fn cell_uses(&self, library: &str, cell: &str, view: Option<&str>) -> Arc<CellUses> {
        MEMO.with(|memo| {
            let mut memo = memo.borrow_mut();
            if !memo.drawings.stand(self) {
                *memo = UsageMemo {
                    drawings: DrawingStamps::of(self),
                    answers: Vec::new(),
                };
            }
            let remembered =
                memo.answers
                    .iter()
                    .find(|((asked_library, asked_cell, asked_view), _)| {
                        asked_library == library
                            && asked_cell == cell
                            && asked_view.as_deref() == view
                    });
            if let Some((_, uses)) = remembered {
                return Arc::clone(uses);
            }
            let uses = Arc::new(self.scan_cell_uses(library, cell, view));
            memo.answers.push((
                (library.to_owned(), cell.to_owned(), view.map(str::to_owned)),
                Arc::clone(&uses),
            ));
            uses
        })
    }

    fn scan_cell_uses(&self, library: &str, cell: &str, view: Option<&str>) -> CellUses {
        #[cfg(any(test, feature = "test-support"))]
        CELL_USAGE_SCANS.with(|scans| scans.set(scans.get() + 1));
        let mut uses = Vec::new();
        for drawing in self.drawings() {
            collect(
                drawing.document,
                &drawing.cell_view,
                (library, cell, view),
                &mut uses,
            );
        }
        uses.sort_by(|left, right| {
            (
                left.schematic.key().to_ascii_lowercase(),
                left.instance.to_ascii_lowercase(),
            )
                .cmp(&(
                    right.schematic.key().to_ascii_lowercase(),
                    right.instance.to_ascii_lowercase(),
                ))
        });
        let mut consumers = uses
            .iter()
            .map(|usage| usage.schematic.display_path())
            .collect::<Vec<_>>();
        consumers.dedup();
        CellUses {
            instances: uses,
            consumers: consumers.into(),
        }
    }

    /// Give every placement of the functional part `subcircuit` that keeps
    /// older text the text this build's library writes, bound as this build
    /// places the part, as one step of the project's history, whichever cell
    /// views they are drawn in. Returns how many placements changed. Refused,
    /// changing nothing, when any of them keeps text with other pins than
    /// this build's part: that placement is placed anew and rewired.
    pub fn update_functional_part(&mut self, subcircuit: &str) -> Result<usize, String> {
        use rspice_design::schematic::functional_catalog::{functional_parts, older_kept_text};
        let part = (functional_parts().iter())
            .find(|part| part.subcircuit.eq_ignore_ascii_case(subcircuit))
            .map_or(subcircuit, |part| part.display_name);
        self.update_placements(subcircuit, part, |binding| {
            older_kept_text(binding).is_some()
        })
    }

    /// Give every placement of the named device `name`, which runs on a
    /// functional part, that keeps an older card the one this build ships, as
    /// one step of the project's history, as [`Self::update_functional_part`]
    /// does for a part.
    pub fn update_functional_device(&mut self, name: &str) -> Result<usize, String> {
        use rspice_design::schematic::functional_catalog::{older_card, part_of_card};
        let Some(part) = rspice_core::builtin_lib::parts::named_part(name)
            .and_then(|device| part_of_card(device.text))
        else {
            return Err(format!("The RSpice library has no {name}."));
        };
        self.update_placements(part.subcircuit, name, |binding| {
            (binding.functional_device()).is_some_and(|device| device.eq_ignore_ascii_case(name))
                && older_card(binding).is_some()
        })
    }

    /// Give each placement of the functional part `subcircuit` that `older`
    /// picks this build's texts, as one step called after `called`.
    fn update_placements(
        &mut self,
        subcircuit: &str,
        called: &str,
        older: impl Fn(&crate::state::LibraryCellInstance) -> bool,
    ) -> Result<usize, String> {
        use rspice_design::schematic::functional_catalog::updated_to_library;
        let mut edits: Vec<(CellViewRef, Vec<(Component, Component)>)> = Vec::new();
        for usage in self.cell_instances("rspice", subcircuit, Some("functional")) {
            let Some(component) = self
                .component_drawn_in(&usage.schematic, usage.component_id)
                .filter(|component| component.library_cell.as_ref().is_some_and(&older))
            else {
                continue;
            };
            let updated = updated_to_library(component)?;
            let pair = (component.clone(), updated);
            match edits
                .iter_mut()
                .find(|(schematic, _)| *schematic == usage.schematic)
            {
                Some((_, pairs)) => pairs.push(pair),
                None => edits.push((usage.schematic, vec![pair])),
            }
        }
        if edits.is_empty() {
            return Ok(0);
        }
        self.replace_components_across_cell_views(&edits, &format!("Update {called}"))
    }

    /// The drawing of `cell_view`, when the project has it: read from the
    /// editor when it holds that drawing, else from its buffer.
    #[must_use]
    pub fn drawing(&self, cell_view: &CellViewRef) -> Option<Drawing<'_>> {
        let content = &self.workspace.content;
        let in_editor = live_drawing(content).is_some_and(|live| live == cell_view);
        let (document, stamp) = if in_editor {
            (self.schematic.document(), self.schematic.content_stamp())
        } else {
            let wanted = cell_view.key();
            let (_, buffer) = content
                .schematic_buffers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(&wanted))?;
            (buffer.document(), buffer.content_stamp())
        };
        Some(Drawing {
            cell_view: cell_view.clone(),
            document,
            stamp,
            in_editor,
        })
    }

    /// The component `id` of the drawing of `cell_view`.
    #[must_use]
    pub fn component_drawn_in(&self, cell_view: &CellViewRef, id: u64) -> Option<&Component> {
        self.drawing(cell_view)?
            .document
            .components
            .iter()
            .find(|component| component.id == id)
    }

    /// Take a removed cell out of every workspace collection that names it,
    /// and say what that left undecided.
    pub fn drop_workspace_references_to_cell(
        &mut self,
        library: &str,
        cell: &str,
    ) -> CellRemovalScope {
        self.drop_workspace_references_to_cells(&[(library.to_owned(), cell.to_owned())])
    }

    /// Take a set of removed cells out of every workspace collection that
    /// names one of them, in one pass: each drawing is revalidated once
    /// against the catalog they have already left, however many went.
    pub fn drop_workspace_references_to_cells(
        &mut self,
        removed: &[(String, String)],
    ) -> CellRemovalScope {
        let removed = removed
            .iter()
            .map(|(library, cell)| (library.as_str(), cell.as_str()))
            .collect::<HashSet<_>>();
        let names_removed = |reference: &CellViewRef| {
            removed.contains(&(reference.library.as_str(), reference.cell.as_str()))
        };
        // A buffer's key spells its cell view, whose segments hold no slash.
        let keys_removed = |key: &str| {
            let mut segments = key.splitn(3, '/');
            matches!(
                (segments.next(), segments.next(), segments.next()),
                (Some(library), Some(cell), Some(_)) if removed.contains(&(library, cell))
            )
        };
        let active_removed = names_removed(&self.workspace.content.active_view);
        self.workspace
            .content
            .schematic_buffers
            .retain(|key, _| !keys_removed(key));
        self.workspace
            .session
            .schematic_sessions
            .retain(|key, _| !keys_removed(key));
        self.workspace
            .content
            .open_views
            .retain(|open| !names_removed(&open.reference));
        let libraries = &self.library_manager;
        for schematic in self.workspace.content.schematic_buffers.values_mut() {
            schematic.revalidate_instance_bindings(libraries.catalog());
        }
        let hierarchy_pruned = self
            .workspace
            .content
            .retain_valid_occurrences(|reference| !names_removed(reference));
        CellRemovalScope {
            active_removed,
            hierarchy_pruned,
        }
    }
}

/// What taking one cell out of the workspace left undecided: the focus and
/// the occurrence trail both name cell views, and either can have named the
/// cell that just went. The project top cannot: it is never deleted.
pub struct CellRemovalScope {
    pub active_removed: bool,
    pub hierarchy_pruned: bool,
}

/// The symbol view an instance of `cell` draws: the one named for symbols,
/// else the first, as the symbol resolver reads the cell.
pub(crate) fn drawn_symbol_view(cell: &Cell) -> Option<&View> {
    cell.get_view(GENERATED_SYMBOL_VIEW)
        .filter(|view| view.view_type == ViewType::Symbol)
        .or_else(|| {
            cell.views_sorted()
                .into_iter()
                .find(|view| view.view_type == ViewType::Symbol)
        })
}

/// Whether `component` is a placement of `library`/`cell`, or of its `view`
/// alone: the one comparison every count and removal of placements makes.
/// Names are compared ignoring ASCII case, as the catalog keeps them unique
/// that way.
pub fn places(
    component: &crate::state::Component,
    library: &str,
    cell: &str,
    view: Option<&str>,
) -> bool {
    component.library_cell.as_ref().is_some_and(|binding| {
        binding.library.eq_ignore_ascii_case(library)
            && binding.cell.eq_ignore_ascii_case(cell)
            && view.is_none_or(|view| binding.view.eq_ignore_ascii_case(view))
    })
}

fn collect(
    document: &SchematicDocument,
    schematic: &CellViewRef,
    (library, cell, view): (&str, &str, Option<&str>),
    uses: &mut Vec<CellInstanceUse>,
) {
    for component in &document.components {
        if places(component, library, cell, view) {
            uses.push(CellInstanceUse {
                schematic: schematic.clone(),
                instance: component.name.clone(),
                component_id: component.id,
            });
        }
    }
}
