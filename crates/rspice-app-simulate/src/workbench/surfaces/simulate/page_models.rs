//! Models: the model libraries a test reads, in the order its deck reads
//! them.
//!
//! One table, flush to the surface: each file's tick, its place in that
//! order, its path as the project stores it, the section the run reads from
//! it and, only where something is wrong, what. An unticked file keeps its
//! place and the run leaves it out. Simulate's bar adds files, adds the
//! libraries the project holds without a file on disk, and moves or removes
//! the selected ones; the row menu, Delete, Alt+Up, Alt+Down and Space do the
//! same from the table. Each change is one undo step.
//!
//! A file is read off the interface thread through `model_file`, the same
//! import the Models workspace runs.

#[cfg(not(target_arch = "wasm32"))]
mod model_file;

use egui::{Key, Modifiers, Ui};

use crate::state::SimulationPage;
use crate::state::model_library::SimulationPlanModelBinding;
use crate::ui::icons::Icon;
use crate::ui::widgets::table::{
    Cell, Column, DataTable, LineHeights, RowKey, TableState, TextRun, fitted_standard_width,
};
use crate::ui::widgets::{Button, Problem, pressed_while_disabled};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::app_state::model::{PlanModelOrigin, PlanModelProblem};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight, record_plan_refusal};

const TABLE_ID: &str = "workbench.simulate.models";

/// What a row's Section cell reads, and its drop-down offers first, when the
/// row names no section: the run reads the section named for its process
/// corner.
const AUTOMATIC: &str = "Automatic";

/// The table's columns, in the page's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    Order,
    File,
    Section,
    Status,
}

impl Col {
    const ALL: [Self; 4] = [Self::Order, Self::File, Self::Section, Self::Status];

    const fn index(self) -> usize {
        self as usize
    }

    const fn head(self) -> &'static str {
        match self {
            Self::Order => "Order",
            Self::File => "File",
            Self::Section => "Section",
            Self::Status => "Status",
        }
    }
}

/// What the page keeps between frames. Runtime-only: the plan holds the
/// files, this holds how the reader is looking at them.
#[derive(Debug, Clone, Default)]
pub struct ModelsPage {
    table: TableState,
    /// The library a finding asked to show, selected when the page next
    /// draws.
    wanted: Option<String>,
    /// The row whose menu is up, and where.
    menu: Option<(usize, egui::Pos2)>,
    /// The row whose section drop-down is up, and where.
    sections: Option<(usize, egui::Pos2)>,
    /// What was pressed on the page's buttons in Simulate's bar this frame,
    /// applied once the table has been drawn.
    pressed: BarPresses,
}

impl ModelsPage {
    /// Select the row of `library` when the page next draws, as a finding
    /// that names it opens the page.
    pub fn show_library(&mut self, library: impl Into<String>) {
        self.wanted = Some(library.into());
    }

    /// The libraries whose rows are selected, as the page last drew them.
    #[must_use]
    pub fn selected(&self) -> Vec<String> {
        self.table
            .selected_keys()
            .into_iter()
            .filter_map(|key| match key {
                RowKey::Text(library) => Some(library.clone()),
                RowKey::Number(_) => None,
            })
            .collect()
    }
}

/// What was pressed in Simulate's bar for this page.
#[derive(Debug, Clone, Default)]
pub(super) struct BarPresses {
    add: bool,
    /// The library the project holds that Add from project took.
    from_project: Option<String>,
    up: bool,
    down: bool,
    remove: bool,
    /// The library whose file Locate file… looks for.
    locate: Option<String>,
    /// Why the greyed Locate file… pressed cannot look.
    refused: Option<String>,
}

/// One row as drawn: the binding's file read through the model catalog.
struct Row {
    library: String,
    enabled: bool,
    /// The file's path, or the library's name when it is no file on disk.
    file: String,
    /// Where the library came from, when it is no file on disk.
    origin: Option<PlanModelOrigin>,
    sections: Vec<String>,
    section: Option<String>,
    problem: Option<PlanModelProblem>,
}

