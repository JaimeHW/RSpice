//! A transient's WAV files: one row per `.WAVE` card, under the form's WAV
//! files header, with the file, its bits a sample, its sample rate and its
//! signals, one channel each.
//!
//! A cell is edited where it stands. The Add file… row takes a file's name,
//! then its signals, and the row is set once both are typed. An open Bits
//! cell lists the depths the codec writes, and an open Signals cell the
//! design's signals, narrowed to the one being typed; a click, or the arrows
//! and Enter, take one. An entry the engine would refuse is refused on its
//! cell, keeping what was typed behind the failure mark with the reason. A
//! row the run cannot write, such as a path out of the design's folder or
//! any file in the browser, or whose signals name something the design does
//! not hold, carries the same mark and reason on the cell at fault, as the
//! other Simulate tables mark a row; what the plan refuses the transient
//! for stands once, over the form. Delete, or the row menu's Remove, removes
//! the selected rows, one whose signals are not typed yet among them, and
//! Escape in its Signals cell gives such a row up. With no file, the section
//! says so, with an Add file… button, held tight under its header.
//!
//! Each transient has a table of its own, so what is half typed in one is
//! there when the reader comes back to it and in no other.

use std::collections::HashMap;

use egui::Ui;
use rspice_core::netlist::wave_file::WAVE_BITS;
use rspice_simulation_contract::design_names::DesignNameKind;
use rspice_simulation_contract::drafts::{TranWaveFile, WaveFileSetting};

use super::{FormNames, sub_header_words};
use crate::product::AnalysisInstanceId;
use crate::ui::widgets::Problem;
use crate::ui::widgets::table::{
    CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, RowKey, TABLE_EDGE_INSET,
    TableState, fitted_standard_width, reading_runs,
};
use crate::workbench::surfaces::simulate::name_field::{NOTHING_MATCHES, NameList, matching};

const TABLE_ID: &str = "workbench.simulate.transient.wave-files";

/// The last row's words, and the empty section's action.
const ADD: &str = "Add file\u{2026}";

/// The digits a rate is shown to: a WAV file holds whole hertz, up to ten
/// digits of them, so a rate shows every digit it keeps.
const RATE_DIGITS: usize = 10;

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

impl Grid {
    /// How many of the table's rows Delete and the row menu reach: the set
    /// ones, and the new one once it holds a file.
    fn removable(&self, files: &[TranWaveFile]) -> usize {
        files.len() + usize::from(self.adding.is_some())
    }

    /// Escape in the open cell: it closes without its text. Left at the
    /// signals it still needs, the new row goes with it.
    fn cancel(&mut self) {
        let signals_of_new = self
            .open
            .take()
            .is_some_and(|open| open.place == Place::New && open.col == Col::Signals);
        if signals_of_new {
            self.adding = None;
        }
        self.refused = None;
    }
}

/// The WAV files' table of each transient whose form was drawn.
#[derive(Debug, Clone, Default)]
pub struct WaveFileTables(HashMap<AnalysisInstanceId, Grid>);

