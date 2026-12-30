//! The details panel's Cursors and Markers sections.
//!
//! Cursors is what every trace of the pane the reader works in reads at A,
//! at B and between them, as a kit table: its first row is where each cursor
//! stands, typed in place to move it. A column whose values all print in one
//! unit says so once, in its head. The pane's horizontal cursors follow in a
//! table of their own: the levels in its head, and where each trace crosses
//! them. Markers lists each marker on the pane's X, a line each
//! ([`markers`]).
//!
//! The menu on the first heading drawn adds a cursor or a marker, chooses
//! the base, snaps, copies and exports; a right click on a cursor's column
//! or a marker's line offers its own.
//!
//! While the box on the plot reads A and B ([`super::cursor_box`]), the
//! panel leaves their table out, and with no horizontal cursor to read, the
//! section. The box's menu ([`box_menu`]) offers the rest.
//!
//! What the table reads is kept until a cursor, a marker, the strips or how
//! a value is printed changes, so a frame that changes none of them reads no
//! sample, however many traces the pane has.

use std::sync::Arc;

use egui::Ui;
use rspice_results::number_format::typed::FieldUnit;
use rspice_results::result_presentation::WavePanePresentationKey;
use rspice_ui_kit::panels::inspector::muted_inspector_copy;
use rspice_ui_kit::panels::{panel_bleed, section_header, section_header_action};
use rspice_ui_kit::plot::CursorId;
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::{self, Tokens};
use rspice_ui_kit::widgets::table::{
    CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, TABLE_EDGE_INSET, TableResponse,
    TableState,
};
use rspice_ui_kit::widgets::{
    MENU_FIELD_GAP, menu_button, menu_field, menu_popup, menu_radio_rows, menu_separator,
};

use super::cursor_box::TypedPosition;
use super::cursor_table::{
    ADD_CHOICES, CursorTable, HorizontalSection, ReadingColumn, column_menu, crossings_text,
    cursor_tables, horizontal_section, move_column, pane_table, reading_columns, same_x,
};
use super::dock::{MarkerActions, ReadoutInput};
use super::lanes::EventLaneLayout;
use super::readout::{READOUT_ABSENT, TableRow};
use super::stack::{StripSurface, active_pane};
use super::{ReadoutPolicy, UnitPane};
use crate::session::{HorizontalCursors, ReadingColumnId, ResultViewerState};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

mod markers;

/// The section with nothing to read.
pub const NO_CURSORS: &str =
    "This plot has no cursors. With Cursors switched on above it, click the plot to place A and B.";
/// The tab of a trace's colour leading its row.
const SWATCH_W: f32 = 10.0;
/// Columns before the readings: the swatch and the name.
const LEAD_COLUMNS: usize = 2;
/// The least a trace's name keeps of a narrow panel; the readings scroll
/// under it when they have no more room.
const NAME_LEAST: f32 = 64.0;
/// The least a value's column takes.
const VALUE_LEAST: f32 = 44.0;
/// The widest a crossings cell is drawn; its count leads, so what the clip
/// hides is still counted.
const CROSSINGS_MOST: f32 = 160.0;

/// What the reader asked of the section, for its host to carry out.
#[derive(Default)]
pub struct SectionRequests {
    pub markers: MarkerActions,
    /// The Add choice picked, by its place in [`ADD_CHOICES`].
    pub add: Option<usize>,
    /// Tab-separated text for the clipboard.
    pub copy: Option<String>,
    /// Every strip's readings as tab-separated text, for a file.
    pub export: Option<String>,
}

/// What the sections last read, and of what.
#[derive(Debug, Clone)]
pub(crate) struct Kept {
    of: TableOf,
    shown: Arc<Shown>,
}

/// Everything the sections' words depend on.
#[derive(Debug, Clone, PartialEq)]
struct TableOf {
    generation: u64,
    pane: WavePanePresentationKey,
    /// Each cursor and marker, what it is called and reads, and where it
    /// stands or why it stands nowhere.
    columns: Vec<(ReadingColumnId, String, String, Result<u64, String>)>,
    base: Option<ReadingColumnId>,
    readout: ReadoutPolicy,
    quantity: QuantityPresentationPolicy,
    /// The strip's lanes, as the reader arranged them.
    lanes: Option<EventLaneLayout>,
    /// The families the pane draws as one curve.
    coincident: Arc<Vec<Vec<usize>>>,
    /// Whether the panel reads A and B, and the box on the plot does not.
    cursored: bool,
}