impl Row {
    fn of(model: &Model, binding: &SimulationPlanModelBinding) -> Self {
        Self {
            library: binding.library_name.clone(),
            enabled: binding.enabled,
            file: model.plan_model_file(binding),
            origin: model.plan_model_origin(binding),
            sections: model.plan_model_sections(binding),
            section: binding.selected_corner.clone(),
            problem: model.plan_model_problem(binding),
        }
    }

    /// Whether the file can be read where the row says it is.
    fn readable(&self) -> bool {
        !matches!(
            self.problem,
            Some(PlanModelProblem::FileNotFound | PlanModelProblem::IncludeNotFound(_))
        )
    }

    fn cells(&self, order: usize) -> Vec<Cell> {
        // A file with no sections, or one that cannot be read, offers none.
        let section = if self.sections.is_empty() || !self.readable() {
            Cell::absent()
        } else {
            Cell::text(self.section.as_deref().unwrap_or(AUTOMATIC))
                .trailing(Icon::ChevronDown)
                .editable()
        };
        // A ticked file that does not read stops the run; an unticked one is
        // left out of it, so it only warns.
        let status = self.problem.as_ref().map_or_else(Cell::empty, |problem| {
            Cell::problem(
                problem.words(),
                if self.enabled {
                    Problem::Failure
                } else {
                    Problem::Warning
                },
            )
        });
        // A library held without a file is named, with where it came from.
        let file = match self.origin {
            Some(origin) => Cell::code(self.file.clone()).suffix(origin.words()),
            None => Cell::code(self.file.clone()),
        };
        vec![
            Cell::runs(vec![TextRun::Muted((order + 1).to_string())]).check(self.enabled),
            file,
            section,
            status,
        ]
    }
}

fn rows(model: &Model) -> Vec<Row> {
    model
        .sim_setup
        .model_bindings
        .iter()
        .map(|binding| Row::of(model, binding))
        .collect()
}

/// Each column's width: its widest words, head included.
fn widths(ui: &Ui, cells: &[Vec<Cell>]) -> [f32; 4] {
    Col::ALL.map(|col| {
        fitted_standard_width(
            ui,
            col.head(),
            cells.iter().filter_map(|row| row.get(col.index())),
        )
    })
}

/// Every column as wide as its widest words; Status takes the rest. No
/// column sorts: the order is the order the deck reads the files in.
fn columns(widths: &[f32; 4]) -> Vec<Column> {
    Col::ALL
        .into_iter()
        .map(|col| {
            let width = widths[col.index()];
            match col {
                Col::Order => Column::number(col.head(), width),
                Col::File | Col::Section => Column::words(col.head(), width),
                Col::Status => Column::name(col.head(), width),
            }
            .unsortable()
        })
        .collect()
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    #[cfg(not(target_arch = "wasm32"))]
    model_file::finish_read(ui.ctx(), cx);
    // Whether each file still reads as it was added is decided on events,
    // never on a frame: opening the page is one, as is a change to the
    // project or its catalogue. The frame the page last drew on, which tells
    // the two apart, is kept in the context: it is nothing a reader sees.
    let frame = ui.ctx().cumulative_frame_nr();
    let drawn = egui::Id::new((TABLE_ID, "drawn on"));
    let opened = ui.ctx().data_mut(|data| {
        let last = data.get_temp::<u64>(drawn);
        data.insert_temp(drawn, frame);
        last.is_none_or(|last| last + 1 < frame)
    });
    if opened || cx.model.source_drift_needs_scan() {
        cx.model.scan_source_drift();
    }

    let pressed = std::mem::take(&mut cx.state.models.pressed);
    let rows = rows(cx.model);
    if rows.is_empty() {
        crate::workbench::design_system::empty_state(
            ui,
            crate::workbench::design_system::WorkbenchIcon::Models,
            "No model libraries",
            "This test reads no model files. The Add file\u{2026} button lists them here, in \
             the order the run reads them.",
        );
    } else {
        table(ui, cx, &rows);
        row_menu(ui, cx, &rows);
        section_menu(ui, cx, &rows);
    }
    let selected = selected_rows(&cx.state.models.table, rows.len());
    if pressed.up {
        apply_model_binding_action(cx, ModelBindingAction::Move(selected.clone(), Step::Up));
    }
    if pressed.down {
        apply_model_binding_action(cx, ModelBindingAction::Move(selected.clone(), Step::Down));
    }
    if pressed.remove {
        apply_model_binding_action(cx, ModelBindingAction::Remove(selected));
    }
    if pressed.add {
        add_files(ui.ctx(), cx);
    }
    if let Some(library) = pressed.locate {
        locate_file(ui.ctx(), cx, &library);
    }
    if let Some(reason) = pressed.refused {
        cx.wb.prompt(reason);
    }
    if let Some(library) = pressed.from_project {
        apply_model_binding_action(cx, ModelBindingAction::Attach(library.clone()));
        if cx
            .model
            .sim_setup
            .model_bindings
            .iter()
            .any(|binding| binding.library_name == library)
        {
            cx.state.models.show_library(library);
        }
    }
}

