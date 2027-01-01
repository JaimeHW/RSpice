//! Outputs.
//!
//! One table of the test's outputs: a name, an expression in the
//! calculator's language, the analyses it is read from, whether it plots and
//! whether it is saved, its limit, its value in the last run and, only where
//! something is wrong, why. A row that fails its limit, or names what the
//! design does not have, leads with its mark.
//!
//! Every cell is edited where it stands, each edit one step of Undo. A cell
//! the test refuses keeps what was typed behind the failure mark, with the
//! reason, until it is corrected or let go. Typing a limit adds or changes
//! the output's Verify specification, and clearing it removes it. The
//! Analyses cell opens a tick list of the test's analyses. Several rows may
//! be selected: a tick, the Analyses list, Delete and the row menu act on
//! every selected row. Add output appends a row with its name open; the row
//! is an output once its expression is typed. Pick on schematic takes the
//! schematic's clicks until Escape: each wire or pin clicked adds its
//! voltage, `V(out)`, and each part its current, `I(V1)`, one step of Undo
//! each. Ctrl+C copies the selected
//! rows under their heads and Ctrl+V adds such rows, from this test or
//! another, as one step.
//!
//! The bar's Save menu sets what a run keeps beside the outputs: every node
//! voltage and source current, or the outputs alone. Under the first it
//! narrows what is kept to some levels of the hierarchy and a choice of
//! currents, and adds each device's power and operating-point quantities;
//! under "Selected only" those rows are greyed. Under both it keeps every
//! change on an event-driven net, with the ports of each digital module or
//! every signal inside it, unless digital events are off. Under both it keeps the
//! waveforms in single precision, plots a run as it goes, and keeps the
//! waveforms of a failed or stopped run. Each choice is one step of Undo.

mod cells;
mod check;
mod edit;
mod save_estimate;
mod save_panel;

use egui::Ui;

use crate::product::{SavedOutputId, SimulationPlanId};
use crate::state::{OutputSelectionMode, SavedOutput, SavedOutputKind};
use crate::ui::widgets::table::{
    CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, RowKey, TABLE_EDGE_INSET,
    TableState, fitted_standard_width,
};
use crate::ui::widgets::{
    ActionPlace, MenuRow, MenuRowReason, PROBLEM_MARK_SIDE, PageBarFilter, bar_actions,
    bar_actions_least, bar_button,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::ShowSavedOutput;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::state::Workspace;
use rspice_app_workbench::workbench::state::schematic_pick::{PickKind, PickRequest};
use rspice_simulation_contract::output_policy::{SavedCurrents, SimulationSavePolicy};
use rspice_ui_kit::input::paste;

use super::name_field;
use super::page_kit;

pub(super) use cells::reading_sentence;
pub(in crate::workbench) use cells::undecided_cell;

pub use check::{OutputCheck, materialized_traces, open_materialized_traces, output_check};
#[cfg(any(test, feature = "test-support"))]
pub use check::{forget_output_check, take_output_checks_built};
pub use edit::SaveChoice;
pub use save_estimate::{CapPlace, OverLimit, Room, SaveEstimate, SizeBasis, room, save_estimate};
pub use save_panel::save_label;

const TABLE_ID: &str = "workbench.simulate.outputs";
/// Who the bar's pick on the schematic answers.
const PICK_OWNER: &str = "workbench.simulate.outputs";
/// The leading mark column's width: its mark between the table's edge inset
/// and a cell's pad, as Verify's tables have it.
const MARK_COLUMN_W: f32 = TABLE_EDGE_INSET + PROBLEM_MARK_SIDE + CELL_PAD;

/// The table's columns, in the page's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    Mark,
    Name,
    Expression,
    Analyses,
    Plot,
    Save,
    Limit,
    Value,
    Status,
}

const COLUMNS: usize = Col::ALL.len();

impl Col {
    const ALL: [Self; 9] = [
        Self::Mark,
        Self::Name,
        Self::Expression,
        Self::Analyses,
        Self::Plot,
        Self::Save,
        Self::Limit,
        Self::Value,
        Self::Status,
    ];

    const fn index(self) -> usize {
        self as usize
    }

    fn at(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    const fn head(self) -> &'static str {
        match self {
            Self::Mark => "",
            Self::Name => "Name",
            Self::Expression => "Expression",
            Self::Analyses => "Analyses",
            Self::Plot => "Plot",
            Self::Save => "Save",
            Self::Limit => "Limit",
            Self::Value => "Value",
            Self::Status => "Status",
        }
    }
}