/// What the pane's horizontal cursors last read, and of what. Finding where
/// a trace crosses a level walks every sample it has.
#[derive(Debug, Clone)]
pub(crate) struct KeptLevels {
    of: LevelsOf,
    section: Arc<HorizontalSection>,
}

/// Everything the horizontal cursors' words depend on.
#[derive(Debug, Clone, PartialEq)]
struct LevelsOf {
    generation: u64,
    pane: WavePanePresentationKey,
    levels: [Option<u64>; 2],
    /// How many of the strip's traces have their samples to walk: a stored
    /// one arrives between two frames.
    held: usize,
    readout: ReadoutPolicy,
    quantity: QuantityPresentationPolicy,
}

/// The sections as they are drawn.
#[derive(Debug)]
struct Shown {
    cursors: Option<CursorColumns>,
    markers: Option<markers::Listed>,
}

/// The cursors' table: its readings, and the order and widths of its
/// columns.
#[derive(Debug)]
struct CursorColumns {
    table: CursorTable,
    columns: Vec<ShownColumn>,
    /// The width the widest name takes.
    name_width: f32,
}

/// One column of the drawn table.
#[derive(Debug)]
struct ShownColumn {
    /// Its cell in each of the table's rows.
    cell: usize,
    /// The reading it is, for a cursor's own column.
    reading: Option<usize>,
    head: String,
    /// The unit its values all print in, which its head states for them.
    unit: Option<String>,
    hover: String,
    width: f32,
}

/// What the section draws of `pane` of `model`.
struct Subject<'a> {
    model: usize,
    pane: UnitPane<'a>,
    key: WavePanePresentationKey,
}

/// The pane the section reads: the one the reader works in, else the first
/// of the strip the cursors stand on, else the sheet's first.
fn subject<'a>(state: &ResultViewerState, source: ReadoutInput<'a>) -> Option<Subject<'a>> {
    let models = source.models;
    let place = |model: &super::StripModel| {
        models
            .iter()
            .position(|held| held.analysis_key == model.analysis_key)
    };
    let (model, pane) = active_pane(models, state, StripSurface::Sheet)
        .and_then(|(model, _, pane)| Some((place(model)?, pane)))
        .or_else(|| {
            let model = super::cursor_table::followed_model(state, source)?;
            Some((model, models[model].unit_panes().into_iter().next()?))
        })?;
    let key = WavePanePresentationKey {
        analysis: models[model].analysis_key,
        unit: pane.unit.to_owned(),
    };
    Some(Subject { model, pane, key })
}

/// The cursors and markers that read `subject`'s X.
fn columns_on(
    state: &ResultViewerState,
    source: ReadoutInput<'_>,
    subject: &Subject<'_>,
    t: &Tokens,
) -> Vec<ReadingColumn> {
    let models = source.models;
    let mut columns = reading_columns(state, source, t);
    columns.retain(|column| same_x(&models[column.model], &models[subject.model]));
    columns
}

/// What the section reads of the pane the reader works in, as its table
/// would now; `None` with no cursor or marker on its X.
pub fn readings(
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
    t: &Tokens,
    ctx: Option<&egui::Context>,
) -> Option<CursorTable> {
    let subject = subject(state, source)?;
    let columns = columns_on(state, source, &subject, t);
    (!columns.is_empty())
        .then(|| pane_table(state, source, (subject.model, &subject.pane), columns, ctx))
}

fn levels(state: &ResultViewerState, pane: &WavePanePresentationKey) -> HorizontalCursors {
    state.pane_horizontal_cursors(pane)
}