/// The selected rows, in the page's order, that are rows.
fn selected_rows(table: &TableState, count: usize) -> Vec<usize> {
    let mut rows = table
        .selected_rows()
        .into_iter()
        .filter(|row| *row < count)
        .collect::<Vec<_>>();
    rows.sort_unstable();
    rows
}

/// Whether the rows `selected` of `count` can all move one place `step`
/// without leaving the list: false when they are packed against that end.
fn can_move(selected: &[usize], count: usize, step: Step) -> bool {
    match step {
        Step::Up => selected.iter().enumerate().any(|(at, row)| *row > at),
        Step::Down => selected
            .iter()
            .rev()
            .enumerate()
            .any(|(at, row)| *row + at + 1 < count),
    }
}

/// The page's buttons in Simulate's bar: Add file…, Add from project… when
/// the project holds a library without a file on disk that the test does not
/// list, then Move up, Move down and Remove, which act on the selected rows,
/// and Locate file…, which points the one selected row at its file. Returns
/// what was pressed, which [`hold_presses`] keeps for the page to apply after
/// its table.
pub(super) fn bar(ui: &mut Ui, cx: &Cx<'_, SimulateFeature>) -> BarPresses {
    let count = cx.model.sim_setup.model_bindings.len();
    let selected = selected_rows(&cx.state.models.table, count);
    let reading = add_unavailable(ui.ctx());
    let add = Button::new("Add file\u{2026}")
        .enabled(reading.is_none())
        .show(ui)
        .on_hover_text("Add model files to this test; the run reads them in list order.")
        .on_disabled_hover_text(reading.clone().unwrap_or_default())
        .clicked();
    let from_project = add_from_project(ui, cx);
    let up = Button::new("Move up")
        .enabled(can_move(&selected, count, Step::Up))
        .show(ui)
        .clicked();
    let down = Button::new("Move down")
        .enabled(can_move(&selected, count, Step::Down))
        .show(ui)
        .clicked();
    let remove = Button::new("Remove")
        .enabled(!selected.is_empty())
        .show(ui)
        .clicked();
    let bindings = &cx.model.sim_setup.model_bindings;
    let one = match selected.as_slice() {
        [one] => bindings.get(*one),
        _ => None,
    };
    let unlocatable = match one {
        None => Some("Select one model file first.".to_owned()),
        Some(binding) => match cx.model.plan_model_origin(binding) {
            Some(origin) => Some(format!(
                "{} is {}, not a file on disk.",
                binding.library_name,
                origin.words()
            )),
            None => reading.map(str::to_owned),
        },
    };
    let locate = Button::new("Locate file\u{2026}")
        .enabled(unlocatable.is_none())
        .show(ui);
    let refused = unlocatable
        .clone()
        .filter(|_| pressed_while_disabled(ui, &locate));
    let locate = match &unlocatable {
        Some(reason) => locate.on_disabled_hover_text(reason.as_str()),
        None => locate.on_hover_text("Point the selected row at its file where it is now."),
    }
    .clicked()
    .then(|| one.map(|binding| binding.library_name.clone()))
    .flatten();
    BarPresses {
        add,
        from_project,
        up,
        down,
        remove,
        locate,
        refused,
    }
}

