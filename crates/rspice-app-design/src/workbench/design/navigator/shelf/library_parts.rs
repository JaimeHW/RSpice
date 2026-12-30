//! The shelf's library parts: every part the project's model files hold, as
//! the parts index lists it, armed on a click; the RSpice library's named
//! devices, which a search finds; and every part of the library folders,
//! whose file a click copies into the project first.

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
        LibraryPartAction::CopyThenArm { key, .. } => match copy_into_project(model, &key) {
            Ok((placement, receipt)) => {
                wb.prompt(receipt);
                arm_library_part(model, wb, placement, ctx);
            }
            Err(refusal) => wb.prompt_warning(refusal),
        },
        // A refused row renders disabled, so its click never arrives.
        LibraryPartAction::Refused(_) => {}
    }
}

/// Copy the file of the library folder's part `key` names into the project,
/// and return what placing the project's copy of the part puts on the sheet,
/// and a sentence that says what was done.
pub(crate) fn copy_into_project(
    model: &mut Model,
    key: &str,
) -> Result<(PartPlacement, String), String> {
    let index = model.parts_index();
    let part = index
        .part(key)
        .ok_or_else(|| "The library folder no longer holds this part.".to_owned())?;
    let copied = model.copy_folder_part_into_project(part)?;
    let placement = copied
        .part
        .placement(&model.model_library_manager)
        .ok_or_else(|| format!("{} cannot be placed.", copied.part.name))??;
    Ok((placement, copied.receipt))
}

/// One part of the parts index the shelf can offer, with what a click would
/// do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryPartRow {
    /// The part's name, as a component names it: a family of size bins by
    /// the family's name.
    pub part_id: String,
    /// The library holding the part; empty for a library folder's, which
    /// the project has no copy of.
    pub library: String,
    /// The meta column: what the part is, as the Models page says it, its
    /// key ratings, and the maker of a named device, or the file holding the
    /// part where another file defines one of the same name.
    pub meta: String,
    /// The key ratings `meta` states, each as it reads there.
    pub ratings: Vec<String>,
    /// The maker or the file `meta` ends with, where it names one.
    pub file: Option<String>,
    /// A run reads another copy of the part until one placed from this row
    /// names this one's source.
    pub another_runs: bool,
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

    /// Its meta in `room`, in `font`, for a part that states a rating:
    /// whole, else without what it is, else with its ratings given up from
    /// the last, so a rating reads whole or not at all and no ellipsis
    /// stands for what went. The file, where it names one, goes last of all
    /// and is cut only where it outruns the room alone. `None` for a part
    /// that states no rating, whose meta gives way as any row's does.
    pub(in crate::workbench::design::navigator) fn meta_in(
        &self,
        ui: &Ui,
        font: &egui::FontId,
        room: f32,
    ) -> Option<String> {
        if self.ratings.is_empty() {
            return None;
        }
        let fits = |text: &str| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
                .size()
                .x
                <= room
        };
        if fits(&self.meta) {
            return Some(self.meta.clone());
        }
        for kept in (0..=self.ratings.len()).rev() {
            let line = self.ratings[..kept]
                .iter()
                .map(String::as_str)
                .chain(self.file.as_deref())
                .collect::<Vec<_>>()
                .join(" \u{00b7} ");
            if !line.is_empty() && fits(&line) {
                return Some(line);
            }
        }
        Some(self.file.as_deref().map_or_else(String::new, |file| {
            crate::workbench::design_system::elide_text(ui, file, font, room)
        }))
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
    /// Copy the part's file into the project, then arm the project's copy:
    /// the part is a library folder's.
    CopyThenArm {
        /// The part, by its key in the parts index.
        key: String,
        /// The file's name.
        file: String,
        /// The part as its file has it, which a drag draws.
        placement: Box<PartPlacement>,
    },
    /// No placement exists for this part; the sentence the disabled control
    /// carries.
    Refused(String),
}

/// Every part of the project's model files, every named device of the RSpice
/// library and every part of the library folders that `filter` finds, as every
/// list of parts finds it and in the same order.
///
/// The "Project library" section below reads the symbol-cell library, not the
/// model files, so this section is the only door such a part has onto the
/// canvas. The RSpice library's other parts are the shelf's own rows.
pub fn library_part_rows(model: &Model, filter: &str) -> Vec<LibraryPartRow> {
    let parts = LibraryParts::of(model, filter);
    parts
        .found
        .iter()
        .filter_map(|found| Some(parts.every.row_at(found.place)?.0.clone()))
        .collect()
}