/// Draw the sections, and return what the reader asked of them.
pub fn show(
    ui: &mut Ui,
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
) -> SectionRequests {
    let mut requests = SectionRequests::default();
    let Some(subject) = subject(state, source) else {
        return requests;
    };
    let t = Tokens::get(ui.ctx());
    let pass = ui.ctx().cumulative_pass_nr();
    let boxed = state.cursor_box.reads_for_panel(&subject.key, pass);
    let columns = columns_on(state, source, &subject, &t);
    let levels = levels(state, &subject.key);
    let levelled = levels.iter().any(Option::is_some);
    let marked = columns.iter().any(|column| !is_cursor(column.id));
    let cursored = !boxed && columns.iter().any(|column| is_cursor(column.id));
    // With nothing placed at all, the Cursors section says how to begin.
    let cursors = cursored || levelled || !boxed && !marked;
    if !cursors && !marked {
        return requests;
    }

    let bases: Vec<(ReadingColumnId, String)> = columns
        .iter()
        .map(|column| (column.id, column.name.clone()))
        .collect();
    let markers = markers::title(state.readout_base, &bases);
    let title = match (cursors, boxed) {
        (true, false) => "Cursors",
        (true, true) => "Y cursors",
        (false, _) => &markers,
    };
    let more = section_header_action(ui, title, "More", true);
    let shown =
        (cursored || marked).then(|| kept_readings(ui, state, source, &subject, columns, cursored));
    menu_popup(&more).show(|ui| {
        add_menu(ui, &mut requests);
        base_menu(ui, state, &bases, marked);
        snap_row(ui, state);
        copy_rows(ui, state, source, !bases.is_empty(), &mut requests);
    });

    let table = shown.as_ref().and_then(|shown| shown.cursors.as_ref());
    if let Some(table) = table {
        paint(ui, state, source, table, &mut requests.markers);
    }
    if levelled {
        let section = kept_levels(state, source, &subject, levels);
        let name_width = table.map_or(0.0, |table| table.name_width);
        paint_horizontal(ui, state, &section, name_width);
    } else if cursors && table.is_none() {
        muted_inspector_copy(ui, NO_CURSORS);
    }
    if let Some(listed) = shown.as_ref().and_then(|shown| shown.markers.as_ref()) {
        if cursors {
            section_header(ui, &markers, None);
        }
        markers::show(ui, state, source, listed, &mut requests.markers);
    }
    requests
}

const fn is_cursor(id: ReadingColumnId) -> bool {
    matches!(id, ReadingColumnId::Cursor(_))
}

/// The menu a right click on the box that reads the cursors opens: where A
/// and B stand, to type, then what the section's own menu offers of them.
pub fn box_menu(
    ui: &mut Ui,
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
) -> SectionRequests {
    let mut requests = SectionRequests::default();
    let mut columns = reading_columns(state, source, &Tokens::get(ui.ctx()));
    columns.retain(|column| is_cursor(column.id));
    for column in &columns {
        position_field(ui, state, source, column, &mut requests.markers);
    }
    menu_separator(ui);
    add_menu(ui, &mut requests);
    snap_row(ui, state);
    copy_rows(ui, state, source, !columns.is_empty(), &mut requests);
    requests
}

/// How wide a field for where a cursor stands is on the box's menu.
const POSITION_FIELD: f32 = 140.0;

/// Where the cursor `column` stands, in a field that moves it: on Enter,
/// which closes the menu too, or once the reader goes on to another.
fn position_field(
    ui: &mut Ui,
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
    column: &ReadingColumn,
    requests: &mut MarkerActions,
) {
    let (ReadingColumnId::Cursor(id), Ok(x)) = (column.id, &column.x) else {
        return;
    };
    let place = usize::from(id == CursorId::B);
    let model = &source.models[column.model];
    let digits = usize::from(source.presentation.displayed_significant_digits().get());
    let typed = state.cursor_box.typed[place].take();
    let was_typed = typed.is_some();
    let TypedPosition { mut text, refused } = typed.unwrap_or_else(|| TypedPosition {
        text: model.format_x(*x, digits, source.quantity_policy),
        refused: None,
    });
    ui.add_space(MENU_FIELD_GAP);
    let field = menu_field(ui, refused.as_deref(), |ui| {
        ui.horizontal(|ui| {
            let letter = egui::RichText::new(&column.name).font(cell_font());
            ui.label(letter.color(column.color));
            ui.add(
                egui::TextEdit::singleline(&mut text)
                    .font(theme::field_mono())
                    .desired_width(POSITION_FIELD),
            )
        })
        .inner
    })
    .on_hover_text(format!(
        "Where cursor {} stands: type a value and press Enter",
        column.name
    ));
    ui.add_space(MENU_FIELD_GAP);
    let changed = field.changed();
    if !was_typed && !changed {
        return;
    }
    let pressed = |key| ui.input(|input| input.key_pressed(key));
    if !field.lost_focus() || pressed(egui::Key::Escape) {
        state.cursor_box.typed[place] = Some(TypedPosition {
            text,
            refused: refused.filter(|_| !changed),
        });
        return;
    }
    let unit = FieldUnit::shown(&model.x_unit, source.quantity_policy);
    match unit.read(&text) {
        Ok(x) => {
            move_column(state, source, column, x, requests);
            if pressed(egui::Key::Enter) {
                ui.close();
            }
        }
        // An entry that does not read stays to be put right.
        Err(reason) => {
            state.cursor_box.typed[place] = Some(TypedPosition {
                text,
                refused: Some(reason),
            });
            field.request_focus();
        }
    }
}