/// Add from project…: a list of the libraries the project holds without a
/// file on disk that the test does not list yet, each named with where it
/// came from; not drawn when there are none. The library taken, if one was.
fn add_from_project(ui: &mut Ui, cx: &Cx<'_, SimulateFeature>) -> Option<String> {
    let offered = cx.model.plan_model_libraries_to_add();
    if offered.is_empty() {
        return None;
    }
    let choices = offered
        .iter()
        .map(|(library, origin)| super::page_kit::PopupChoice {
            label: library.clone(),
            detail: Some(origin.words()),
            unavailable: None,
        })
        .collect::<Vec<_>>();
    let taken = super::page_kit::command_popup(
        ui,
        "workbench.simulate.models.from-project",
        Button::new("Add from project\u{2026}"),
        "",
        &choices,
    )?;
    offered.into_iter().nth(taken).map(|(library, _)| library)
}

/// Keep what was pressed in the bar for the page to apply after its table
/// this frame.
pub(super) fn hold_presses(cx: &mut Cx<'_, SimulateFeature>, presses: BarPresses) {
    cx.state.models.pressed = presses;
}

/// Why Add file… cannot be taken now, if it cannot.
fn add_unavailable(ctx: &egui::Context) -> Option<&'static str> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        model_file::unavailable(ctx)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = ctx;
        Some("A browser session reads model files in the Models workspace.")
    }
}

fn add_files(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    #[cfg(not(target_arch = "wasm32"))]
    model_file::start_add(ctx, cx);
    #[cfg(target_arch = "wasm32")]
    let _ = (ctx, cx);
}

/// What the reader did in the table, applied once it has been drawn.
enum Act {
    Enable(Vec<usize>, bool),
    Remove(Vec<usize>),
    Move(Vec<usize>, Step),
    Menu(usize, egui::Pos2),
    Sections(usize, egui::Pos2),
}