/// Every part the shelf offers of one source: its row, with where a click
/// places it, and the row as an answer to a search.
struct Rows {
    rows: Vec<LibraryPartRow>,
    /// Each row as an answer to a search.
    hits: Vec<ShelfHit>,
    /// Each row's place in the index, ascending.
    places: Vec<usize>,
    /// The rows by the name of their part, and of one name in their order.
    by_name: Vec<usize>,
}

impl Rows {
    fn of(rows: impl Iterator<Item = (usize, LibraryPartRow)>) -> Arc<Self> {
        let (places, rows): (Vec<_>, Vec<_>) = rows.unzip();
        let mut by_name = (0..rows.len()).collect::<Vec<_>>();
        by_name.sort_by(|a, b| rows[*a].part_id.cmp(&rows[*b].part_id));
        Arc::new(Self {
            hits: rows.iter().map(library_part_hit).collect(),
            rows,
            places,
            by_name,
        })
    }

    /// The rows of the parts named `part`, in their order.
    fn named(&self, part: &str) -> impl Iterator<Item = &LibraryPartRow> {
        let first = self
            .by_name
            .partition_point(|row| self.rows[*row].part_id.as_str() < part);
        self.by_name[first..]
            .iter()
            .map(|row| &self.rows[*row])
            .take_while(move |row| row.part_id == part)
    }
}

/// Every part of the project's model files and of the library folders as the
/// shelf offers it, each worked out once per what the parts index lists of
/// it. A kit runs to tens of thousands of parts, so a keystroke only finds
/// and ranks them.
struct EveryPart {
    index: Arc<Catalog>,
    project: Arc<Rows>,
    /// The RSpice library's named devices, which only a search lists.
    devices: Arc<Rows>,
    folders: Arc<Rows>,
}

impl EveryPart {
    /// The parts of `index`, keeping of `last` what the index lists as it
    /// did then.
    fn of(index: Arc<Catalog>, manager: &ModelLibraryManager, last: Option<&Self>) -> Self {
        let project = last.filter(|last| Arc::ptr_eq(&last.index.parts, &index.parts));
        let folders = last.filter(|last| last.index.same_folder_parts(&index));
        Self {
            project: project.map_or_else(
                || {
                    Rows::of(
                        index
                            .in_scope(&SourceKey::All)
                            // The RSpice library's parts are the shelf's own
                            // rows, and a library folder's come after.
                            .filter(|(_, part)| part.source != SourceKey::RSpiceLibrary)
                            .filter(|(_, part)| part.in_folder.is_none())
                            .filter_map(|(place, part)| {
                                Some((place, library_part_row(manager, part)?))
                            }),
                    )
                },
                |last| Arc::clone(&last.project),
            ),
            devices: project.map_or_else(
                || {
                    Rows::of(
                        index
                            .in_scope(&SourceKey::RSpiceLibrary)
                            .filter(|(_, part)| part.is_library_device())
                            .filter_map(|(place, part)| Some((place, device_row(manager, part)?))),
                    )
                },
                |last| Arc::clone(&last.devices),
            ),
            folders: folders.map_or_else(
                || {
                    Rows::of(
                        index.folder_parts().map(|(place, part, placement)| {
                            (place, folder_part_row(part, placement))
                        }),
                    )
                },
                |last| Arc::clone(&last.folders),
            ),
            index,
        }
    }

    /// The row of the part at `place` in the index, and the row as an answer
    /// to a search.
    fn row_at(&self, place: usize) -> Option<(&LibraryPartRow, &ShelfHit)> {
        [&self.project, &self.devices, &self.folders]
            .into_iter()
            .find_map(|of| {
                let row = of.places.binary_search(&place).ok()?;
                Some((&of.rows[row], &of.hits[row]))
            })
    }
}

