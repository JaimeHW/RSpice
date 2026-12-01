//! A transient's WAV files: one row per `.WAVE` card, under the form's WAV
//! files header, with the file, its bits a sample, its sample rate and its
//! signals, one channel each.
//!
//! A cell is edited where it stands. The Add file… row takes a file's name,
//! then its signals, and the row is set once both are typed. An open Bits
//! cell lists the depths the codec writes, and an open Signals cell the
//! design's signals, narrowed to the one being typed; a click, or the arrows
//! and Enter, take one. An entry the engine would refuse is refused on its
//! cell in the engine's words, keeping what was typed behind the failure
//! mark. A row the run cannot write, such as a path out of the design's
//! folder or any file in the browser, or whose signals name something the
//! design does not hold, carries the same mark, and its reason stands under
//! the table before Run. Delete, or the row menu's Remove, removes the
//! selected rows.

use egui::Ui;
use rspice_core::netlist::wave_file::WAVE_BITS;
use rspice_simulation_contract::design_names::DesignNameKind;
use rspice_simulation_contract::drafts::TranWaveFile;

use super::{FormNames, sub_header_words};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::Problem;
use crate::ui::widgets::table::{
    CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, RowKey, TABLE_EDGE_INSET,
    TableState, fitted_standard_width,
};
use crate::workbench::surfaces::simulate::name_field::{NOTHING_MATCHES, NameList, matching};

const TABLE_ID: &str = "workbench.simulate.transient.wave-files";

/// The last row's words, and the empty table's action.
const ADD: &str = "Add file\u{2026}";

/// The empty table's height: the kit's empty state, its action under it.
const EMPTY_HEIGHT: f32 = 168.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    File,
    Bits,
    Rate,
    Signals,
}

impl Col {
    const ALL: [Self; 4] = [Self::File, Self::Bits, Self::Rate, Self::Signals];

    const fn index(self) -> usize {
        self as usize
    }

    fn at(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    const fn head(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Bits => "Bits",
            Self::Rate => "Rate",
            Self::Signals => "Signals",
        }
    }
}

/// Where a cell stands: a set row, by its place in the transient's list, or
/// the Add file… row under them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Row(usize),
    New,
}

#[derive(Debug, Clone)]
struct OpenCell {
    place: Place,
    col: Col,
    text: String,
    focus: bool,
}

#[derive(Debug, Clone)]
struct RefusedCell {
    place: Place,
    col: Col,
    text: String,
    reason: String,
}

/// What the table keeps between frames.
#[derive(Debug, Clone, Default)]
struct Grid {
    table: TableState,
    /// The cell open for entry.
    open: Option<OpenCell>,
    /// The cell whose last entry was refused, closed.
    refused: Option<RefusedCell>,
    /// The new row, its file taken, while its signals are typed.
    adding: Option<TranWaveFile>,
    /// The row a right-click raised the menu on, and where.
    menu: Option<(usize, egui::Pos2)>,
    /// The open Bits or Signals cell's list.
    list: NameList,
    /// What the open cell held when its list was last lit.
    listed_for: Option<String>,
}

/// The signals a cell lists, split at the commas outside brackets and
/// braces, so `V(a, b)` stays one; a formula's braces are the card's to
/// write.
fn split_signals(text: &str) -> Vec<String> {
    let mut signals = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    let mut push = |current: &mut String| {
        let signal = current.trim();
        let signal = signal
            .strip_prefix('{')
            .and_then(|inner| inner.strip_suffix('}'))
            .unwrap_or(signal)
            .trim();
        if !signal.is_empty() {
            signals.push(signal.to_owned());
        }
        current.clear();
    };
    for character in text.chars() {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                push(&mut current);
                continue;
            }
            _ => {}
        }
        current.push(character);
    }
    push(&mut current);
    signals
}

/// Where the signal being typed starts: after the last comma outside
/// brackets.
fn last_signal_start(text: &str) -> usize {
    let mut depth = 0usize;
    let mut start = 0;
    for (at, character) in text.char_indices() {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => start = at + 1,
            _ => {}
        }
    }
    start
}

/// `text` with `name` in the place of the signal being typed.
fn with_last_signal(text: &str, name: &str) -> String {
    let start = last_signal_start(text);
    if start == 0 {
        name.to_owned()
    } else {
        format!("{} {name}", &text[..start])
    }
}