fn table(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, rows: &[Row]) {
    let cells = rows
        .iter()
        .enumerate()
        .map(|(order, row)| row.cells(order))
        .collect::<Vec<_>>();
    let keys = rows
        .iter()
        .map(|row| RowKey::from(row.library.as_str()))
        .collect::<Vec<_>>();
    let widths = widths(ui, &cells);
    let columns = columns(&widths);
    let page = &mut cx.state.models;
    let reveal = page.wanted.take().and_then(|library| {
        let row = rows.iter().position(|row| row.library == library)?;
        page.table.select(row, keys.get(row).cloned());
        Some(row)
    });
    let top = ui.cursor().min;
    let response = DataTable::new(TABLE_ID, &columns, rows.len())
        .state(&mut page.table)
        .keys(&keys)
        .standard_rows()
        .multi_select()
        .max_height(ui.available_height())
        .reveal_selection(reveal.is_some())
        .show(ui, |index| cells.get(index).cloned().unwrap_or_default());

    let selected = selected_rows(&page.table, rows.len());
    let together = |row: usize| {
        if selected.contains(&row) {
            selected.clone()
        } else {
            vec![row]
        }
    };
    let mut acts = Vec::new();
    if let Some((row, on)) = response.checked {
        acts.push(Act::Enable(together(row), on));
    }
    if response.delete && !selected.is_empty() {
        acts.push(Act::Remove(selected.clone()));
    }
    if response.focused && !selected.is_empty() {
        let (up, down) = ui.input_mut(|input| {
            (
                input.consume_key(Modifiers::ALT, Key::ArrowUp),
                input.consume_key(Modifiers::ALT, Key::ArrowDown),
            )
        });
        if up {
            acts.push(Act::Move(selected.clone(), Step::Up));
        }
        if down {
            acts.push(Act::Move(selected.clone(), Step::Down));
        }
    }
    if let Some(request) = response.context_menu
        && request.cell.row < rows.len()
    {
        acts.push(Act::Menu(request.cell.row, request.position));
    }
    if let Some((row, column)) = response.edit
        && column == Col::Section.index()
        && row < rows.len()
    {
        // Under the pointer when a press opened it; under the cell when a
        // key did.
        let t = crate::ui::tokens::Tokens::get(ui.ctx());
        let heights = LineHeights::standard(&t);
        let below = egui::pos2(
            top.x + widths[..column].iter().sum::<f32>(),
            top.y + heights.head + heights.row * (row + 1) as f32,
        );
        let at = ui
            .ctx()
            .input(|input| {
                input
                    .pointer
                    .any_click()
                    .then(|| input.pointer.interact_pos())
            })
            .flatten()
            .unwrap_or(below);
        acts.push(Act::Sections(row, at));
    }

    for act in acts {
        match act {
            Act::Enable(rows, on) => {
                apply_model_binding_action(cx, ModelBindingAction::SetEnabled(rows, on));
            }
            Act::Remove(rows) => apply_model_binding_action(cx, ModelBindingAction::Remove(rows)),
            Act::Move(rows, step) => {
                apply_model_binding_action(cx, ModelBindingAction::Move(rows, step));
            }
            Act::Menu(row, at) => {
                cx.state.models.menu = Some((row, at));
                ui.ctx().request_repaint();
            }
            Act::Sections(row, at) => {
                cx.state.models.sections = Some((row, at));
                ui.ctx().request_repaint();
            }
        }
    }
}

/// The row menu: Locate file…, Copy path, Move up, Move down and Remove, on
/// the selected rows when the row is one of them, else on it alone. A
/// library held without a file on disk has no file to locate, so its row
/// offers no Locate file…, and Copy path copies only the rows that have a
/// path.
fn row_menu(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>, rows: &[Row]) {
    let Some((row, position)) = cx.state.models.menu else {
        return;
    };
    let Some(shown) = rows.get(row) else {
        cx.state.models.menu = None;
        return;
    };
    #[derive(Clone, Copy)]
    enum Choice {
        Locate,
        Copy,
        Move(Step),
        Remove,
    }
    let selected = selected_rows(&cx.state.models.table, rows.len());
    let reached = if selected.contains(&row) {
        selected
    } else {
        vec![row]
    };
    let locate_unavailable = add_unavailable(ui.ctx());
    let paths = reached
        .iter()
        .filter_map(|row| rows.get(*row))
        .filter(|row| row.origin.is_none())
        .map(|row| row.file.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let menu_id = egui::Id::new((TABLE_ID, "menu"));
    let mut open = true;
    let mut chosen = None;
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
        if shown.origin.is_none()
            && ui
                .add_enabled(
                    locate_unavailable.is_none() && reached.len() == 1,
                    egui::Button::new("Locate file\u{2026}"),
                )
                .clicked()
        {
            chosen = Some(Choice::Locate);
        }
        if ui
            .add_enabled(!paths.is_empty(), egui::Button::new("Copy path"))
            .clicked()
        {
            chosen = Some(Choice::Copy);
        }
        ui.separator();
        let count = rows.len();
        if ui
            .add_enabled(
                can_move(&reached, count, Step::Up),
                egui::Button::new("Move up").shortcut_text("Alt+Up"),
            )
            .clicked()
        {
            chosen = Some(Choice::Move(Step::Up));
        }
        if ui
            .add_enabled(
                can_move(&reached, count, Step::Down),
                egui::Button::new("Move down").shortcut_text("Alt+Down"),
            )
            .clicked()
        {
            chosen = Some(Choice::Move(Step::Down));
        }
        ui.separator();
        if ui
            .add(egui::Button::new("Remove").shortcut_text("Del"))
            .clicked()
        {
            chosen = Some(Choice::Remove);
        }
    });
    if !open || chosen.is_some() {
        cx.state.models.menu = None;
    }
    match chosen {
        Some(Choice::Locate) => locate_file(ui.ctx(), cx, &shown.library),
        Some(Choice::Copy) => ui.ctx().copy_text(paths),
        Some(Choice::Move(step)) => {
            apply_model_binding_action(cx, ModelBindingAction::Move(reached, step));
        }
        Some(Choice::Remove) => apply_model_binding_action(cx, ModelBindingAction::Remove(reached)),
        None => {}
    }
}

