//! The shelf's library parts: every part the project's model files hold, as
//! the parts index lists it, armed on a click.

use super::*;

use std::sync::Arc;

use rspice_app_state::workbench::app_state::parts_index::{
    Catalog, Found, PartForm, PartRow, SourceKey,
};

/// Complete one click on a library-part row.
pub(super) fn apply_library_part_row(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    row: LibraryPartRow,
    ctx: &egui::Context,
) {
    match row.action {
        LibraryPartAction::Arm(placement) => arm_library_part(model, wb, *placement, ctx),
        // A refused row renders disabled, so its click never arrives.
        LibraryPartAction::Refused(_) => {}
    }
}

/// One part of the parts index the shelf can offer, with what a click would
/// do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryPartRow {
    /// The part's name, as a component names it: a family of size bins by
    /// the family's name.
    pub part_id: String,
    /// The library holding the part.
    pub library: String,
    /// The meta column: what the part is, as the Models page says it, and
    /// the file holding it where another file defines a part of the same
    /// name.
    pub meta: String,
    pub action: LibraryPartAction,
}

impl LibraryPartRow {
    /// The shelf entry a pin, a recent placement or a search hit keeps this
    /// part by: its library and its id, so a part another library also
    /// names is never placed in its stead.
    pub(in crate::workbench::design::navigator) fn entry(&self) -> ShelfEntry {
        ShelfEntry::LibraryPart {
            library: self.library.clone(),
            part: self.part_id.clone(),
        }
    }
}

/// Where one library-part click goes.
///
/// The fork the Models page's Place decides: a part a run reads is armed
/// directly, and a part that cannot be drawn, or that a copy read earlier
/// stands in for, is refused with the sentence the disabled row carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryPartAction {
    /// Arm now: the part is in one of the project's model files.
    Arm(Box<PartPlacement>),
    /// No placement exists for this part; the sentence the disabled control
    /// carries.
    Refused(String),
}

/// Every part of the project's model files that `filter` finds, as every
/// list of parts finds it and in the same order.
///
/// The "Project library" section below reads the symbol-cell library, not the
/// model files, so this section is the only door such a part has onto the
/// canvas. The RSpice library's parts are the shelf's own rows.
pub fn library_part_rows(model: &Model, filter: &str) -> Vec<LibraryPartRow> {
    let parts = LibraryParts::of(model, filter);
    parts
        .found
        .iter()
        .filter_map(|found| Some(parts.every.rows[parts.every.row_at(found.place)?].clone()))
        .collect()
}

/// Every part of the project's model files as the shelf offers it, worked
/// out once per parts index: its row, with where a click places it, and the
/// row as an answer to a search. A kit runs to tens of thousands of parts,
/// so a keystroke only finds and ranks them.
struct EveryPart {
    index: Arc<Catalog>,
    rows: Vec<LibraryPartRow>,
    /// Each row as an answer to a search.
    hits: Vec<ShelfHit>,
    /// Each row's place in the index, ascending.
    places: Vec<usize>,
}

impl EveryPart {
    fn of(index: Arc<Catalog>, manager: &ModelLibraryManager) -> Self {
        let (places, rows): (Vec<_>, Vec<_>) = index
            .in_scope(&SourceKey::All)
            .filter(|(_, part)| part.source != SourceKey::RSpiceLibrary)
            .filter_map(|(place, part)| Some((place, library_part_row(manager, part)?)))
            .unzip();
        Self {
            hits: rows.iter().map(library_part_hit).collect(),
            index,
            rows,
            places,
        }
    }

    /// The row of the part at `place` in the index.
    fn row_at(&self, place: usize) -> Option<usize> {
        self.places.binary_search(&place).ok()
    }
}

/// Every part, from the last frame's while the parts index stands.
fn every_part(ctx: &egui::Context, model: &Model) -> Arc<EveryPart> {
    let id = egui::Id::new("workbench.design.component_shelf.every_part");
    let index = model.parts_index();
    if let Some(held) = ctx.data(|data| data.get_temp::<Arc<EveryPart>>(id))
        && Arc::ptr_eq(&held.index, &index)
    {
        return held;
    }
    let made = Arc::new(EveryPart::of(index, &model.model_library_manager));
    ctx.data_mut(|data| data.insert_temp(id, Arc::clone(&made)));
    made
}

/// The shelf's library parts for one filter, kept until the parts index or
/// the filter changes.
pub(super) struct LibraryParts {
    every: Arc<EveryPart>,
    filter: String,
    /// The parts of the index the filter finds, best first. None while
    /// browsing.
    found: Vec<Found>,
}

impl LibraryParts {
    /// The parts `filter` finds in `model`.
    pub(super) fn of(model: &Model, filter: &str) -> Self {
        let every = EveryPart::of(model.parts_index(), &model.model_library_manager);
        Self::among(Arc::new(every), filter)
    }

    /// The parts `filter` finds among `every` one. The RSpice library's bare
    /// devices are the shelf's own rows, which it finds itself.
    fn among(every: Arc<EveryPart>, filter: &str) -> Self {
        let query = PartQuery::new(filter);
        let found = if query.is_empty() {
            Vec::new()
        } else {
            every.index.find(&SourceKey::All, &query, |part| {
                part.form != PartForm::Generic
            })
        };
        Self {
            every,
            filter: filter.to_owned(),
            found,
        }
    }

    /// Every row, as the shelf lists them while browsing.
    pub(super) fn rows(&self) -> &[LibraryPartRow] {
        &self.every.rows
    }

    /// The parts found, each with its place in the index.
    pub(super) fn found(&self) -> impl Iterator<Item = (usize, &PartRow)> {
        self.found
            .iter()
            .filter_map(|found| Some((found.place, self.every.index.at(found.place)?)))
    }