/// What adds a cursor or a marker.
fn add_menu(ui: &mut Ui, requests: &mut SectionRequests) {
    menu_button(ui, "Add", |ui| {
        for (index, choice) in ADD_CHOICES.iter().enumerate() {
            if ui.button(*choice).clicked() {
                requests.add = Some(index);
                ui.close();
            }
        }
    });
}

/// What the differences are read from: of the markers, where any is
/// `marked`, nothing until the reader picks one of `bases`; of the cursors
/// alone, A.
fn base_menu(
    ui: &mut Ui,
    state: &mut ResultViewerState,
    bases: &[(ReadingColumnId, String)],
    marked: bool,
) {
    ui.add_enabled_ui(bases.len() > 1, |ui| {
        menu_button(ui, "Base", |ui| {
            let none = usize::from(marked);
            let mut names = vec!["None"; none];
            names.extend(bases.iter().map(|(_, name)| name.as_str()));
            let picked = bases
                .iter()
                .position(|(id, _)| state.readout_base == Some(*id))
                .map_or(0, |place| place + none);
            if let Some(picked) = menu_radio_rows(ui, &names, picked, false) {
                state.readout_base = picked.checked_sub(none).map(|place| bases[place].0);
            }
        });
    });
}

/// Whether the cursors stand on samples.
fn snap_row(ui: &mut Ui, state: &mut ResultViewerState) {
    let mut snap = state.snap_to_samples;
    if ui
        .checkbox(&mut snap, "Snap to samples")
        .on_hover_text(
            "Stand the cursors and the markers placed from here on retained samples rather \
             than between them",
        )
        .changed()
    {
        state.snap_to_samples = snap;
        ui.close();
    }
}

/// The readings as text: this pane's, where a cursor or a marker is
/// `placed` on it, and every strip's.
fn copy_rows(
    ui: &mut Ui,
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
    placed: bool,
    requests: &mut SectionRequests,
) {
    menu_separator(ui);
    let none = "No cursor or marker is placed";
    let copy = ui
        .add_enabled(placed, egui::Button::new("Copy this pane"))
        .on_hover_text(
            "Copy what this pane's traces read as tab-separated text, as a spreadsheet pastes it",
        )
        .on_disabled_hover_text(none);
    if copy.clicked() {
        let t = Tokens::get(ui.ctx());
        let table = readings(state, source, &t, Some(ui.ctx()));
        requests.copy = table.as_ref().map(CursorTable::tsv);
        ui.close();
    }
    let any = !reading_columns(state, source, &Tokens::get(ui.ctx())).is_empty();
    let every = ui
        .add_enabled(any, egui::Button::new("Copy every strip"))
        .on_hover_text("Copy what every strip on the sheet reads at the cursors and markers")
        .on_disabled_hover_text(none);
    let export = ui
        .add_enabled(any, egui::Button::new("Export every strip\u{2026}"))
        .on_hover_text("Save what every strip on the sheet reads at the cursors and markers")
        .on_disabled_hover_text(none);
    if every.clicked() || export.clicked() {
        let text = every_strip(state, source, ui.ctx());
        if every.clicked() {
            requests.copy = Some(text);
        } else {
            requests.export = Some(text);
        }
        ui.close();
    }
}

/// What every strip on the sheet reads, a table after another where the
/// strips have different X quantities.
fn every_strip(
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
    ctx: &egui::Context,
) -> String {
    cursor_tables(state, source, &Tokens::get(ctx), Some(ctx))
        .iter()
        .map(CursorTable::tsv)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The words a table cell prints in, for sizing a column to them.
fn cell_font() -> egui::FontId {
    theme::mono(tokens::FS_1, FontWeight::Regular)
}

fn text_width(ui: &Ui, text: &str) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), cell_font(), egui::Color32::WHITE)
        .size()
        .x
}