/// What the page keeps between frames.
#[derive(Debug, Clone, Default)]
pub struct OutputsPage {
    table: TableState,
    /// The cell open for entry.
    open: Option<OpenCell>,
    /// The cell the test last refused, closed, with what was typed and why.
    refused: Option<RefusedCell>,
    /// The row Add output appended, while it is no output yet.
    adding: Option<NewRow>,
    /// The row whose menu is up, and where.
    menu: Option<(Row, egui::Pos2)>,
    /// The outputs whose Analyses tick list is up, and the cell it hangs
    /// under.
    analyses: Option<(Vec<SavedOutputId>, egui::Rect)>,
    /// The row menu's Copy, answered by the table the next frame.
    copy_asked: bool,
    /// Scroll the selected row into view on the next frame.
    reveal: bool,
    /// What was pressed in Simulate's bar for this page this frame, applied
    /// once the table has been drawn.
    pressed: BarPresses,
    view: View,
}

/// What was done in Simulate's bar for this page.
#[derive(Debug, Clone, Default)]
pub(super) struct BarPresses {
    filter: Option<String>,
    add: bool,
    pick: bool,
    save: Option<SaveChoice>,
}

/// Which row a cell is on: a stored output's, or the new row after them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Stored(SavedOutputId),
    New,
}

/// What has been typed into the new row so far.
#[derive(Debug, Clone, Default)]
struct NewRow {
    name: String,
    expression: String,
}

#[derive(Debug, Clone)]
struct OpenCell {
    row: Row,
    col: Col,
    text: String,
    focus: bool,
}

#[derive(Debug, Clone)]
struct RefusedCell {
    row: Row,
    col: Col,
    text: String,
    reason: String,
}

/// The rows as drawn, made again only when what they are made from changes.
#[derive(Debug, Clone, Default)]
struct View {
    /// What the rows were made from, as one key.
    source: Option<u64>,
    plan: Option<SimulationPlanId>,
    outputs: Vec<SavedOutput>,
    rows: Vec<Vec<Cell>>,
    /// One key per row, and one more for the new row after them.
    keys: Vec<RowKey>,
    widths: Option<[f32; COLUMNS]>,
    /// Moves whenever a row's words change, so a sorted table reads its rows
    /// again.
    revision: u64,
}

impl View {
    fn clear(&mut self) {
        if self.source.is_some() || !self.outputs.is_empty() {
            *self = Self {
                revision: self.revision + 1,
                ..Self::default()
            };
        }
    }

    fn row_of(&self, id: SavedOutputId) -> Option<usize> {
        self.outputs.iter().position(|output| output.id == id)
    }

    fn row_named(&self, name: &str) -> Option<usize> {
        self.outputs.iter().position(|output| output.name == name)
    }

    fn output(&self, id: SavedOutputId) -> Option<&SavedOutput> {
        self.outputs.iter().find(|output| output.id == id)
    }

    fn name_at(&self, index: usize) -> Option<&str> {
        self.outputs.get(index).map(|output| output.name.as_str())
    }

    fn index(&self, row: Row, adding: bool) -> Option<usize> {
        match row {
            Row::Stored(id) => self.row_of(id),
            Row::New => adding.then_some(self.rows.len()),
        }
    }

    fn row_at(&self, index: usize) -> Row {
        self.outputs
            .get(index)
            .map_or(Row::New, |output| Row::Stored(output.id))
    }
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let plan = edit::plan_id(cx.model);
    take_picks(cx, plan);
    // Every view of the run reads one judged sheet; built again only when
    // the run or the limits changed.
    {
        let model = &mut *cx.model;
        model
            .simulation
            .refresh_verification(&model.sim_setup, &model.workspace.content);
    }
    match (
        plan,
        check::output_check(cx.model, cx.handles.run_controller),
    ) {
        (Some(plan_id), Ok(check)) => {
            let locale = cx.wb.number_locale;
            let source = cells::source_key(cx.model, &check, locale);
            let page = &mut cx.state.outputs;
            if page.view.source != Some(source) || page.view.plan != Some(plan_id) {
                let wash = crate::ui::tokens::Tokens::get(ui.ctx())
                    .color
                    .err
                    .gamma_multiply(0.14);
                let facts = cells::Facts::of(cx.model, &check, locale, wash);
                let view = &mut cx.state.outputs.view;
                view.rows = check
                    .payload
                    .saved_outputs
                    .iter()
                    .enumerate()
                    .map(|(index, output)| cells::row_cells(output, index, &facts))
                    .collect();
                view.keys = check
                    .payload
                    .saved_outputs
                    .iter()
                    .map(|output| RowKey::Text(output.id.to_string()))
                    .chain(std::iter::once(RowKey::Text(String::new())))
                    .collect();
                view.outputs = check.payload.saved_outputs.clone();
                view.source = Some(source);
                view.plan = Some(plan_id);
                view.widths = None;
                view.revision += 1;
            }
        }
        _ => cx.state.outputs.view.clear(),
    }
    forget_what_is_gone(cx);