fn locate_file(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>, library: &str) {
    #[cfg(not(target_arch = "wasm32"))]
    model_file::start_locate(ctx, cx, library);
    #[cfg(target_arch = "wasm32")]
    let _ = (ctx, cx, library);
}

/// The section drop-down of one row: Automatic, then the file's sections.
fn section_menu(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>, rows: &[Row]) {
    let Some((row, position)) = cx.state.models.sections else {
        return;
    };
    let Some(shown) = rows.get(row).filter(|row| !row.sections.is_empty()) else {
        cx.state.models.sections = None;
        return;
    };
    let menu_id = egui::Id::new((TABLE_ID, "sections"));
    let mut open = true;
    let mut chosen: Option<Option<String>> = None;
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
            .selectable_label(shown.section.is_none(), AUTOMATIC)
            .on_hover_text("The section named for the run's process corner")
            .clicked()
        {
            chosen = Some(None);
        }
        for section in &shown.sections {
            let on = shown
                .section
                .as_deref()
                .is_some_and(|picked| picked.eq_ignore_ascii_case(section));
            if ui.selectable_label(on, section).clicked() {
                chosen = Some(Some(section.clone()));
            }
        }
    });
    if !open || chosen.is_some() {
        cx.state.models.sections = None;
    }
    if let Some(section) = chosen
        && section != shown.section
    {
        apply_model_binding_action(
            cx,
            ModelBindingAction::SetCorner {
                index: row,
                corner: section,
            },
        );
    }
}

/// Which way a move goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Up,
    Down,
}

/// One change to the files a test lists. Rows are positions in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelBindingAction {
    /// The row reads `corner`, or the section named for the run's process.
    SetCorner {
        index: usize,
        corner: Option<String>,
    },
    /// Tick or untick the rows.
    SetEnabled(Vec<usize>, bool),
    /// Move each row one place, as far as the rows around it let it.
    Move(Vec<usize>, Step),
    Remove(Vec<usize>),
    /// Add the library the project holds by this name, at the end.
    Attach(String),
    /// Point the row of the first library at the second, keeping its tick
    /// and, when the new file declares it, its section.
    Repoint {
        library: String,
        to: String,
    },
}

/// The rows `rows` of `bindings` moved one place `step` each, as far as the
/// rows beside them let them: a block moves together and stops at the end.
fn moved(bindings: &mut [SimulationPlanModelBinding], rows: &[usize], step: Step) {
    let count = bindings.len();
    let mut chosen = vec![false; count];
    for row in rows.iter().filter(|row| **row < count) {
        chosen[*row] = true;
    }
    match step {
        Step::Up => {
            for at in 1..count {
                if chosen[at] && !chosen[at - 1] {
                    bindings.swap(at - 1, at);
                    chosen.swap(at - 1, at);
                }
            }
        }
        Step::Down => {
            for at in (0..count.saturating_sub(1)).rev() {
                if chosen[at] && !chosen[at + 1] {
                    bindings.swap(at, at + 1);
                    chosen.swap(at, at + 1);
                }
            }
        }
    }
}