/// What the panel reads of `columns`, A and B among them only where it is
/// `cursored`: as last read while nothing it reads changed.
fn kept_readings(
    ui: &Ui,
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
    subject: &Subject<'_>,
    columns: Vec<ReadingColumn>,
    cursored: bool,
) -> Arc<Shown> {
    let analysis = subject.key.analysis;
    let of = TableOf {
        generation: source.models_generation,
        pane: subject.key.clone(),
        columns: columns
            .iter()
            .map(|column| {
                (
                    column.id,
                    column.label.clone(),
                    column.reads.clone(),
                    column.x.clone().map(f64::to_bits),
                )
            })
            .collect(),
        base: state.readout_base,
        readout: source.presentation,
        quantity: source.quantity_policy,
        lanes: state.event_lanes.get(&analysis).cloned(),
        coincident: super::pane::coincident_members(ui.ctx(), analysis, subject.pane.unit),
        cursored,
    };
    if let Some(kept) = state.cursor_section.as_ref().filter(|kept| kept.of == of) {
        return Arc::clone(&kept.shown);
    }
    let base = state.readout_base;
    let placed = columns.iter().find_map(|column| column.x.clone().ok());
    let marked = columns.iter().any(|column| !is_cursor(column.id));
    let own: Vec<ReadingColumn> = columns
        .iter()
        .filter(|column| cursored && is_cursor(column.id))
        .cloned()
        .collect();
    let mut read = |columns: Vec<ReadingColumn>| {
        let pane = (subject.model, &subject.pane);
        pane_table(state, source, pane, columns, Some(ui.ctx()))
    };
    // The cursors' difference is between the two of them, whatever the
    // markers' are read from.
    let cursors = cursored.then(|| read(own));
    let markers = marked.then(|| read(columns));

    // Samples still being read off the frame have no value yet: the tables
    // are read again until they have. Any other trace that reads nothing has
    // nothing where the cursors stand.
    let model = &source.models[subject.model];
    let absent = || {
        cursors
            .iter()
            .chain(&markers)
            .flat_map(CursorTable::rows)
            .any(|row| row.cells.iter().all(|cell| cell == READOUT_ABSENT))
    };
    let awaits = |x: f64| model.traces.iter().any(|trace| trace.awaits_samples(x));
    let reading = model.reading || absent() && placed.is_some_and(awaits);
    let shown = Arc::new(Shown {
        cursors: cursors.map(|table| lay_out(ui, table)),
        markers: markers.map(|table| markers::lay_out(ui, source, (subject.model, base), table)),
    });
    state.cursor_section = (!reading).then(|| {
        Box::new(Kept {
            of,
            shown: Arc::clone(&shown),
        })
    });
    shown
}

/// What `levels` read of `subject`'s pane: as last read while nothing they
/// read changed.
fn kept_levels(
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
    subject: &Subject<'_>,
    levels: HorizontalCursors,
) -> Arc<HorizontalSection> {
    let model = &source.models[subject.model];
    let of = LevelsOf {
        generation: source.models_generation,
        pane: subject.key.clone(),
        levels: levels.map(|level| level.map(f64::to_bits)),
        held: subject
            .pane
            .traces
            .iter()
            .filter_map(|index| model.traces.get(*index))
            .filter(|trace| trace.visible && trace.held().is_some())
            .count(),
        readout: source.presentation,
        quantity: source.quantity_policy,
    };
    if let Some(kept) = state.cursor_levels.as_ref().filter(|kept| kept.of == of) {
        return Arc::clone(&kept.section);
    }
    let section = Arc::new(horizontal_section(source, &subject.key, levels));
    state.cursor_levels = Some(Box::new(KeptLevels {
        of,
        section: Arc::clone(&section),
    }));
    section
}

/// Order the cursors' columns, A and B and then their difference, state a
/// column's one unit in its head, and size each to what it holds.
fn lay_out(ui: &Ui, table: CursorTable) -> CursorColumns {
    let readings = table.columns.len();
    let base = table.columns[table.base].name.clone();
    let mut order: Vec<(usize, Option<usize>)> = (0..readings).map(|at| (at, Some(at))).collect();
    order.extend(
        (0..readings)
            .filter_map(|at| table.difference_cell(at))
            .map(|cell| (cell, None)),
    );
    let columns = order
        .into_iter()
        .map(|(cell, reading)| {
            let name = match reading {
                Some(column) => table.columns[column].name.clone(),
                None => format!(
                    "{}\u{2212}{base}",
                    table.columns[table.deltas[cell - readings]].name
                ),
            };
            let unit = common_unit(table.rows().map(|row| &row.cells[cell]));
            let head = unit
                .as_ref()
                .map_or_else(|| name.clone(), |unit| format!("{name} ({unit})"));
            let widest = table
                .rows()
                .map(|row| match &unit {
                    Some(_) => figure(&row.cells[cell]),
                    None => row.cells[cell].as_str(),
                })
                .chain([head.as_str(), table.x_cells[cell].as_str()])
                .map(|text| text_width(ui, text))
                .fold(0.0_f32, f32::max);
            let hover = match reading {
                Some(column) => table.columns[column].hover.clone(),
                None => format!(
                    "What each trace changes from {base} to {}, and over it how far apart they \
                     stand",
                    table.columns[table.deltas[cell - readings]].name
                ),
            };
            ShownColumn {
                cell,
                reading,
                head,
                unit,
                hover,
                width: (widest + CELL_PAD * 2.0).max(VALUE_LEAST),
            }
        })
        .collect();
    let name_width = table
        .rows()
        .map(|row| row.name.as_str())
        .chain(["Trace", table.x_label.as_str()])
        .map(|text| text_width(ui, text))
        .fold(0.0_f32, f32::max)
        + CELL_PAD * 2.0;
    CursorColumns {
        table,
        columns,
        name_width,
    }
}