    let pressed = std::mem::take(&mut cx.state.outputs.pressed);
    if let Some(plan_id) = plan {
        table(ui, cx, plan_id);
        row_menu(ui, cx, plan_id);
        analyses_menu(ui, cx, plan_id);
        // After the table, so a cell the press took the keyboard from has
        // been committed first.
        if pressed.add {
            begin_add(cx);
        }
    }
    if let Some(choice) = pressed.save {
        edit::apply_save_choice(cx, choice);
    }
    if pressed.pick && plan.is_some() {
        name_field::pick_on_schematic(
            cx.model,
            cx.wb,
            PickRequest {
                kind: PickKind::Signal,
                owner: PICK_OWNER.to_owned(),
                field: 0,
                label: "new outputs".to_owned(),
                repeat: true,
                return_to: Workspace::Simulate,
            },
        );
    }
}

/// The signals the bar's pick named on the schematic, each a new output, one
/// step of Undo each. A pick still armed for the page once the reader is
/// back on it is over.
fn take_picks(cx: &mut Cx<'_, SimulateFeature>, plan: Option<SimulationPlanId>) {
    if cx.wb.workspace == Workspace::Simulate
        && cx
            .wb
            .schematic_pick
            .armed()
            .is_some_and(|pick| pick.owner == PICK_OWNER)
    {
        cx.wb.schematic_pick.cancel();
    }
    let picked = name_field::take_picked_names(cx.wb, PICK_OWNER);
    if let Some(plan_id) = plan {
        for answer in picked {
            edit::add_picked(cx, plan_id, &answer.name);
        }
    }
}

/// The page's actions in Simulate's bar.
#[derive(Clone, Copy)]
enum BarVerb {
    Add,
    Pick,
    Save,
}

/// The page's controls in Simulate's bar: the filter, Add output, Pick on
/// schematic and the Save menu. Returns what was pressed, which
/// [`hold_presses`] keeps for the page to apply after its table.
pub(super) fn bar(ui: &mut Ui, cx: &Cx<'_, SimulateFeature>) -> BarPresses {
    const NO_PLAN: &str = "Add an analysis first: outputs belong to its test.";
    let plan = edit::plan_id(cx.model).is_some();
    let mut query = cx.state.outputs.table.filter.clone();
    let filter = PageBarFilter::new(TABLE_ID, "Filter outputs")
        .hint("Filter outputs\u{2026}")
        .show(ui, &mut query)
        .changed()
        .then_some(query);
    let no_plan = (!plan).then_some(NO_PLAN);
    let menu = save_panel::SaveMenu::of(ui, cx);
    let (mut add, mut pick, mut save_button) = (false, false, None);
    let verbs = [BarVerb::Add, BarVerb::Pick, BarVerb::Save];
    bar_actions(
        ui,
        "outputs actions",
        &verbs,
        |ui, verb, place| match verb {
            BarVerb::Add => add |= bar_button(ui, place, "Add output", no_plan).clicked(),
            BarVerb::Pick => {
                let button = bar_button(ui, place, "Pick on schematic", no_plan);
                let button = match place {
                    ActionPlace::Bar => button.on_hover_text(
                        "Each wire or pin you click on the schematic adds its voltage, and each \
                     part its current, until you press Escape",
                    ),
                    ActionPlace::Menu => button,
                };
                pick |= button.clicked();
            }
            BarVerb::Save => save_button = menu.button(ui, place),
        },
    );
    // Folded into the More menu, the Save button's panel opens under that
    // menu's button, the last control here.
    let anchor = save_button.unwrap_or_else(|| {
        let mut at = ui.min_rect();
        at.min.x = at.max.x - bar_actions_least(ui);
        ui.interact(at, ui.id().with("save panel"), egui::Sense::hover())
    });
    let save = menu.panel(ui, &anchor, cx);
    BarPresses {
        filter,
        add,
        pick,
        save,
    }
}

/// Delete the outputs `ids` and the limits on them, as one step of Undo,
/// as the page's own Delete does: the Setup tab's Delete on an output row.
pub(crate) fn delete_outputs(cx: &mut Cx<'_, SimulateFeature>, ids: &[SavedOutputId]) {
    if let Some(plan_id) = edit::plan_id(cx.model) {
        edit::delete(cx, plan_id, ids);
    }
}