/// What `col` of `file` holds, as its cell shows it.
fn text_of(file: &TranWaveFile, col: Col) -> String {
    match col {
        Col::File => file.file.clone(),
        Col::Bits => file.bits.clone(),
        Col::Rate => file.rate.clone(),
        Col::Signals => file.signals.join(", "),
    }
}

/// `file` with `text` typed into `col`.
fn with_text(file: &TranWaveFile, col: Col, text: &str) -> TranWaveFile {
    let mut file = file.clone();
    let text = text.trim().to_owned();
    match col {
        Col::File => file.file = text,
        Col::Bits => file.bits = text,
        Col::Rate => file.rate = text,
        Col::Signals => file.signals = split_signals(&text),
    }
    file
}

/// Why the engine refuses what `file` holds besides its signals: the row
/// being added names none yet.
fn refusal_but_signals(file: &TranWaveFile) -> Option<String> {
    TranWaveFile {
        signals: vec!["V(0)".to_owned()],
        ..file.clone()
    }
    .refusal()
}

/// The column an engine refusal of a `.WAVE` card is about.
fn refused_column(reason: &str) -> Col {
    if reason.contains("bits a sample") {
        Col::Bits
    } else if reason.contains("sample rate") {
        Col::Rate
    } else if reason.contains("signal") {
        Col::Signals
    } else {
        Col::File
    }
}

/// Why the run will not write `file`, and the cell that says so: the engine's
/// refusal of its card, the folder it would land in, or the first signal
/// that names what the design does not hold.
fn problem(
    file: &TranWaveFile,
    sheet: Option<&std::path::Path>,
    names: FormNames<'_>,
) -> Option<(Col, String)> {
    if let Some(reason) = file.refusal() {
        return Some((refused_column(&reason), reason));
    }
    if let Some(reason) =
        rspice_simulation::netlist_preparation::wave_files::form_refusal(&file.file, sheet)
    {
        return Some((Col::File, reason));
    }
    file.signals
        .iter()
        .find_map(|signal| names.stale(DesignNameKind::Signal, false, signal))
        .map(|reason| (Col::Signals, format!("{}: {reason}", file.file.trim())))
}

/// A set row's cells, the problem's mark on the cell it is about.
fn stored_cells(file: &TranWaveFile, problem: Option<&(Col, String)>) -> Vec<Cell> {
    Col::ALL
        .map(|col| {
            let text = text_of(file, col);
            let cell = match col {
                Col::Bits | Col::Rate => Cell::number(text),
                Col::File | Col::Signals => Cell::code(text),
            };
            match problem.filter(|(at, _)| *at == col) {
                Some((_, reason)) => cell.marked(Problem::Failure).hint(reason.clone()),
                None => cell,
            }
            .editable()
        })
        .to_vec()
}

/// The Add file… row: the file once taken, its depth and rate, and its
/// signals to type.
fn new_cells(adding: Option<&TranWaveFile>) -> Vec<Cell> {
    match adding {
        None => vec![
            Cell::faint(ADD).editable(),
            Cell::empty(),
            Cell::empty(),
            Cell::empty(),
        ],
        Some(file) => {
            let mut cells = stored_cells(file, None);
            cells[Col::Signals.index()] = Cell::empty().editable();
            cells
        }
    }
}

/// The transient's WAV files under their header: the table, or the kit's
/// empty state while there is none, and under the table each row's reason
/// the run will not write it. `sheet` is the root sheet, whose folder the
/// files land in.
pub(in crate::workbench::surfaces::simulate) fn wave_files(
    ui: &mut Ui,
    files: &mut Vec<TranWaveFile>,
    sheet: Option<&std::path::Path>,
    names: FormNames<'_>,
) {
    let id = egui::Id::new(TABLE_ID);
    let mut grid = ui
        .data(|data| data.get_temp::<Grid>(id))
        .unwrap_or_default();
    sub_header_words(ui, "WAV files", &files.len().to_string());
    if files.is_empty() && grid.adding.is_none() && grid.open.is_none() {
        grid.refused = None;
        let width = ui.available_width();
        ui.allocate_ui(egui::vec2(width, EMPTY_HEIGHT), |ui| {
            crate::workbench::design_system::empty_state_with_actions(
                ui,
                crate::workbench::design_system::WorkbenchIcon::Results,
                "No WAV files",
                "The run writes the signals it names into a WAV file.",
                |ui| {
                    if crate::ui::widgets::Button::new(ADD).show(ui).clicked() {
                        grid.open = Some(OpenCell {
                            place: Place::New,
                            col: Col::File,
                            text: String::new(),
                            focus: true,
                        });
                    }
                },
            );
        });
    } else {
        let problems = files
            .iter()
            .map(|file| problem(file, sheet, names))
            .collect::<Vec<_>>();
        table(ui, &mut grid, files, &problems, names);
        row_menu(ui, &mut grid, files);
        if let Some(refused) = &grid.refused {
            reason_line(ui, &refused.reason);
        }
        for (_, reason) in problems.iter().flatten() {
            reason_line(ui, reason);
        }
    }
    ui.data_mut(|data| data.insert_temp(id, grid));
}