impl WaveFileTables {
    /// What the table of an analysis that `stands` last refused and why,
    /// while its cell still shows it.
    pub(in crate::workbench::surfaces::simulate) fn refused_field(
        &self,
        stands: impl Fn(AnalysisInstanceId) -> bool,
    ) -> Option<String> {
        let refused = self
            .0
            .iter()
            .filter(|(analysis, _)| stands(**analysis))
            .find_map(|(_, grid)| grid.refused.as_ref())?;
        let reason = super::super::drafts::not_taken(&refused.text, &refused.reason);
        Some(format!("WAV files: {reason}"))
    }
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

/// Why the run will not write `file`, and the cell that says so: the engine's
/// refusal of its card, the folder it would land in, or the first signal
/// that names what the design does not hold.
fn problem(
    file: &TranWaveFile,
    design: Option<&std::path::Path>,
    names: FormNames<'_>,
) -> Option<(Col, String)> {
    if let Some((setting, reason)) = file.refusal_at() {
        let col = match setting {
            WaveFileSetting::File => Col::File,
            WaveFileSetting::Bits => Col::Bits,
            WaveFileSetting::Rate => Col::Rate,
            WaveFileSetting::Signals => Col::Signals,
        };
        return Some((col, reason));
    }
    if let Some(reason) =
        rspice_simulation::netlist_preparation::wave_files::form_refusal(&file.file, design)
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
                Col::Bits => Cell::number(text),
                Col::Rate => rate_cell(&text),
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

/// A sample rate as the other Simulate tables show a value: the number in
/// the primary text and its unit muted, `44.1 kHz`, at the whole hertz the
/// file holds. A rate that does not read as a number shows as it was typed.
fn rate_cell(text: &str) -> Cell {
    match rspice_results::spice_value::parse_spice_value_checked(text.trim()) {
        Ok(rate) if rate.is_finite() => {
            let shown = rspice_results::number_format::fmt_reading(rate.round(), "Hz", RATE_DIGITS);
            Cell::runs(reading_runs(&shown, "Hz"))
        }
        _ => Cell::number(text),
    }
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

/// The WAV files of the transient `analysis` under their header: the table,
/// or while there is none the kit's compact empty state, which takes no more
/// height than its words and button. `design` is the design's file, whose
/// folder the files land in.
pub(in crate::workbench::surfaces::simulate) fn wave_files(
    ui: &mut Ui,
    analysis: AnalysisInstanceId,
    tables: &mut WaveFileTables,
    files: &mut Vec<TranWaveFile>,
    design: Option<&std::path::Path>,
    names: FormNames<'_>,
) {
    let id = format!("{TABLE_ID}.{analysis}");
    let grid = tables.0.entry(analysis).or_default();
    sub_header_words(ui, "WAV files", &files.len().to_string());
    // What the run refuses of the files, under their header; the table marks
    // the cell it is about.
    if let Some(reason) =
        crate::workbench::surfaces::simulate::drafts::take_field_refusal(ui, "WAV files")
    {
        super::refusal_line(ui, &reason);
    }
    if files.is_empty() && grid.adding.is_none() && grid.open.is_none() {
        grid.refused = None;
        crate::workbench::design_system::compact_empty_state_with_actions(
            ui,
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
    } else {
        let problems = files
            .iter()
            .map(|file| problem(file, design, names))
            .collect::<Vec<_>>();
        table(ui, &id, grid, files, &problems, names);
        row_menu(ui, &id, grid, files);
    }
}

/// What a press in the table asked for.
enum Act {
    /// The cell closed with its text: by Enter or Tab, or by being left.
    Commit(OpenCell, EditOutcome),
    Open(Place, Col),
    Remove(Vec<usize>),
    Menu(usize, egui::Pos2),
}

fn table(
    ui: &mut Ui,
    id: &str,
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
    let response = DataTable::new(id, &columns, count)
        .state(&mut grid.table)
        .keys(&keys)
        .standard_rows()
        .cell_selection()
        .multi_select()
        .editing(editor)
        .show(ui, |index| cells.get(index).cloned().unwrap_or_default());

    let mut acts = Vec::new();
    match response.edited {
        Some(outcome @ (EditOutcome::Commit | EditOutcome::Left)) => {
            acts.extend(grid.open.take().map(|cell| Act::Commit(cell, outcome)))
        }
        Some(EditOutcome::Cancel) => grid.cancel(),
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
            .filter(|&row| row < grid.removable(files))
            .collect::<Vec<_>>();
        if !selected.is_empty() {
            acts.push(Act::Remove(selected));
        }
    }
    if let Some(request) = response.context_menu
        && request.cell.row < grid.removable(files)
    {
        acts.push(Act::Menu(request.cell.row, request.position));
    }

    for act in acts {
        match act {
            Act::Commit(cell, outcome) => {
                if !close_cell(grid, files, cell, outcome) {
                    break;
                }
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
        let _ = grid
            .list
            .show(ui, field, egui::Id::new((id, "list")), &shown, &[], empty);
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
fn close_cell(
    grid: &mut Grid,
    files: &mut Vec<TranWaveFile>,
    cell: OpenCell,
    outcome: EditOutcome,
) -> bool {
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
                // Then its signals, unless the reader went elsewhere.
                if outcome == EditOutcome::Left {
                    return true;
                }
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

/// Remove the rows at `rows`, by their place in the transient's list, the
/// new row after it.
fn remove_rows(grid: &mut Grid, files: &mut Vec<TranWaveFile>, rows: &[usize]) {
    if rows.contains(&files.len()) {
        grid.adding = None;
    }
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
fn row_menu(ui: &Ui, id: &str, grid: &mut Grid, files: &mut Vec<TranWaveFile>) {
    let Some((row, position)) = grid.menu else {
        return;
    };
    let menu_id = egui::Id::new((id, "menu"));
    let mut open = true;
    let mut remove = false;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        ui.layer_id(),
    )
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
            .filter(|&selected| selected < grid.removable(files))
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

    /// A row whose file is named and whose signals are not is given up by
    /// Escape where its signals go, and by Delete, and is left standing when
    /// the reader goes elsewhere.
    #[test]
    fn a_row_not_finished_can_be_given_up() {
        let named = || {
            let mut grid = Grid::default();
            let cell = OpenCell {
                place: Place::New,
                col: Col::File,
                text: "out.wav".to_owned(),
                focus: false,
            };
            close_cell(&mut grid, &mut Vec::new(), cell, EditOutcome::Commit);
            assert!(grid.adding.is_some());
            grid
        };
        let mut grid = named();
        assert_eq!(grid.open.as_ref().map(|open| open.col), Some(Col::Signals));
        grid.cancel();
        assert!(grid.adding.is_none() && grid.open.is_none());

        // Escape in its file's cell only puts the name back.
        let mut grid = named();
        open_cell(&mut grid, &[], Place::New, Col::File);
        grid.cancel();
        assert!(grid.adding.is_some());

        let mut files = vec![TranWaveFile::named("first.wav".to_owned())];
        assert_eq!(grid.removable(&files), 2);
        remove_rows(&mut grid, &mut files, &[1]);
        assert!(grid.adding.is_none());
        assert_eq!(files.len(), 1);

        let mut grid = named();
        let signals = grid.open.take().expect("the Signals cell opened");
        close_cell(&mut grid, &mut files, signals, EditOutcome::Left);
        assert!(grid.adding.is_some() && grid.open.is_none());
    }
}