/// Open the Outputs page with a new output begun, as its Add output begins
/// one: the Setup tab's Add output.
pub(crate) fn add_on_the_page(cx: &mut Cx<'_, SimulateFeature>) {
    use crate::state::SimulationPage;
    use crate::workbench::simulate::commands::SimulateCommand;
    // Held until the page draws: opening it lets go of a row held open.
    cx.state.outputs.pressed.add = true;
    cx.execute(SimulateCommand::Page(SimulationPage::Outputs).key());
}

/// The Save button's hover: under "Save all" with a choice changed, a
/// sentence of what a run keeps: the node voltages' levels, then with which
/// currents and, when kept, each device's power and operating-point
/// quantities; else what the menu sets.
#[must_use]
pub fn save_hover(policy: &SimulationSavePolicy) -> String {
    if policy.output_selection_mode == OutputSelectionMode::ExplicitOnly || !policy.narrows() {
        return "What a run keeps beside the outputs, and what it keeps of its waveforms"
            .to_owned();
    }
    let levels = match policy.levels {
        None => "at every level".to_owned(),
        Some(0) => "at the top level only".to_owned(),
        Some(1) => "down to 1 level below the top".to_owned(),
        Some(below) => format!("down to {below} levels below the top"),
    };
    let currents = match policy.currents {
        SavedCurrents::Selected => "source and two-terminal currents",
        SavedCurrents::Sources => "source currents only",
        SavedCurrents::AllTerminals => "every terminal current",
    };
    let mut with = vec![currents];
    if policy.power {
        with.push("each device's power");
    }
    if policy.device_quantities {
        with.push("each device's operating-point quantities");
    }
    let with = match with.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => currents.to_owned(),
    };
    format!("Keeps node voltages {levels}, with {with}.")
}

/// Apply the filter typed in the bar, and keep what was pressed there for the
/// page to apply after its table this frame.
pub(super) fn hold_presses(cx: &mut Cx<'_, SimulateFeature>, mut presses: BarPresses) {
    if let Some(query) = presses.filter.take() {
        cx.state.outputs.table.filter = query;
    }
    // An Add asked for while the page was not drawn, the Setup tab's,
    // stands until it is.
    presses.add |= cx.state.outputs.pressed.add;
    cx.state.outputs.pressed = presses;
}

/// Append the new row with its name open, or go back to it when it is there.
fn begin_add(cx: &mut Cx<'_, SimulateFeature>) {
    if let Some(cell) = cx.state.outputs.open.take() {
        let _ = edit::close_cell(cx, cell);
    }
    let page = &mut cx.state.outputs;
    let adding = page.adding.get_or_insert_with(NewRow::default);
    let refused_here = |col: Col| {
        page.refused
            .as_ref()
            .filter(|refused| refused.row == Row::New && refused.col == col)
            .map(|refused| refused.text.clone())
    };
    let col = if adding.name.is_empty() || refused_here(Col::Name).is_some() {
        Col::Name
    } else {
        Col::Expression
    };
    let text = refused_here(col).unwrap_or_else(|| match col {
        Col::Name => adding.name.clone(),
        _ => adding.expression.clone(),
    });
    page.open = Some(OpenCell {
        row: Row::New,
        col,
        text,
        focus: true,
    });
    page.reveal = true;
    page.view.revision += 1;
    cx.state.selected_saved_output = None;
}

/// Let go of an open or refused cell, a menu or a tick list whose output has
/// gone, by an undo or another page.
fn forget_what_is_gone(cx: &mut Cx<'_, SimulateFeature>) {
    let page = &mut cx.state.outputs;
    let view = &page.view;
    let gone = |row: Row| matches!(row, Row::Stored(id) if view.row_of(id).is_none());
    if page.open.as_ref().is_some_and(|cell| gone(cell.row)) {
        page.open = None;
    }
    if page.refused.as_ref().is_some_and(|cell| gone(cell.row)) {
        page.refused = None;
    }
    if page.menu.is_some_and(|(row, _)| gone(row)) {
        page.menu = None;
    }
    if let Some((ids, _)) = &mut page.analyses {
        ids.retain(|id| view.row_of(*id).is_some());
        if ids.is_empty() {
            page.analyses = None;
        }
    }
    if view.plan.is_none() {
        page.adding = None;
        page.open = None;
        page.refused = None;
    }
}