/// One row's reason under the table, behind the failure mark, the mark and
/// the words where a marked cell of its first column has them, across the
/// table's width, wrapped rather than cut.
fn reason_line(ui: &mut Ui, reason: &str) {
    let t = Tokens::get(ui.ctx());
    let side = rspice_ui_kit::widgets::PROBLEM_MARK_SIDE;
    let width = ui.available_width();
    let left = rspice_ui_kit::widgets::PROBLEM_MARK_ADVANCE;
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let first_line = ui.fonts_mut(|fonts| fonts.row_height(&font));
    let galley = ui.painter().layout(
        reason.to_owned(),
        font,
        t.color.text_dim,
        (width - left).max(1.0),
    );
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(width, galley.size().y + 2.0 * tokens::SP_2),
        egui::Sense::hover(),
    );
    let announced = Problem::Failure.announce(reason);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &announced)
    });
    rspice_ui_kit::widgets::paint_problem_mark(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(
                rect.left() + side * 0.5,
                rect.top() + tokens::SP_2 + first_line * 0.5,
            ),
            egui::vec2(side, side),
        ),
        Problem::Failure,
    );
    ui.painter().galley(
        egui::pos2(rect.left() + left, rect.top() + tokens::SP_2),
        galley,
        t.color.text_dim,
    );
}

/// What a press in the table asked for.
enum Act {
    Commit(OpenCell),
    Cancel,
    Open(Place, Col),
    Remove(Vec<usize>),
    Menu(usize, egui::Pos2),
}