/// The unit every printed value of a column ends in, prefix and all, when
/// they all end in one. A value with none, or two that differ, leaves each
/// to say its own.
fn common_unit<'a>(cells: impl Iterator<Item = &'a String>) -> Option<String> {
    let mut common: Option<&str> = None;
    for cell in cells.filter(|cell| *cell != READOUT_ABSENT) {
        let (_, unit) = cell.rsplit_once(' ')?;
        let is_unit = unit
            .chars()
            .next()
            .is_some_and(|first| !first.is_ascii_digit());
        if !is_unit || common.is_some_and(|held| held != unit) {
            return None;
        }
        common = Some(unit);
    }
    common.map(str::to_owned)
}

/// A printed value without its unit, for a column whose head states it.
fn figure(cell: &str) -> &str {
    cell.rsplit_once(' ').map_or(cell, |(figure, _)| figure)
}

/// A trace's row leads with a tab of its colour, so a reader ties the row
/// to its curve without matching names.
fn swatch_cell(color: egui::Color32) -> Cell {
    Cell::empty().wash(color)
}

/// A printed reading as a cell: a number, or the mark for nothing read.
fn reading_cell(text: &str) -> Cell {
    if text == READOUT_ABSENT {
        Cell::absent()
    } else {
        Cell::quantity(text)
    }
}

/// Where a cursor or a marker stands as the reader types it in its cell, and
/// as it read when they began.
#[derive(Clone)]
struct XDraft {
    /// The table's reading column.
    column: ReadingColumnId,
    text: String,
    seed: String,
    focus: bool,
    /// The text that was not taken, and why.
    refused: Option<(String, String)>,
}

impl XDraft {
    fn id(table_id: &str) -> egui::Id {
        egui::Id::new((table_id, "x-draft"))
    }

    /// What is being typed in the table `table_id`, of a reading it still
    /// has.
    fn held(ui: &Ui, table_id: &str, table: &CursorTable) -> Option<Self> {
        ui.data(|data| data.get_temp::<Self>(Self::id(table_id)))
            .filter(|draft| place_of(table, draft.column).is_some())
    }

    fn keep(ui: &Ui, table_id: &str, draft: Option<Self>) {
        ui.data_mut(|data| match draft {
            Some(draft) => {
                data.insert_temp(Self::id(table_id), draft);
            }
            None => {
                data.remove::<Self>(Self::id(table_id));
            }
        });
    }

    /// Why what is typed was not taken, until it is changed.
    fn refusal(&self) -> Option<String> {
        let (text, reason) = self.refused.as_ref()?;
        (*text == self.text).then(|| reason.clone())
    }
}

/// The place of the reading `id` among `table`'s columns.
fn place_of(table: &CursorTable, id: ReadingColumnId) -> Option<usize> {
    table.columns.iter().position(|column| column.id == id)
}

/// Answer what the reader did to a cell that says where a reading stands:
/// Enter, or a click elsewhere, moves the reading to the X typed for it, and
/// the cell of the reading `opened` opens for entry.
fn answer_entry(
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
    table: &CursorTable,
    (response, opened): (&TableResponse, Option<usize>),
    draft: &mut Option<XDraft>,
    requests: &mut MarkerActions,
) {
    if let Some((open, outcome)) = response.take_closed(draft)
        && outcome != EditOutcome::Cancel
        && open.text.trim() != open.seed.trim()
        && let Some(reading) = place_of(table, open.column).map(|column| &table.columns[column])
    {
        // The X is read in the unit the table prints it in.
        let unit = FieldUnit::shown(&source.models[reading.model].x_unit, source.quantity_policy);
        match unit.read(&open.text) {
            Ok(x) => move_column(state, source, reading, x, requests),
            // An entry that does not read stays open to be put right.
            Err(reason) => {
                *draft = Some(XDraft {
                    focus: true,
                    refused: Some((open.text.clone(), reason)),
                    ..open
                });
            }
        }
    }
    // Another cell waits while one that does not read is still open.
    let unread = response.edited.is_some() && draft.is_some();
    if !unread
        && let Some(column) = opened
        && table.columns[column].x.is_ok()
    {
        let seed = table.x_cells[column].clone();
        *draft = Some(XDraft {
            column: table.columns[column].id,
            text: seed.clone(),
            seed,
            focus: true,
            refused: None,
        });
    }
}