/// What the reader did in the table, applied once it has been drawn.
enum Act {
    Select(Option<String>),
    /// Enter or Tab closed the cell.
    Commit(OpenCell),
    /// The cell let go of the keyboard to a click elsewhere.
    Leave(OpenCell),
    Cancel(OpenCell),
    Open(Row, Col),
    Tick(Col, Vec<SavedOutputId>, bool),
    Delete(Vec<Row>),
    Menu(Row, egui::Pos2),
    Paste(String),
}

fn table(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId) {
    let selected_name = cx.state.selected_saved_output.clone();
    let OutputsPage {
        table,
        open,
        refused,
        adding,
        reveal,
        view,
        copy_asked,
        ..
    } = &mut cx.state.outputs;
    let count = view.rows.len() + usize::from(adding.is_some());

    // The table selects the output every surface has selected, and the new
    // row while nothing else is.
    let wanted = match selected_name.as_deref() {
        Some(name) => view.row_named(name),
        None => view.index(Row::New, adding.is_some()),
    };
    match wanted {
        Some(row) if table.selected_row() != Some(row) => {
            table.select(row, view.keys.get(row).cloned());
        }
        None if !table.selected_rows().is_empty() && selected_name.is_some() => {
            table.selection = None;
        }
        _ => {}
    }

    let measured = *view.widths.get_or_insert_with(|| measure(ui, &view.rows));
    let new_row = adding.as_ref();
    let held = refused.as_ref();
    let held_rows = [held.map(|refused| refused.row), new_row.map(|_| Row::New)]
        .into_iter()
        .flatten()
        .filter_map(|row| view.index(row, new_row.is_some()))
        .map(|index| shown_cells(view, index, new_row, held))
        .collect::<Vec<_>>();
    let widths = widened(ui, measured, &held_rows, open.as_ref());
    let columns = columns(&widths);
    let open_at = open
        .as_ref()
        .and_then(|cell| Some((view.index(cell.row, adding.is_some())?, cell.col)));
    let editor = match (open.as_mut(), open_at) {
        (Some(cell), Some((row, col))) => Some(CellEditor {
            row,
            column: col.index(),
            text: &mut cell.text,
            focus: std::mem::take(&mut cell.focus),
        }),
        _ => None,
    };
    let response = DataTable::new(TABLE_ID, &columns, count)
        .state(table)
        .keys(&view.keys[..count])
        .standard_rows()
        .cell_selection()
        .multi_select()
        .max_height(ui.available_height())
        .revision(view.revision)
        .reveal_selection(std::mem::take(reveal))
        .copy_selection(std::mem::take(copy_asked))
        .editing(editor)
        .show(ui, |index| shown_cells(view, index, new_row, held));

    let rows = |index: usize| (index < count).then(|| view.row_at(index));
    let mut acts = Vec::new();
    if response.selection_changed {
        acts.push(Act::Select(
            table
                .selected_row()
                .and_then(|row| view.name_at(row))
                .map(str::to_owned),
        ));
    }
    match response.edited {
        Some(EditOutcome::Commit) => acts.extend(open.take().map(Act::Commit)),
        Some(EditOutcome::Left) => acts.extend(open.take().map(Act::Leave)),
        Some(EditOutcome::Cancel) => acts.extend(open.take().map(Act::Cancel)),
        None => {}
    }
    // The click that took the keyboard from a cell of the new row may have
    // opened its other cell, which keeps the row.
    let onto_new_row = response
        .edit
        .is_some_and(|(index, _)| rows(index) == Some(Row::New));
    if let Some((index, column)) = response.edit
        && let (Some(row), Some(col)) = (rows(index), Col::at(column))
    {
        acts.push(Act::Open(row, col));
    }
    if let Some((row, on)) = response.checked
        && let Some(col) = response.checked_column.and_then(Col::at)
    {
        acts.push(Act::Tick(col, together(table, view, row), on));
    }
    let selected = table
        .selected_rows()
        .into_iter()
        .filter_map(rows)
        .collect::<Vec<_>>();
    if response.delete && open.is_none() && !selected.is_empty() {
        acts.push(Act::Delete(selected));
    }
    if let Some(request) = response.context_menu
        && let Some(row) = rows(request.cell.row).filter(|row| *row != Row::New)
    {
        acts.push(Act::Menu(row, request.position));
    }
    // A paste goes to an open cell's own field; else to the table.
    let owner = table.paste_owner(TABLE_ID);
    if open.is_none()
        && let Some(text) = paste::take(ui.ctx(), owner, page_kit::paste_is_the_pages(ui))
    {
        acts.push(Act::Paste(text));
    }
    if page_kit::paste_menu_below(ui, TABLE_ID, None) {
        paste::request(ui.ctx(), owner);
    }
    // The Analyses cell opens its tick list under itself, the list's left
    // edge on the cell's; a row the table did not draw this frame (a key
    // opened it out of view) hangs it from the table's top left.
    let anchor = response
        .edit_rect
        .unwrap_or_else(|| egui::Rect::from_min_size(ui.min_rect().left_top(), egui::Vec2::ZERO));

    for act in acts {
        match act {
            Act::Select(name) => cx.state.selected_saved_output = name,
            Act::Commit(cell) => {
                // A refused cell stays shut: Tab does not carry the reader on
                // past it.
                if edit::close_cell(cx, cell).is_err() {
                    break;
                }
            }
            Act::Leave(cell) => {
                if edit::leave_cell(cx, cell, onto_new_row).is_err() {
                    break;
                }
            }
            Act::Cancel(cell) => edit::cancel_cell(cx, &cell),
            Act::Open(Row::Stored(id), Col::Analyses) => {
                let page = &cx.state.outputs;
                let ids = page
                    .view
                    .row_of(id)
                    .map_or_else(|| vec![id], |row| together(&page.table, &page.view, row));
                cx.state.outputs.analyses = Some((ids, anchor));
                ui.ctx().request_repaint();
            }
            Act::Open(row, col) if cx.state.outputs.open.is_none() => {
                edit::open_cell(cx, row, col);
            }
            Act::Open(..) => {}
            Act::Tick(col, ids, on) => edit::set_ticks(cx, plan_id, col, &ids, on),
            Act::Delete(rows) => {
                if rows.contains(&Row::New) {
                    edit::let_new_row_go(cx);
                }
                let ids = rows
                    .into_iter()
                    .filter_map(|row| match row {
                        Row::Stored(id) => Some(id),
                        Row::New => None,
                    })
                    .collect::<Vec<_>>();
                edit::delete(cx, plan_id, &ids);
            }
            Act::Paste(text) => edit::paste_rows(cx, plan_id, &text),
            Act::Menu(row, position) => {
                cx.state.outputs.menu = Some((row, position));
                ui.ctx().request_repaint();
            }
        }
    }
}