/// Every part, from the last frame's while the parts index stands.
fn every_part(ctx: &egui::Context, model: &Model) -> Arc<EveryPart> {
    let id = egui::Id::new("workbench.design.component_shelf.every_part");
    let index = model.parts_index();
    let held = ctx.data(|data| data.get_temp::<Arc<EveryPart>>(id));
    if let Some(held) = &held
        && Arc::ptr_eq(&held.index, &index)
    {
        return Arc::clone(held);
    }
    let made = Arc::new(EveryPart::of(
        index,
        &model.model_library_manager,
        held.as_deref(),
    ));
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
        let every = EveryPart::of(model.parts_index(), &model.model_library_manager, None);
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

    /// Every row of the project's model files, as the shelf lists them while
    /// browsing.
    pub(super) fn rows(&self) -> &[LibraryPartRow] {
        &self.every.project.rows
    }

    /// The row a pin or a recent placement of `part` of `library` stands
    /// for, or of the first library that has it where none is named. A
    /// library folder's part is the project's once it is placed.
    pub(super) fn pinned(&self, library: &str, part: &str) -> Option<&LibraryPartRow> {
        let every: &EveryPart = &self.every;
        [&every.project, &every.devices].into_iter().find_map(|of| {
            of.named(part)
                .find(|row| library.is_empty() || row.library == library)
        })
    }

    /// Every row of the library folders, likewise.
    pub(super) fn folder_rows(&self) -> &[LibraryPartRow] {
        &self.every.folders.rows
    }

    /// The parts found, each with its place in the index.
    pub(super) fn found(&self) -> impl Iterator<Item = (usize, &PartRow)> {
        self.found
            .iter()
            .filter_map(|found| Some((found.place, self.every.index.at(found.place)?)))
    }

    /// The parts found as answers to the filter, best first: those of the
    /// project's model files, the named devices and the library folders, and
    /// the RSpice library's others, which `library` holds by place.
    pub(super) fn hits<'a>(
        &'a self,
        library: &'a BTreeMap<usize, ShelfHit>,
    ) -> Vec<(MatchRank, &'a ShelfHit)> {
        self.found
            .iter()
            .filter_map(|found| {
                let hit = match self.every.row_at(found.place) {
                    Some((_, hit)) => hit,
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
        LibraryPartAction::Arm(_) | LibraryPartAction::CopyThenArm { .. } => ShelfHit {
            glyph: ShelfGlyph::Icon(WorkbenchIcon::Models),
            label: row.part_id.clone(),
            meta: Some(row.meta.clone()),
            selected: false,
            drag: shelf_drag_payload(&arm),
            arm,
            // A pin names a part of the project's, which this becomes once
            // it is placed.
            pin: matches!(row.action, LibraryPartAction::Arm(_)).then(|| row.entry()),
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
    let file = (!part.also_in.is_empty()).then(|| part.source_name.clone());
    let ratings = part.key_ratings();
    Some(LibraryPartRow {
        part_id: part.name.clone(),
        library: part.library.clone()?,
        meta: meta_of(&part.kind, &ratings, file.as_deref()),
        ratings,
        file,
        another_runs: !part.runs,
        action,
    })
}

/// One row of a named device of the RSpice library, which names its maker.
fn device_row(manager: &ModelLibraryManager, part: &PartRow) -> Option<LibraryPartRow> {
    let mut row = library_part_row(manager, part)?;
    row.file = part.record.map(|record| record.maker.clone());
    row.meta = meta_of(&part.kind, &row.ratings, row.file.as_deref());
    Some(row)
}

/// One row of a library folder's part, which names its file: a click copies
/// that into the project.
fn folder_part_row(part: &PartRow, placement: &Result<PartPlacement, String>) -> LibraryPartRow {
    let file = &part.source_name;
    let action = match placement {
        Err(reason) => LibraryPartAction::Refused(reason.clone()),
        Ok(placement) => LibraryPartAction::CopyThenArm {
            key: part.key.clone(),
            file: file.clone(),
            placement: Box::new(placement.clone()),
        },
    };
    let ratings = part.key_ratings();
    LibraryPartRow {
        part_id: part.name.clone(),
        library: String::new(),
        meta: meta_of(&part.kind, &ratings, Some(file.as_str())),
        ratings,
        file: Some(file.clone()),
        another_runs: false,
        action,
    }
}

/// A part's meta: what it is, as the Models page says it, its key
/// `ratings`, and `file`, where it names one.
fn meta_of(kind: &str, ratings: &[String], file: Option<&str>) -> String {
    std::iter::once(kind)
        .chain(ratings.iter().map(String::as_str))
        .chain(file)
        .collect::<Vec<_>>()
        .join(" \u{00b7} ")
}

/// Whether the place tool holds the library part `row` lists.
pub(super) fn library_part_armed(model: &Model, row: &LibraryPartRow) -> bool {
    let (LibraryPartAction::Arm(placement) | LibraryPartAction::CopyThenArm { placement, .. }) =
        &row.action
    else {
        return false;
    };
    let editor = &model.schematic.session.editor;
    match placement.as_ref() {
        PartPlacement::NativeDevice {
            component_type,
            variant,
            model: card,
            library,
        } => {
            let tool = Tool::Place(*component_type);
            editor.tool == tool
                && editor.pending_part_model.as_ref().is_some_and(|armed| {
                    armed.tool == tool
                        && armed.model == *card
                        && armed.variant == *variant
                        && armed.library == *library
                })
        }
        PartPlacement::CellInstance(binding) => {
            editor.tool == Tool::Place(ComponentType::CellInstance)
                && editor
                    .pending_library_cell
                    .as_ref()
                    .is_some_and(|armed| armed.binding == **binding)
        }
    }
}

/// What a drag of a library part carries to the sheet.
pub(super) fn library_part_drag(row: &LibraryPartRow) -> Option<SchematicShelfDragPayload> {
    match &row.action {
        LibraryPartAction::Arm(placement) => Some(SchematicShelfDragPayload::part(placement)),
        LibraryPartAction::CopyThenArm { key, placement, .. } => {
            Some(SchematicShelfDragPayload::FolderPart {
                key: key.clone(),
                part: Box::new(SchematicShelfDragPayload::part(placement)),
            })
        }
        LibraryPartAction::Refused(_) => None,
    }
}

/// What a click on a library part does, and a drag, for its hover.
pub(super) fn library_part_hover(row: &LibraryPartRow) -> String {
    let part = &row.part_id;
    match &row.action {
        LibraryPartAction::CopyThenArm { file, .. } => format!(
            "Click to copy {file} from its library folder into the project and arm {part}, or \
             drag it onto the sheet"
        ),
        _ if row.another_runs => format!(
            "Click to arm {part} or drag it onto the sheet. A run uses another copy of {part} \
             now. The part placed names this one, and a run then uses it for every {part} that \
             names no file."
        ),
        _ => format!("Click to arm {part} or drag it onto the sheet"),
    }
}

/// A shelf section for library parts: the project's model files', or the
/// library folders'.
pub(super) fn library_parts_section(
    ui: &mut Ui,
    model: &mut Model,
    title: &'static str,
    rows: &[LibraryPartRow],
) -> Option<LibraryPartRow> {
    if rows.is_empty() {
        return None;
    }
    if !catalog_group_row(
        ui,
        ("component-shelf-library-parts", title),
        ShelfGlyph::Icon(WorkbenchIcon::Models),
        title,
        rows.len(),
        false,
    ) {
        return None;
    }

    // A kit runs to tens of thousands of parts: only the rows in view are
    // drawn.
    VirtualRows::flat(title, rows.len()).show(ui, |ui, index| {
        let row = &rows[index];
        let placeable = !matches!(row.action, LibraryPartAction::Refused(_));
        let (drawn, offered) = ui
            .add_enabled_ui(placeable, |ui| {
                let armed = library_part_armed(model, row);
                let response = library_part_nav_row(ui, row, armed, 2);
                let drawn = response.clone();
                match &row.action {
                    // The row stays searchable and stays readable; only the
                    // action is refused, and the refusal says why.
                    LibraryPartAction::Refused(reason) => {
                        response.on_disabled_hover_text(reason.as_str());
                        (drawn, None)
                    }
                    LibraryPartAction::Arm(_) | LibraryPartAction::CopyThenArm { .. } => {
                        if let Some(payload) = library_part_drag(row) {
                            carry_to_canvas(&response, payload);
                        }
                        (drawn, Some(response.on_hover_text(library_part_hover(row))))
                    }
                }
            })
            .inner;
        // A refused part has no placement to pin, so it carries no pin menu
        // either: the rail must not fill with doors that lead nowhere.
        let Some(response) = offered else {
            return (drawn, None);
        };
        if matches!(row.action, LibraryPartAction::Arm(_)) {
            shelf_pin_context_menu(&response, model, &row.entry());
        }
        (drawn, response.clicked().then(|| row.clone()))
    })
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