/// The menu of the reading a right click in the table `table_id` `asked`
/// for, and where; it stays open until the reader is done with it.
fn reading_menu(
    ui: &Ui,
    table_id: &str,
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
    table: &CursorTable,
    asked: Option<(usize, egui::Pos2)>,
    requests: &mut MarkerActions,
) {
    let menu = egui::Id::new((table_id, "reading-menu"));
    let ctx = ui.ctx().clone();
    // The menu opens from the layer it is asked on: egui hides every
    // tooltip on a layer that holds an open menu, so a menu naming its own
    // layer would never say why a greyed row is greyed.
    let layer = ui.layer_id();
    if let Some((column, position)) = asked {
        let id = table.columns[column].id;
        ctx.data_mut(|data| data.insert_temp(menu, (id, position)));
        egui::Popup::open_id(&ctx, menu);
    }
    if egui::Popup::is_id_open(&ctx, menu)
        && let Some((id, position)) =
            ctx.data(|data| data.get_temp::<(ReadingColumnId, egui::Pos2)>(menu))
        && let Some(column) = place_of(table, id)
    {
        rspice_ui_kit::widgets::menu_popup_at(
            menu,
            ctx.clone(),
            egui::PopupAnchor::Position(position),
            layer,
        )
        .open_memory(None)
        .show(|ui| column_menu(ui, state, source, table, column, requests));
    }
}

/// The width the name column takes beside `values`: what the panel leaves
/// it, never less than a short name's. A table runs to the panel's edges.
fn name_room(ui: &Ui, values: f32) -> f32 {
    let table = panel_bleed(ui, ui.available_rect_before_wrap()).intersect(ui.clip_rect());
    (table.width() - SWATCH_W - values).max(NAME_LEAST)
}