/// The table's columns at `widths`: each as wide as its widest words but
/// Status, which takes what they leave.
fn columns(widths: &[f32; COLUMNS]) -> Vec<Column> {
    Col::ALL
        .into_iter()
        .map(|col| {
            let width = widths[col.index()];
            match col {
                Col::Status => Column::name(col.head(), width),
                Col::Limit | Col::Value => Column::number(col.head(), width),
                Col::Mark => Column::words(col.head(), width).unsortable(),
                _ => Column::words(col.head(), width),
            }
        })
        .collect()
}

/// The outputs an act on row `row` reaches: every selected row's when `row`
/// is one of them, else that row's alone.
fn together(table: &TableState, view: &View, row: usize) -> Vec<SavedOutputId> {
    let rows = if table.is_selected(row) {
        table.selected_rows()
    } else {
        vec![row]
    };
    rows.into_iter()
        .filter_map(|row| match view.row_at(row) {
            Row::Stored(id) => Some(id),
            Row::New => None,
        })
        .collect()
}

/// Each column's least width: what shows every row's words whole, Status's
/// head alone.
fn measure(ui: &Ui, rows: &[Vec<Cell>]) -> [f32; COLUMNS] {
    let mut widths = [0.0; COLUMNS];
    for col in Col::ALL {
        let cells = rows.iter().filter_map(|cells| cells.get(col.index()));
        widths[col.index()] = match col {
            Col::Mark => MARK_COLUMN_W,
            Col::Status => fitted_standard_width(ui, col.head(), std::iter::empty()),
            _ => fitted_standard_width(ui, col.head(), cells),
        };
    }
    widths
}

/// `measured` widened to the new row, a refused cell and the words typed in
/// the open cell, so each shows whole as it is typed.
fn widened(
    ui: &Ui,
    mut widths: [f32; COLUMNS],
    held: &[Vec<Cell>],
    open: Option<&OpenCell>,
) -> [f32; COLUMNS] {
    let typed = open.map(|cell| {
        let mut cells = vec![Cell::empty(); COLUMNS];
        cells[cell.col.index()] = if cell.col == Col::Expression {
            Cell::code(cell.text.clone())
        } else {
            Cell::text(cell.text.clone())
        };
        cells
    });
    for cells in held.iter().chain(&typed) {
        for col in [Col::Name, Col::Expression, Col::Limit] {
            if let Some(cell) = cells.get(col.index()) {
                let width = fitted_standard_width(ui, col.head(), [cell]);
                widths[col.index()] = widths[col.index()].max(width);
            }
        }
    }
    widths
}