fn table(
    ui: &mut Ui,
    grid: &mut Grid,
    files: &mut Vec<TranWaveFile>,
    problems: &[Option<(Col, String)>],
    names: FormNames<'_>,
) {
    let count = files.len() + 1;
    let place_at = |index: usize| match index.cmp(&files.len()) {
        std::cmp::Ordering::Less => Some(Place::Row(index)),
        std::cmp::Ordering::Equal => Some(Place::New),
        std::cmp::Ordering::Greater => None,
    };
    let index_of = |place: Place| match place {
        Place::Row(index) => index,
        Place::New => files.len(),
    };
    for stale in [
        grid.open.as_ref().map(|open| open.place),
        grid.refused.as_ref().map(|refused| refused.place),
    ] {
        if matches!(stale, Some(Place::Row(index)) if index >= files.len()) {
            grid.open = None;
            grid.refused = None;
        }
    }

    let mut cells = files
        .iter()
        .zip(problems)
        .map(|(file, problem)| stored_cells(file, problem.as_ref()))
        .collect::<Vec<_>>();
    cells.push(new_cells(grid.adding.as_ref()));
    if let Some(refused) = &grid.refused
        && let Some(cell) = cells
            .get_mut(index_of(refused.place))
            .and_then(|row| row.get_mut(refused.col.index()))
    {
        *cell = Cell::code(refused.text.clone())
            .marked(Problem::Failure)
            .hint(refused.reason.clone())
            .editable();
    }
    let keys = (0..count as u64).map(RowKey::Number).collect::<Vec<_>>();

    let mut widths = Col::ALL.map(|col| {
        let typed = grid
            .open
            .iter()
            .filter(|open| open.col == col)
            .map(|open| Cell::code(open.text.clone()))
            .collect::<Vec<_>>();
        fitted_standard_width(
            ui,
            col.head(),
            cells
                .iter()
                .filter_map(|row| row.get(col.index()))
                .chain(typed.iter()),
        )
    });
    // The first column's words stand off the table's edge by its inset, not
    // by a cell's padding.
    widths[0] += TABLE_EDGE_INSET - CELL_PAD;
    let columns = [
        Column::words(Col::File.head(), widths[0]),
        Column::number(Col::Bits.head(), widths[1]),
        Column::number(Col::Rate.head(), widths[2]),
        Column::name(Col::Signals.head(), widths[3]),
    ];

    let depths = WAVE_BITS.map(|bits| bits.to_string()).collect::<Vec<_>>();
    let offered = |col: Col| match col {
        Col::Bits => Some(depths.as_slice()),
        Col::Signals => Some(names.names.offered(DesignNameKind::Signal)),
        Col::File | Col::Rate => None,
    };
    let typed_of = |open: &OpenCell| match open.col {
        Col::Signals => open.text[last_signal_start(&open.text)..].trim().to_owned(),
        _ => open.text.trim().to_owned(),
    };
    if let Some(open) = grid.open.as_mut()
        && let Some(all) = offered(open.col)
    {
        let typed = typed_of(open);
        let shown = matching(all, &typed);
        if let Some(name) = grid.list.pressed(ui) {
            open.text = take(open, &name);
        } else {
            if grid.listed_for.as_deref() != Some(open.text.as_str()) {
                grid.list.open_on(&shown, &typed);
                grid.listed_for = Some(open.text.clone());
            }
            if let Some(at) = grid.list.keys(ui, shown.len(), false) {
                open.text = take(open, shown[at]);
            }
        }
    } else {
        grid.list.close();
        grid.listed_for = None;
    }

    let editor = grid.open.as_mut().map(|open| CellEditor {
        row: index_of(open.place),
        column: open.col.index(),
        text: &mut open.text,
        focus: std::mem::take(&mut open.focus),
    });
    let response = DataTable::new(TABLE_ID, &columns, count)
        .state(&mut grid.table)
        .keys(&keys)
        .standard_rows()
        .cell_selection()
        .multi_select()
        .editing(editor)
        .show(ui, |index| cells.get(index).cloned().unwrap_or_default());

    let mut acts = Vec::new();
    match response.edited {
        Some(EditOutcome::Commit) => acts.extend(grid.open.take().map(Act::Commit)),
        Some(EditOutcome::Cancel) => {
            grid.open = None;
            acts.push(Act::Cancel);
        }
        None => {}
    }
    if let Some((index, column)) = response.edit
        && let (Some(place), Some(col)) = (place_at(index), Col::at(column))
    {
        acts.push(Act::Open(place, col));
    }
    if response.delete && grid.open.is_none() {
        let selected = grid
            .table
            .selected_rows()
            .into_iter()
            .filter(|&row| row < files.len())
            .collect::<Vec<_>>();
        if !selected.is_empty() {
            acts.push(Act::Remove(selected));
        }
    }
    if let Some(request) = response.context_menu
        && request.cell.row < files.len()
    {
        acts.push(Act::Menu(request.cell.row, request.position));
    }

    for act in acts {
        match act {
            Act::Commit(cell) => {
                if !close_cell(grid, files, cell) {
                    break;
                }
            }
            Act::Cancel => {
                grid.refused = None;
            }
            Act::Open(place, col) if grid.open.is_none() => open_cell(grid, files, place, col),
            Act::Open(..) => {}
            Act::Remove(rows) => remove_rows(grid, files, &rows),
            Act::Menu(row, position) => {
                grid.menu = Some((row, position));
                ui.ctx().request_repaint();
            }
        }
    }

    if let Some(open) = grid.open.as_ref().filter(|_| grid.list.is_open())
        && let Some(all) = offered(open.col)
        && let Some(field) = ui
            .memory(|memory| memory.focused())
            .and_then(|id| ui.ctx().read_response(id))
            .map(|response| response.rect)
            .filter(|field| ui.max_rect().x_range().contains(field.center().x))
    {
        let typed = typed_of(open);
        let shown = matching(all, &typed);
        let empty = if all.is_empty() {
            "The design has no signals"
        } else {
            NOTHING_MATCHES
        };
        let _ = grid.list.show(
            ui,
            field,
            egui::Id::new((TABLE_ID, "list")),
            &shown,
            &[],
            empty,
        );
    }
}

/// The open cell's text with `name` taken from its list.
fn take(open: &OpenCell, name: &str) -> String {
    match open.col {
        Col::Signals => with_last_signal(&open.text, name),
        _ => name.to_owned(),
    }
}

