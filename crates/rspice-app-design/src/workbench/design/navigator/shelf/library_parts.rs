//! The shelf's library parts: every part the project's model files hold, as
//! the parts index lists it, armed on a click.

use super::*;

use std::sync::Arc;

use rspice_app_state::workbench::app_state::parts_index::{Catalog, PartForm, PartRow, SourceKey};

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
    /// The part's device class, in the device vocabulary the shelf's
    /// keywords are filed under.
    pub(in crate::workbench::design::navigator) device: String,
    /// The model file holding the part, by the name the Models page gives it.
    pub(in crate::workbench::design::navigator) source: String,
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

/// Every part of the project's model files that `filter` finds, as the
/// Models page finds it, in the order a run looks a name up.
///
/// The "Project library" section below reads the symbol-cell library, not the
/// model files, so this section is the only door such a part has onto the
/// canvas. The RSpice library's bare devices are the shelf's own rows.
pub fn library_part_rows(model: &Model, filter: &str) -> Vec<LibraryPartRow> {
    rows_of(&model.parts_index(), &model.model_library_manager, filter)
}

fn rows_of(index: &Catalog, manager: &ModelLibraryManager, filter: &str) -> Vec<LibraryPartRow> {
    index
        .parts
        .iter()
        .filter(|part| part.source != SourceKey::RSpiceLibrary && part.matches(filter))
        .filter_map(|part| library_part_row(manager, part))
        .collect()
}

/// Every library part as the shelf offers it, worked out once per parts
/// index: its row, with where a click places it, the row as an answer to a
/// search, and what a search reads of it. A kit runs to tens of thousands
/// of parts, so a keystroke only filters and ranks them.
struct EveryPart {
    index: Arc<Catalog>,
    rows: Vec<LibraryPartRow>,
    /// Each row as an answer to a search; its rank is the search's.
    hits: Vec<ShelfHit>,
    /// What the search reads of each row, in lower case.
    said: Vec<String>,
    /// What the shelf ranks each row by, folded.
    terms: Vec<FoldedTerms>,
}

/// Every library part, from the last frame's while the parts index stands.
fn every_part(ctx: &egui::Context, model: &Model) -> Arc<EveryPart> {
    let id = egui::Id::new("workbench.design.component_shelf.every_part");
    let index = model.parts_index();
    if let Some(held) = ctx.data(|data| data.get_temp::<Arc<EveryPart>>(id))
        && Arc::ptr_eq(&held.index, &index)
    {
        return held;
    }
    let manager = &model.model_library_manager;
    let (rows, said): (Vec<_>, Vec<_>) = index
        .parts
        .iter()
        .filter(|part| part.source != SourceKey::RSpiceLibrary)
        .filter_map(|part| {
            Some((
                library_part_row(manager, part)?,
                part.search_text().to_owned(),
            ))
        })
        .unzip();
    let hits = rows
        .iter()
        .map(|row| library_part_hit(row, MatchRank::LAST))
        .collect();
    let terms = rows.iter().map(library_part_terms).collect();
    let made = Arc::new(EveryPart {
        index,
        rows,
        hits,
        said,
        terms,
    });
    ctx.data_mut(|data| data.insert_temp(id, Arc::clone(&made)));
    made
}

/// The shelf's library parts for one filter: every row, and the rows the
/// filter finds as answers to it, kept until the parts index or the filter
/// changes.
pub(super) struct LibraryParts {
    every: Arc<EveryPart>,
    filter: String,
    /// The rows the filter finds, best first, in lookup order within a
    /// rank: each by its place among every row, with its rank. None while
    /// browsing.
    ranked: Vec<(MatchRank, usize)>,
}

impl LibraryParts {
    /// Every row, as the shelf lists them while browsing.
    pub(super) fn rows(&self) -> &[LibraryPartRow] {
        &self.every.rows
    }

    /// The rows the filter finds, as answers to it, best first.
    pub(super) fn hits(&self) -> Vec<(MatchRank, &ShelfHit)> {
        self.ranked
            .iter()
            .map(|&(rank, place)| (rank, &self.every.hits[place]))
            .collect()
    }
}

/// The shelf's library parts for `filter`, from the last frame's where
/// nothing they read has changed. Every row the Models page's search finds
/// for the filter answers it; the rank only orders it among the shelf's
/// other rows.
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
    let query = ShelfQuery::new(filter);
    let ranked = if query.is_empty() {
        Vec::new()
    } else {
        let words = filter
            .split_whitespace()
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        let mut ranked = every
            .said
            .iter()
            .enumerate()
            .filter(|(_, said)| words.iter().all(|word| said.contains(word.as_str())))
            .map(|(place, _)| (library_part_rank(&query, &every.terms[place]), place))
            .collect::<Vec<_>>();
        ranked.sort_by_key(|&(rank, _)| rank);
        ranked
    };
    let made = Arc::new(LibraryParts {
        every,
        filter: filter.to_owned(),
        ranked,
    });
    ctx.data_mut(|data| data.insert_temp(id, Arc::clone(&made)));
    made
}

/// The rows as answers to `query`, best first, in lookup order within a
/// rank. Every row is one the query found, as the Models page finds it; the
/// rank only orders it among the shelf's other rows.
pub(super) fn library_part_hits(query: &ShelfQuery, rows: &[LibraryPartRow]) -> Vec<ShelfHit> {
    let mut hits = rows
        .iter()
        .map(|row| {
            let rank = library_part_rank(query, &library_part_terms(row));
            library_part_hit(row, rank)
        })
        .collect::<Vec<_>>();
    hits.sort_by_key(|hit| hit.rank);
    hits
}

/// One row as an answer to a search that ranks it `rank`.
fn library_part_hit(row: &LibraryPartRow, rank: MatchRank) -> ShelfHit {
    let arm = ShelfArm::Part(Box::new(row.clone()));
    match &row.action {
        // Still listed, so a search for it says why it cannot be placed
        // instead of claiming it does not exist.
        LibraryPartAction::Refused(reason) => ShelfHit {
            rank,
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
            rank,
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

/// What one library part offers a search among the shelf's other rows: its
/// name and file are part numbers and its device class supplies the words.
fn library_part_terms(row: &LibraryPartRow) -> FoldedTerms {
    FoldedTerms::new(&ShelfTerms {
        label: "",
        keywords: device_class_keywords(&row.device),
        part_numbers: &[&row.part_id, &row.source],
    })
}

/// How one library part ranks against a query among the shelf's other rows;
/// a part the query finds only in what it says of itself ranks after every
/// row its name or words find.
fn library_part_rank(query: &ShelfQuery, terms: &FoldedTerms) -> MatchRank {
    query.rank_folded(terms).unwrap_or(MatchRank::LAST)
}

/// The device class a part is filed under: its card's, or a subcircuit's.
fn device_class(manager: &ModelLibraryManager, part: &PartRow) -> String {
    if part.form == PartForm::Subcircuit {
        return SUBCIRCUIT_CLASS.to_owned();
    }
    part.library
        .as_deref()
        .and_then(|library| manager.get_library(library))
        .and_then(|library| {
            library
                .models
                .get(&part.card)
                .or_else(|| library.top_level_models.get(&part.card))
        })
        .map_or_else(|| "unknown".to_owned(), card_device)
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
        device: device_class(manager, part),
        source: part.source_name.clone(),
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