/// The cells drawn at `index`: the stored row's, or the new row's after
/// them, with a refused cell's words over them.
fn shown_cells(
    view: &View,
    index: usize,
    new_row: Option<&NewRow>,
    refused: Option<&RefusedCell>,
) -> Vec<Cell> {
    let mut cells = match (view.rows.get(index), new_row) {
        (Some(cells), _) => cells.clone(),
        (None, Some(adding)) => cells::new_row_cells(&adding.name, &adding.expression),
        (None, None) => Vec::new(),
    };
    if let Some(refused) = refused.filter(|refused| refused.row == view.row_at(index))
        && let Some(cell) = cells.get_mut(refused.col.index())
    {
        let words = if refused.col == Col::Expression {
            Cell::code(refused.text.clone())
        } else {
            Cell::text(refused.text.clone())
        };
        *cell = words
            .marked(crate::ui::widgets::Problem::Failure)
            .hint(refused.reason.clone())
            .editable();
    }
    cells
}

/// The row menu: Plot and Open in Results while the run holds the output's
/// traces, Show on the drawing for a saved voltage or current, Copy
/// expression, Copy and Paste of rows, Duplicate and Delete.
fn row_menu(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId) {
    let Some((Row::Stored(id), position)) = cx.state.outputs.menu else {
        cx.state.outputs.menu = None;
        return;
    };
    #[derive(Clone, Copy)]
    enum Choice {
        Plot,
        OpenInResults,
        ShowOnDrawing,
        CopyExpression,
        Copy,
        Paste,
        Duplicate,
        Delete,
    }
    let page = &cx.state.outputs;
    let Some(output) = page.view.output(id).cloned() else {
        cx.state.outputs.menu = None;
        return;
    };
    let reached = page
        .view
        .row_of(id)
        .map_or_else(|| vec![id], |row| together(&page.table, &page.view, row));
    let traces = check::materialized_traces(cx.model, &output);
    let menu_id = egui::Id::new((TABLE_ID, "menu"));
    let mut open = true;
    let mut chosen = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        ui.layer_id(),
    )
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        let reason = traces.as_ref().err().map(String::as_str);
        let plot = ui.add_enabled(reason.is_none(), egui::Button::new("Plot"));
        let plot = match reason {
            Some(reason) => plot.menu_row_reason(reason),
            None => plot.on_hover_text("Plot it from the last run, in the dock under this page"),
        };
        if plot.clicked() {
            chosen = Some(Choice::Plot);
        }
        let results = ui.add_enabled(reason.is_none(), egui::Button::new("Open in Results"));
        let results = match reason {
            Some(reason) => results.menu_row_reason(reason),
            None => results,
        };
        if results.clicked() {
            chosen = Some(Choice::OpenInResults);
        }
        // A computed output has no one net or part to show.
        if output.kind() == SavedOutputKind::RawVoltageOrCurrent
            && ui.button("Show on the drawing").clicked()
        {
            chosen = Some(Choice::ShowOnDrawing);
        }
        ui.separator();
        if ui.button("Copy expression").clicked() {
            chosen = Some(Choice::CopyExpression);
        }
        if ui
            .add(egui::Button::new("Copy").shortcut_text("Ctrl+C"))
            .clicked()
        {
            chosen = Some(Choice::Copy);
        }
        if ui
            .add(egui::Button::new("Paste").shortcut_text("Ctrl+V"))
            .clicked()
        {
            chosen = Some(Choice::Paste);
        }
        ui.separator();
        if ui.button("Duplicate").clicked() {
            chosen = Some(Choice::Duplicate);
        }
        ui.separator();
        if ui
            .add(egui::Button::new("Delete").shortcut_text("Del"))
            .clicked()
        {
            chosen = Some(Choice::Delete);
        }
    });
    if !open || chosen.is_some() {
        cx.state.outputs.menu = None;
    }
    match chosen {
        Some(Choice::Plot) => {
            if let Ok((analysis, indices)) = &traces {
                edit::plot_in_dock(cx, *analysis, indices);
            }
        }
        Some(Choice::OpenInResults) => {
            if let Ok((analysis, indices)) = &traces {
                check::open_materialized_traces(cx, *analysis, indices);
            }
        }
        Some(Choice::ShowOnDrawing) => cx.wb.outbox.push(ShowSavedOutput {
            name: output.name.clone(),
            expression: output.source_expression.clone(),
        }),
        Some(Choice::CopyExpression) => ui.ctx().copy_text(output.source_expression.clone()),
        Some(Choice::Copy) => {
            let page = &mut cx.state.outputs;
            if let Some(row) = page.view.row_of(id)
                && !page.table.is_selected(row)
            {
                page.table.select(row, page.view.keys.get(row).cloned());
                cx.state.selected_saved_output = Some(output.name.clone());
            }
            cx.state.outputs.copy_asked = true;
        }
        Some(Choice::Paste) => {
            paste::request(ui.ctx(), cx.state.outputs.table.paste_owner(TABLE_ID));
        }
        Some(Choice::Duplicate) => edit::duplicate(cx, plan_id, id),
        Some(Choice::Delete) => edit::delete(cx, plan_id, &reached),
        None => {}
    }
}