/// Make `action` one change of the test's plan and one undo step, or say
/// why the plan refused it and leave the plan as it was.
pub fn apply_model_binding_action(cx: &mut Cx<'_, SimulateFeature>, action: ModelBindingAction) {
    let before = cx.model.setup_snapshot(SetupParts::MODEL_BINDINGS);
    let mut candidate = cx.model.sim_setup.clone();
    let bindings = &mut candidate.model_bindings;
    let gone = || "The model libraries changed during the edit; make it again.".to_owned();
    let detail = match action {
        ModelBindingAction::SetCorner { index, corner } => {
            let Some(binding) = bindings.get_mut(index) else {
                return record_plan_refusal(cx, gone());
            };
            binding.selected_corner = corner;
            format!("Changed the section of {}.", binding.library_name)
        }
        ModelBindingAction::SetEnabled(rows, on) => {
            let mut changed = false;
            for row in rows {
                let Some(binding) = bindings.get_mut(row) else {
                    return record_plan_refusal(cx, gone());
                };
                changed |= binding.enabled != on;
                binding.enabled = on;
            }
            if !changed {
                return;
            }
            if on {
                "Ticked model libraries.".to_owned()
            } else {
                "Unticked model libraries.".to_owned()
            }
        }
        ModelBindingAction::Move(mut rows, step) => {
            rows.sort_unstable();
            rows.dedup();
            if rows.is_empty() || !can_move(&rows, bindings.len(), step) {
                return;
            }
            moved(bindings, &rows, step);
            "Moved model libraries.".to_owned()
        }
        ModelBindingAction::Remove(mut rows) => {
            rows.sort_unstable();
            rows.dedup();
            if rows.is_empty() || rows.iter().any(|row| *row >= bindings.len()) {
                return;
            }
            for row in rows.iter().rev() {
                bindings.remove(*row);
            }
            "Removed model libraries.".to_owned()
        }
        ModelBindingAction::Attach(name) => {
            let binding = match cx
                .model
                .model_library_manager
                .simulation_plan_binding(&name)
            {
                Ok(binding) => binding,
                Err(error) => return record_plan_refusal(cx, error),
            };
            bindings.push(binding);
            format!("Added model library {name}.")
        }
        ModelBindingAction::Repoint { library, to } => {
            let Some(at) = bindings
                .iter()
                .position(|binding| binding.library_name == library)
            else {
                return record_plan_refusal(cx, gone());
            };
            let mut binding = match cx.model.model_library_manager.simulation_plan_binding(&to) {
                Ok(binding) => binding,
                Err(error) => return record_plan_refusal(cx, error),
            };
            let kept = &bindings[at];
            binding.enabled = kept.enabled;
            let declares = |section: &str| {
                cx.model
                    .model_library_manager
                    .get_library(&to)
                    .is_some_and(|library| {
                        library
                            .corners
                            .values()
                            .any(|corner| corner.name.eq_ignore_ascii_case(section))
                    })
            };
            if let Some(section) = kept.selected_corner.clone().filter(|s| declares(s)) {
                binding.selected_corner = Some(section);
            }
            bindings[at] = binding;
            format!("Pointed {library} at {to}.")
        }
    };
    if let Err(error) = cx
        .model
        .model_library_manager
        .validate_simulation_plan_bindings(&candidate.model_bindings)
    {
        return record_plan_refusal(cx, error);
    }
    match candidate.commit_active_plan_configuration_change(detail) {
        Ok(receipt) => {
            cx.model.sim_setup = candidate;
            cx.model
                .record_setup_change(SimulationPage::Models.label(), before);
            invalidate_preflight(cx);
            cx.model.record_plan_receipt(receipt.status_line());
        }
        Err(error) => record_plan_refusal(cx, error.to_string()),
    }
}

#[cfg(test)]
mod tests;