/// Open the cell at `place` and `col` for entry, holding what it shows.
fn open_cell(grid: &mut Grid, files: &[TranWaveFile], place: Place, col: Col) {
    let text = match (&grid.refused, place) {
        (Some(refused), _) if refused.place == place && refused.col == col => refused.text.clone(),
        (_, Place::Row(index)) => files
            .get(index)
            .map(|file| text_of(file, col))
            .unwrap_or_default(),
        (_, Place::New) => grid
            .adding
            .as_ref()
            .map(|file| text_of(file, col))
            .unwrap_or_default(),
    };
    // The Add file… row takes its file first.
    let col = if place == Place::New && grid.adding.is_none() {
        Col::File
    } else {
        col
    };
    grid.open = Some(OpenCell {
        place,
        col,
        text,
        focus: true,
    });
}

/// Apply the entry `cell` closed with. False when the engine refused it: the
/// cell keeps what was typed behind the failure mark, with the reason.
fn close_cell(grid: &mut Grid, files: &mut Vec<TranWaveFile>, cell: OpenCell) -> bool {
    let refuse = |grid: &mut Grid, reason: String| {
        grid.refused = Some(RefusedCell {
            place: cell.place,
            col: cell.col,
            text: cell.text.clone(),
            reason,
        });
        false
    };
    match cell.place {
        Place::Row(index) => {
            let Some(current) = files.get(index) else {
                return true;
            };
            let edited = with_text(current, cell.col, &cell.text);
            if edited == *current {
                grid.refused = None;
                return true;
            }
            match edited.refusal() {
                Some(reason) => refuse(grid, reason),
                None => {
                    files[index] = edited;
                    grid.refused = None;
                    true
                }
            }
        }
        Place::New => {
            if grid.adding.is_none() && cell.text.trim().is_empty() {
                grid.refused = None;
                return true;
            }
            let adding = grid
                .adding
                .clone()
                .unwrap_or_else(|| TranWaveFile::named(String::new()));
            let adding = with_text(&adding, cell.col, &cell.text);
            if adding.signals.is_empty() {
                if let Some(reason) = refusal_but_signals(&adding) {
                    return refuse(grid, reason);
                }
                grid.refused = None;
                grid.adding = Some(adding);
                // Then its signals.
                grid.open = Some(OpenCell {
                    place: Place::New,
                    col: Col::Signals,
                    text: String::new(),
                    focus: true,
                });
                return false;
            }
            match adding.refusal() {
                Some(reason) => refuse(grid, reason),
                None => {
                    files.push(adding);
                    grid.adding = None;
                    grid.refused = None;
                    true
                }
            }
        }
    }
}

/// Remove the rows at `rows`, by their place in the transient's list.
fn remove_rows(grid: &mut Grid, files: &mut Vec<TranWaveFile>, rows: &[usize]) {
    let mut index = 0;
    files.retain(|_| {
        let keep = !rows.contains(&index);
        index += 1;
        keep
    });
    grid.table.selection = None;
    grid.table.others.clear();
    grid.refused = None;
}

/// The row menu, while it is raised: Remove takes the selected rows, or the
/// row it was raised on.
fn row_menu(ui: &Ui, grid: &mut Grid, files: &mut Vec<TranWaveFile>) {
    let Some((row, position)) = grid.menu else {
        return;
    };
    let menu_id = egui::Id::new((TABLE_ID, "menu"));
    let mut open = true;
    let mut remove = false;
    egui::Popup::new(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        egui::LayerId::new(egui::Order::Foreground, menu_id),
    )
    .kind(egui::PopupKind::Menu)
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        if ui
            .add(egui::Button::new("Remove").shortcut_text("Del"))
            .clicked()
        {
            remove = true;
        }
    });
    if !open || remove {
        grid.menu = None;
    }
    if remove {
        let mut rows = grid
            .table
            .selected_rows()
            .into_iter()
            .filter(|&selected| selected < files.len())
            .collect::<Vec<_>>();
        if !rows.contains(&row) {
            rows = vec![row];
        }
        remove_rows(grid, files, &rows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_lists_signals_at_the_commas_outside_brackets() {
        assert_eq!(
            split_signals("V(out), V(a, b), {V(out)/2}"),
            ["V(out)", "V(a, b)", "V(out)/2"]
        );
        assert_eq!(
            with_last_signal("V(out), V(a", "V(a, b)"),
            "V(out), V(a, b)"
        );
        assert_eq!(with_last_signal("V(o", "V(out)"), "V(out)");
    }
}