/// The Analyses tick list: every analysis, or the chosen ones. Each tick is
/// one step of Undo, on every output the list was opened for.
fn analyses_menu(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>, plan_id: SimulationPlanId) {
    let Some((ids, cell)) = cx.state.outputs.analyses.clone() else {
        return;
    };
    let Ok(plan) = cx.model.sim_setup.stable_analysis_plan() else {
        cx.state.outputs.analyses = None;
        return;
    };
    let analyses = plan
        .instances()
        .iter()
        .enumerate()
        .map(|(index, instance)| {
            (
                instance.id(),
                plan.instance_list_label(index)
                    .unwrap_or_else(|| instance.display_name().to_owned()),
            )
        })
        .collect::<Vec<_>>();
    let outputs = ids
        .iter()
        .filter_map(|id| cx.state.outputs.view.output(*id))
        .collect::<Vec<_>>();
    let every = outputs.iter().all(|output| {
        output.compatible_analyses == crate::state::SavedOutputCompatibility::AllCompatibleAnalyses
    });
    let menu_id = egui::Id::new((TABLE_ID, "analyses"));
    let mut open = true;
    let mut picked = None;
    // As wide as its longest row, not as wide as the page.
    let width = std::iter::once("Every analysis")
        .chain(analyses.iter().map(|(_, label)| label.as_str()))
        .map(|label| MenuRow::check(label, false).width(ui))
        .fold(0.0, f32::max);
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::ParentRect(cell),
        ui.layer_id(),
    )
    .align(egui::RectAlign::BOTTOM_START)
    .gap(0.0)
    .width(width)
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        if MenuRow::check("Every analysis", every)
            .stays_open()
            .show(ui)
            .clicked()
        {
            picked = Some(None);
        }
        ui.separator();
        for (id, label) in &analyses {
            let chosen = !every
                && outputs
                    .iter()
                    .all(|output| output.compatible_analyses.chooses(*id));
            if MenuRow::check(label, chosen)
                .stays_open()
                .show(ui)
                .clicked()
            {
                picked = Some(Some((*id, !chosen)));
            }
        }
    });
    if !open {
        cx.state.outputs.analyses = None;
    }
    if let Some(pick) = picked {
        edit::set_analyses(cx, plan_id, &ids, pick);
    }
}

/// What the table last refused and why, while its cell still shows it.
pub(super) fn refused_field(page: &OutputsPage) -> Option<String> {
    let refused = page.refused.as_ref()?;
    let reason = super::drafts::not_taken(&refused.text, &refused.reason);
    Some(format!(
        "The output's {}: {reason}",
        refused.col.head().to_lowercase()
    ))
}

/// Commit the open cell, before something that reads the test starts. A
/// cell the test refuses keeps what was typed, takes the keyboard back and
/// is named in the error.
pub(super) fn commit_open_cell(cx: &mut Cx<'_, SimulateFeature>) -> Result<(), String> {
    let Some(cell) = cx.state.outputs.open.take() else {
        return Ok(());
    };
    let col = cell.col;
    edit::close_cell(cx, cell).map_err(|reason| {
        if let Some(refused) = cx.state.outputs.refused.clone() {
            cx.state.outputs.open = Some(OpenCell {
                row: refused.row,
                col: refused.col,
                text: refused.text,
                focus: true,
            });
        }
        format!(
            "The output's {} was not taken: {reason}",
            col.head().to_lowercase()
        )
    })
}

/// Add an output as Add output and its two cells do: the name, then the
/// expression.
#[cfg(test)]
pub(super) fn add_output(
    cx: &mut Cx<'_, SimulateFeature>,
    name: &str,
    expression: &str,
) -> Result<(), String> {
    begin_add(cx);
    for (col, text) in [(Col::Name, name), (Col::Expression, expression)] {
        let cell = OpenCell {
            row: Row::New,
            col,
            text: text.to_owned(),
            focus: false,
        };
        edit::close_cell(cx, cell)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