    /// The parts found as answers to the filter, best first: those of the
    /// project's model files, and those of the RSpice library, which
    /// `library` holds by place.
    pub(super) fn hits<'a>(
        &'a self,
        library: &'a BTreeMap<usize, ShelfHit>,
    ) -> Vec<(MatchRank, &'a ShelfHit)> {
        self.found
            .iter()
            .filter_map(|found| {
                let hit = match self.every.row_at(found.place) {
                    Some(row) => &self.every.hits[row],
                    None => library.get(&found.place)?,
                };
                Some((found.rank, hit))
            })
            .collect()
    }
}

/// The shelf's library parts for `filter`, from the last frame's where
/// nothing they read has changed.
pub(super) fn shelf_library_parts(
    ctx: &egui::Context,
    model: &Model,
    filter: &str,
) -> Arc<LibraryParts> {
    let id = egui::Id::new("workbench.design.component_shelf.library_parts");
    let every = every_part(ctx, model);
    if let Some(held) = ctx.data(|data| data.get_temp::<Arc<LibraryParts>>(id))
        && Arc::ptr_eq(&held.every, &every)
        && held.filter == filter
    {
        return held;
    }
    let made = Arc::new(LibraryParts::among(every, filter));
    ctx.data_mut(|data| data.insert_temp(id, Arc::clone(&made)));
    made
}

/// One row as an answer to a search.
fn library_part_hit(row: &LibraryPartRow) -> ShelfHit {
    let arm = ShelfArm::Part(Box::new(row.clone()));
    match &row.action {
        // Still listed, so a search for it says why it cannot be placed
        // instead of claiming it does not exist.
        LibraryPartAction::Refused(reason) => ShelfHit {
            glyph: ShelfGlyph::Icon(WorkbenchIcon::Models),
            label: row.part_id.clone(),
            meta: Some(row.meta.clone()),
            selected: false,
            arm,
            pin: None,
            drag: None,
            refusal: Some(reason.clone()),
        },
        LibraryPartAction::Arm(_) => ShelfHit {
            glyph: ShelfGlyph::Icon(WorkbenchIcon::Models),
            label: row.part_id.clone(),
            meta: Some(row.meta.clone()),
            selected: false,
            drag: shelf_drag_payload(&arm),
            arm,
            pin: Some(row.entry()),
            refusal: None,
        },
    }
}

/// One shelf row, with the route its click takes. A part whose name another
/// file defines too names its file, or the two rows would read alike, and
/// places from that file: the instance names it.
fn library_part_row(manager: &ModelLibraryManager, part: &PartRow) -> Option<LibraryPartRow> {
    let action = match part.placement(manager)? {
        Ok(placement) => LibraryPartAction::Arm(Box::new(placement)),
        Err(reason) => LibraryPartAction::Refused(refusal_sentence(reason)),
    };
    Some(LibraryPartRow {
        part_id: part.name.clone(),
        library: part.library.clone()?,
        meta: if part.also_in.is_empty() {
            part.kind.clone()
        } else {
            format!("{} \u{00b7} {}", part.kind, part.source_name)
        },
        action,
    })
}

/// The shelf section for the parts of the project's model files.
pub(super) fn library_parts_section(
    ui: &mut Ui,
    model: &mut Model,
    rows: &[LibraryPartRow],
) -> Option<LibraryPartRow> {
    if rows.is_empty() {
        return None;
    }
    if !catalog_group_row(
        ui,
        "component-shelf-library-parts",
        ShelfGlyph::Icon(WorkbenchIcon::Models),
        "Library parts",
        rows.len(),
        false,
    ) {
        return None;
    }

    // A kit runs to tens of thousands of parts: only the rows in view are
    // drawn.
    virtual_rows(
        ui,
        "component-shelf-library-part-rows",
        rows.len(),
        |ui, index| {
            let row = &rows[index];
            let placeable = !matches!(row.action, LibraryPartAction::Refused(_));
            let (drawn, offered) = ui
                .add_enabled_ui(placeable, |ui| {
                    let response = nav_row_indented_response(
                        ui,
                        WorkbenchIcon::Models,
                        &row.part_id,
                        false,
                        Some(&row.meta),
                        2,
                    );
                    let drawn = response.clone();
                    match &row.action {
                        // The row stays searchable and stays readable; only the
                        // action is refused, and the refusal says why.
                        LibraryPartAction::Refused(reason) => {
                            response.on_disabled_hover_text(reason.as_str());
                            (drawn, None)
                        }
                        LibraryPartAction::Arm(placement) => {
                            response
                                .dnd_set_drag_payload(SchematicShelfDragPayload::part(placement));
                            let offered = response.on_hover_text(format!(
                                "Click to arm {} or drag it onto the sheet",
                                row.part_id
                            ));
                            (drawn, Some(offered))
                        }
                    }
                })
                .inner;
            // A refused part has no placement to pin, so it carries no pin menu
            // either: the rail must not fill with doors that lead nowhere.
            let Some(response) = offered else {
                return (drawn, None);
            };
            shelf_pin_context_menu(&response, model, &row.entry());
            (drawn, response.clicked().then(|| row.clone()))
        },
    )
}

/// Arms the cursor with a definition the project already holds.
///
/// The same completion the Models workspace shelf performs when it arms a
/// held part, minus that workspace's operation receipt: this click happened
/// on the canvas side, so the armed cursor is the whole story.
fn arm_library_part(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    placement: PartPlacement,
    ctx: &egui::Context,
) {
    let _ = crate::workbench::app::arm_part_placement(model, placement);
    finish_shelf_placement(wb, ctx);
}