fn paint(
    ui: &mut Ui,
    state: &mut ResultViewerState,
    source: ReadoutInput<'_>,
    shown: &CursorColumns,
    requests: &mut MarkerActions,
) {
    let table = &shown.table;
    // The last column keeps the table's edge inset past its values.
    let past = TABLE_EDGE_INSET - CELL_PAD;
    let values: f32 = shown.columns.iter().map(|column| column.width).sum::<f32>() + past;
    let last = shown.columns.len().saturating_sub(1);
    let mut columns = vec![
        Column::words("", SWATCH_W).unsortable(),
        Column::words("Trace", name_room(ui, values)).unsortable(),
    ];
    columns.extend(shown.columns.iter().enumerate().map(|(index, column)| {
        let width = column.width + if index == last { past } else { 0.0 };
        Column::number(&column.head, width)
            .unsortable()
            .tooltip(&column.hover)
    }));

    let x_row = || {
        let mut cells = vec![Cell::empty(), Cell::text(&table.x_label)];
        cells.extend(shown.columns.iter().map(|column| {
            let x = &table.x_cells[column.cell];
            match column.reading.map(|reading| &table.columns[reading].x) {
                Some(Ok(_)) => Cell::quantity(x)
                    .editable()
                    .hint("Click to type where it stands; right-click for its menu"),
                Some(Err(why)) => Cell::text(why),
                None => match &table.reciprocal {
                    Some(reciprocal) => reading_cell(x).hint(reciprocal),
                    None => reading_cell(x),
                },
            }
        }));
        cells
    };
    let slope = |row: &TableRow, column: &ShownColumn| {
        (table.pair && column.reading.is_none())
            .then(|| row.cells.last())
            .flatten()
            .filter(|slope| *slope != READOUT_ABSENT)
            .map(|slope| format!("Slope {slope}"))
    };
    let rows: Vec<&TableRow> = table.rows().collect();
    let trace_row = |row: &TableRow| {
        let mut cells = vec![swatch_cell(row.swatch), Cell::text(&row.name)];
        cells.extend(shown.columns.iter().map(|column| {
            let text = &row.cells[column.cell];
            let cell = match &column.unit {
                Some(_) if text != READOUT_ABSENT => Cell::number(figure(text)),
                _ => reading_cell(text),
            };
            match slope(row, column) {
                Some(slope) => cell.hint(slope),
                None => cell,
            }
        }));
        cells
    };

    const ID: &str = "rspice.results.cursor-section";
    let state_id = egui::Id::new(ID);
    let mut table_state = ui
        .data(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    let mut draft = XDraft::held(ui, ID, table);
    let refusal = draft.as_ref().and_then(XDraft::refusal);
    let editor = draft.as_mut().and_then(|draft| {
        let reading = place_of(table, draft.column)?;
        let column = shown
            .columns
            .iter()
            .position(|column| column.reading == Some(reading))?;
        Some(CellEditor {
            row: 0,
            column: column + LEAD_COLUMNS,
            text: &mut draft.text,
            focus: std::mem::take(&mut draft.focus),
        })
    });
    let response = DataTable::new(ID, &columns, rows.len() + 1)
        .state(&mut table_state)
        .freeze(LEAD_COLUMNS)
        .editing(editor)
        .editor_refusal(refusal.as_deref())
        .show(ui, |row| match row.checked_sub(1) {
            None => x_row(),
            Some(row) => trace_row(rows[row]),
        });
    ui.data_mut(|data| data.insert_temp(state_id, table_state));

    let reading_at = |column: usize| {
        let place = column.checked_sub(LEAD_COLUMNS)?;
        shown.columns.get(place)?.reading
    };
    let opened = response
        .edit
        .filter(|(row, _)| *row == 0)
        .and_then(|(_, column)| reading_at(column));
    answer_entry(
        state,
        source,
        table,
        (&response, opened),
        &mut draft,
        requests,
    );
    XDraft::keep(ui, ID, draft);
    let asked = response
        .context_menu
        .and_then(|asked| Some((asked.cell.column.and_then(reading_at)?, asked.position)));
    reading_menu(ui, ID, state, source, table, asked, requests);
}

/// The pane's horizontal cursors: each level in its column's head, where
/// each trace crosses it below, and how far apart two levels stand as the
/// table's last row. A right click removes them.
fn paint_horizontal(
    ui: &mut Ui,
    state: &mut ResultViewerState,
    section: &HorizontalSection,
    name_width: f32,
) {
    let width = |level: usize| {
        section
            .rows
            .iter()
            .filter_map(|row| row.crossings.get(level))
            .map(|listed| text_width(ui, &crossings_text(listed)))
            .chain([text_width(ui, &section.levels[level])])
            .fold(0.0_f32, f32::max)
            .min(CROSSINGS_MOST)
            + CELL_PAD * 2.0
    };
    let widths: Vec<f32> = (0..section.levels.len()).map(width).collect();
    let mut columns = vec![
        Column::words("", SWATCH_W).unsortable(),
        Column::words(
            "Trace",
            name_room(ui, widths.iter().sum()).min(name_width.max(120.0)),
        )
        .unsortable(),
    ];
    columns.extend(section.levels.iter().zip(&widths).map(|(level, width)| {
        Column::words(level, *width)
            .unsortable()
            .tooltip("Where each trace crosses the level, counted, in X order")
    }));
    let apart = usize::from(section.apart.is_some());
    const ID: &str = "rspice.results.horizontal-section";
    let state_id = egui::Id::new(ID);
    let mut table_state = ui
        .data(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    let response = DataTable::new(ID, &columns, section.rows.len() + apart)
        .state(&mut table_state)
        .freeze(LEAD_COLUMNS)
        .show(ui, |row| {
            let mut cells = match section.rows.get(row) {
                Some(row) => {
                    let mut cells = vec![swatch_cell(row.swatch), Cell::text(&row.name)];
                    cells.extend(
                        row.crossings
                            .iter()
                            .map(|listed| Cell::text(crossings_text(listed))),
                    );
                    cells
                }
                None => vec![
                    Cell::empty(),
                    Cell::text("\u{394}Y"),
                    Cell::quantity(section.apart.as_deref().unwrap_or(READOUT_ABSENT)),
                ],
            };
            cells.resize_with(columns.len(), Cell::empty);
            cells
        });
    ui.data_mut(|data| data.insert_temp(state_id, table_state));
    crate::presentation::table_row_menu(
        ui,
        "waves.horizontal-cursors",
        response.context_menu,
        |ui, _| {
            if ui.button("Remove the horizontal cursors").clicked() {
                state.horizontal_cursors.remove(&section.pane);
                ui.close();
            }
        },
    );
}

#[cfg(test)]
mod tests;
