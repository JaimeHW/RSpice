//! Models: the project's model files, in the order a run reads them, and
//! what this test does with each.
//!
//! One table, flush to the surface: each file's tick, its place in that
//! order, its path as the project stores it, the section the test reads from
//! it and, only where there is something to say, its status in the words
//! Project > Dependencies and the Models page say it in, or the names it
//! shares with another file. Every file serves every
//! test: the tick and the section are this test's, and an unticked file
//! keeps its place while this test's runs leave it out. The order and the
//! list are the project's: Simulate's bar adds files to the project, and
//! moves the selected ones or removes them from it; the row menu, Delete,
//! Alt+Up, Alt+Down and Space do the same from the table. Each change is one
//! undo step.
//!
//! Add file… is the Models workspace's Add model file…, one command with
//! several doors: its sheet lists what each file holds, and whether it is
//! copied into the project or linked where it is, before Add brings it in.

use egui::{Key, Modifiers, Ui};

use crate::state::SimulationPage;
use crate::state::model_library::{ModelFileChoice, ModelLibrary, model_file_choice};
use crate::ui::icons::Icon;
use crate::ui::widgets::table::{
    Cell, Column, DataTable, LineHeights, RowKey, TableState, TextRun, fitted_standard_width,
};
use crate::ui::widgets::{ActionPlace, MenuRowReason, Problem, bar_actions, bar_button};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::SetupParts;
use crate::workbench::app_state::model::{
    ModelFileMark, ModelFileState, ModelFileStatus, PlanModelOrigin,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight, record_plan_refusal};

const TABLE_ID: &str = "workbench.simulate.models";

/// What a row's Section cell reads when the test chooses none of the file's
/// sections.
const NONE_CHOSEN: &str = "None";

/// What a row's Status says when the test chooses none of the file's
/// sections, which a run needs one of.
const CHOOSE_A_SECTION: &str = "Choose a section";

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

/// What the page keeps between frames. Runtime-only: the project holds the
/// files and the test its choices; this holds how the reader is looking at
/// them.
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
    up: bool,
    down: bool,
    remove: bool,
    /// The library whose file Locate… looks for.
    locate: Option<String>,
}

/// One row as drawn: one of the project's files, with this test's choice.
struct Row {
    library: String,
    enabled: bool,
    /// The file's path, or the library's name when it is no file on disk.
    file: String,
    /// Where the library came from, when it is no file on disk.
    origin: Option<PlanModelOrigin>,
    sections: Vec<String>,
    /// The file's sections the test reads, in the order it reads them.
    chosen: Vec<String>,
    /// Where the file stands, as every place that lists it says.
    status: Option<ModelFileStatus>,
    /// The section the row picks that the file does not declare.
    section_missing: Option<String>,
    /// The Corners & sweeps rows that step the file's sections themselves, in
    /// place of the ones chosen here.
    stepped_by: Vec<String>,
    /// Two of the sections the row picks that define one card two ways, in a
    /// few words and then in full, which a run refuses.
    clash: Option<(String, String)>,
}

impl Row {
    fn of(model: &Model, library: &ModelLibrary) -> Self {
        let choices = &model.sim_setup.model_file_choices;
        let choice = model_file_choice(choices, &library.name);
        let file = model.plan_model_file(&library.name);
        let clashes = model.section_clashes();
        let clash = clashes
            .iter()
            .find(|clash| clash.library == library.name && clash.run_set_row.is_none())
            .map(|clash| (clash.label(), clash.sentence(file_name(&file))));
        Self {
            clash,
            library: library.name.clone(),
            enabled: choice.is_none_or(|choice| choice.enabled),
            file,
            origin: model.plan_model_origin(&library.name),
            sections: model.plan_model_sections(&library.name),
            chosen: crate::state::model_library::corners_read(library, choices)
                .into_iter()
                .flatten()
                .collect(),
            status: model.model_file_status(&library.name),
            section_missing: model.plan_model_section_missing(&library.name, choices),
            stepped_by: model
                .sim_setup
                .run_set
                .rows_stepping(&library.name)
                .map(|row| row.name.clone())
                .collect(),
        }
    }

    /// Whether the file can be read where the row says it is.
    fn readable(&self) -> bool {
        self.status.as_ref().is_none_or(ModelFileStatus::readable)
    }

    /// Whether the file has sections and the test chooses none of them.
    fn unchosen(&self) -> bool {
        !self.sections.is_empty() && self.chosen.is_empty()
    }

    /// The row's Status: the file's status when it is a problem, else the
    /// section it picks that the file does not declare, else the two it picks
    /// that define one card two ways, else its status in Dependencies'
    /// words, with the names it shares with another file. A
    /// ticked file that a run cannot read stops the run; an unticked one is
    /// left out of it, and a changed one is read as it is now, so those only
    /// warn.
    fn status_cell(&self) -> Cell {
        let stops = |enabled: bool| {
            if enabled {
                Problem::Failure
            } else {
                Problem::Warning
            }
        };
        if let Some(status) = &self.status
            && status.mark() != ModelFileMark::None
        {
            let problem = match status.mark() {
                ModelFileMark::Error => stops(self.enabled),
                _ => Problem::Warning,
            };
            return Cell::problem(status.label(), problem).hint(status.detail());
        }
        if let Some(section) = &self.section_missing {
            return Cell::problem(
                format!("Section {section} is not in this file"),
                stops(self.enabled),
            );
        }
        if let Some((label, sentence)) = &self.clash {
            return Cell::problem(label.clone(), Problem::Failure).hint(sentence.clone());
        }
        if self.unchosen() {
            return Cell::problem(CHOOSE_A_SECTION, stops(self.enabled)).hint(format!(
                "A run reads one or more of {}'s sections; choose them in the Section column.",
                file_name(&self.file)
            ));
        }
        match &self.status {
            Some(status) => match (status.shared_label(), status.shared_words()) {
                (Some(shared), Some(words)) => {
                    Cell::text(format!("{} \u{b7} {shared}", status.label()))
                        .secondary()
                        .hint(words)
                }
                _ => Cell::text(status.label()).secondary().hint(status.detail()),
            },
            None => Cell::empty(),
        }
    }

    fn cells(&self, order: usize) -> Vec<Cell> {
        // A file with no sections, or one that cannot be read, offers none.
        let section = if self.sections.is_empty() || !self.readable() {
            Cell::absent()
        } else {
            let chosen = if self.chosen.is_empty() {
                Cell::text(NONE_CHOSEN).secondary()
            } else {
                Cell::text(self.chosen.join(" + "))
            };
            let chosen = match self.stepped_by.as_slice() {
                [] => chosen,
                rows => {
                    let rows = rows.join(", ");
                    chosen.suffix(format!("set by {rows}")).hint(format!(
                        "Corners & sweeps steps this file's sections in its row {rows}, so a \
                             run reads the sections of that row. Clear the row's values to read \
                             the ones chosen here."
                    ))
                }
            };
            chosen.trailing(Icon::ChevronDown).editable()
        };
        let status = self.status_cell();
        // A library held without a file is named, with where it came from
        // when it was written in Models. A file is named alone, and says
        // where it is under the pointer.
        let file = match self.origin {
            Some(origin) => match origin.words() {
                Some(words) => Cell::code(self.file.clone()).suffix(words),
                None => Cell::code(self.file.clone()),
            },
            None => {
                let name = file_name(&self.file);
                if name == self.file {
                    Cell::code(name)
                } else {
                    Cell::code(name).hint(self.file.clone())
                }
            }
        };
        vec![
            Cell::runs(vec![TextRun::Muted((order + 1).to_string())]).check(self.enabled),
            file,
            section,
            status,
        ]
    }
}

/// The name of the file at `path`, as written on either host.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn rows(model: &Model) -> Vec<Row> {
    model
        .model_library_manager
        .card_files()
        .into_iter()
        .map(|library| Row::of(model, library))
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
    // What each file holds on disk is looked at on events, never on a
    // frame: opening the page is one, as is a change to the project or its
    // catalogue. The frame the page last drew on, which tells the two apart,
    // is kept in the context: it is nothing a reader sees.
    let frame = ui.ctx().cumulative_frame_nr();
    let drawn = egui::Id::new((TABLE_ID, "drawn on"));
    let opened = ui.ctx().data_mut(|data| {
        let last = data.get_temp::<u64>(drawn);
        data.insert_temp(drawn, frame);
        last.is_none_or(|last| last + 1 < frame)
    });
    cx.model.keep_model_files_looked_at(opened);

    let pressed = std::mem::take(&mut cx.state.models.pressed);
    let rows = rows(cx.model);
    if rows.is_empty() {
        crate::workbench::design_system::empty_state(
            ui,
            crate::workbench::design_system::WorkbenchIcon::Models,
            "No model files",
            "The project has no model files. The Add file\u{2026} button adds them here, in \
             the order a run reads them.",
        );
    } else {
        table(ui, cx, &rows);
        row_menu(ui, cx, &rows);
        section_menu(ui, cx, &rows);
    }
    let selected = selected_rows(&cx.state.models.table, rows.len());
    if pressed.up {
        apply_model_file_action(cx, ModelFileAction::Move(selected.clone(), Step::Up));
    }
    if pressed.down {
        apply_model_file_action(cx, ModelFileAction::Move(selected.clone(), Step::Down));
    }
    if pressed.remove {
        apply_model_file_action(cx, ModelFileAction::Remove(selected));
    }
    if pressed.add {
        cx.wb
            .outbox
            .push(crate::workbench::framework::feature::Execute(
                crate::workbench::framework::command_registry::ids::ADD_MODEL_FILE,
            ));
    }
    if let Some(library) = pressed.locate {
        locate_file(cx, &library);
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

/// The page's buttons in Simulate's bar: Add file…, then Move up, Move down
/// and Remove, which act on the selected rows, and Locate…, which points
/// the one selected row at its file, or with no row selected the first file
/// not found. Returns what was pressed, which [`hold_presses`] keeps for the
/// page to apply after its table.
pub(super) fn bar(ui: &mut Ui, cx: &Cx<'_, SimulateFeature>) -> BarPresses {
    let listed = cx.model.model_library_manager.card_files();
    let count = listed.len();
    let selected = selected_rows(&cx.state.models.table, count);
    let locked = files_locked(cx.model);
    let unmoved = |step: Step, end: &str| {
        if let Some(locked) = locked {
            Some(locked.to_owned())
        } else if selected.is_empty() {
            Some("Select a model file first.".to_owned())
        } else {
            unmoved(&selected, count, step, end)
        }
    };
    let unremovable = if let Some(locked) = locked {
        Some(locked.to_owned())
    } else if selected.is_empty() {
        Some("Select a model file first.".to_owned())
    } else {
        removal_refusal(cx.model, &selected)
    };
    // With no row selected, Locate… looks for the first file not found, so
    // a file that moved is located without finding its row first.
    let missing = match selected.as_slice() {
        [] => cx.model.missing_model_files().into_iter().next(),
        _ => None,
    };
    let one = match selected.as_slice() {
        [one] => listed.get(*one).map(|library| library.name.clone()),
        _ => missing.clone(),
    };
    let unlocatable = match &one {
        None => Some("Select one model file first.".to_owned()),
        Some(library) => cx.model.model_file_locate_refusal(library),
    };
    let hover = match missing
        .as_deref()
        .and_then(|library| cx.model.model_file_status(library))
    {
        Some(status) => match status.state {
            ModelFileState::NotFound { file, .. } => {
                format!("{file} is not found. Point the project at the file where it is now.")
            }
            _ => String::new(),
        },
        None => "Point the selected row at its file where it is now.".to_owned(),
    };
    let actions = [
        (
            "Add file\u{2026}",
            locked.map(str::to_owned),
            "Add model files to the project; a run reads them in list order.",
        ),
        ("Move up", unmoved(Step::Up, "top"), ""),
        ("Move down", unmoved(Step::Down, "bottom"), ""),
        (
            "Remove",
            unremovable,
            "Remove the selected files from the project.",
        ),
        ("Locate\u{2026}", unlocatable, hover.as_str()),
    ];
    let mut pressed = [false; 5];
    bar_actions(
        ui,
        "models actions",
        &[0_usize, 1, 2, 3, 4],
        |ui, action, place| {
            let (label, refusal, hover) = &actions[action];
            let button = bar_button(ui, place, label, refusal.as_deref());
            let button = match place {
                ActionPlace::Bar if !hover.is_empty() => button.on_hover_text(*hover),
                _ => button,
            };
            pressed[action] |= button.clicked();
        },
    );
    let [add, up, down, remove, locate] = pressed;
    BarPresses {
        add,
        up,
        down,
        remove,
        locate: locate.then_some(one).flatten(),
    }
}

/// Why the project's model files cannot change now: no project is open, or
/// it is read-only. The same words the change would be refused in.
fn files_locked(model: &Model) -> Option<&'static str> {
    if !model.project_open.is_open() {
        Some("Open a project before changing its model files.")
    } else if model.safe_mode.project_read_only() {
        Some("The project is open read-only, so its model files cannot change.")
    } else {
        None
    }
}

/// Why the rows `rows` cannot take the step `step` in a list of `count`, if
/// they cannot: they stand at its `end` already.
fn unmoved(rows: &[usize], count: usize, step: Step, end: &str) -> Option<String> {
    (!can_move(rows, count, step))
        .then(|| format!("The selected files are already at the {end} of the list."))
}

/// Why the rows `rows` cannot leave the project, if one of them cannot: a
/// model written in Models is deleted there.
fn removal_refusal(model: &Model, rows: &[usize]) -> Option<String> {
    let listed = model.model_library_manager.card_files();
    rows.iter()
        .filter_map(|row| listed.get(*row))
        .find(|library| library.source_authority.is_project_owned())
        .map(|library| format!("{} is written in Models; delete it there.", library.name))
}

/// Keep what was pressed in the bar for the page to apply after its table
/// this frame.
pub(super) fn hold_presses(cx: &mut Cx<'_, SimulateFeature>, presses: BarPresses) {
    cx.state.models.pressed = presses;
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
        // Under the cell, as every combo's list opens, whether a press or
        // a key opened it, so the cell and the row's status stay in view.
        let t = crate::ui::tokens::Tokens::get(ui.ctx());
        let heights = LineHeights::standard(&t);
        let below = egui::pos2(
            top.x + widths[..column].iter().sum::<f32>(),
            top.y + heights.head + heights.row * (row + 1) as f32,
        );
        acts.push(Act::Sections(row, below));
    }

    for act in acts {
        match act {
            Act::Enable(rows, on) => {
                apply_model_file_action(cx, ModelFileAction::SetEnabled(rows, on));
            }
            Act::Remove(rows) => apply_model_file_action(cx, ModelFileAction::Remove(rows)),
            Act::Move(rows, step) => {
                apply_model_file_action(cx, ModelFileAction::Move(rows, step));
            }
            Act::Menu(row, at) => {
                cx.state.models.menu = Some((row, at));
                // Kept open by egui, so Escape and a press outside close
                // it and no shortcut takes a key while it is open.
                egui::Popup::open_id(ui.ctx(), row_menu_id());
                ui.ctx().request_repaint();
            }
            Act::Sections(row, at) => {
                cx.state.models.sections = Some((row, at));
                // Kept open by egui, so Escape and a press outside close
                // it and no shortcut takes a key while it is open.
                egui::Popup::open_id(ui.ctx(), sections_menu_id());
                ui.ctx().request_repaint();
            }
        }
    }
}

/// The id egui keeps the row menu's open state under.
fn row_menu_id() -> egui::Id {
    egui::Id::new((TABLE_ID, "menu"))
}

/// The row menu: Locate…, Copy path, Move up, Move down and Remove, on
/// the selected rows when the row is one of them, else on it alone. A
/// library held without a file on disk has no file to locate, so its row
/// offers no Locate…, and Copy path copies only the rows that have a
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
    let unlocatable = if reached.len() == 1 {
        cx.model.model_file_locate_refusal(&shown.library)
    } else {
        Some("Select one model file first.".to_owned())
    };
    let paths = reached
        .iter()
        .filter_map(|row| rows.get(*row))
        .filter(|row| row.origin.is_none())
        .map(|row| row.file.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let menu_id = row_menu_id();
    let mut chosen = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        ui.layer_id(),
    )
    .open_memory(None::<egui::SetOpenCommand>)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        // A model written in Models has no file to locate, so its menu
        // offers none; any other row's is greyed with why it cannot.
        if shown.origin != Some(PlanModelOrigin::WrittenInModels) {
            let locate = ui.add_enabled(unlocatable.is_none(), egui::Button::new("Locate\u{2026}"));
            if let Some(refusal) = &unlocatable {
                locate.menu_row_reason(refusal.clone());
            } else if locate.clicked() {
                chosen = Some(Choice::Locate);
            }
        }
        if ui
            .add_enabled(!paths.is_empty(), egui::Button::new("Copy path"))
            .clicked()
        {
            chosen = Some(Choice::Copy);
        }
        ui.separator();
        let count = rows.len();
        // Each change is greyed with why it would be refused: a project
        // that cannot change, a row already at the end, a model written in
        // Models.
        let locked = files_locked(cx.model);
        let mut offer =
            |ui: &mut Ui, label: &str, shortcut: &str, refusal: Option<String>, choice| {
                let row = ui.add_enabled(
                    refusal.is_none(),
                    egui::Button::new(label).shortcut_text(shortcut),
                );
                if let Some(refusal) = refusal {
                    row.menu_row_reason(refusal);
                } else if row.clicked() {
                    chosen = Some(choice);
                }
            };
        let moved = |step, end| {
            locked
                .map(str::to_owned)
                .or_else(|| unmoved(&reached, count, step, end))
        };
        offer(
            ui,
            "Move up",
            "Alt+Up",
            moved(Step::Up, "top"),
            Choice::Move(Step::Up),
        );
        offer(
            ui,
            "Move down",
            "Alt+Down",
            moved(Step::Down, "bottom"),
            Choice::Move(Step::Down),
        );
        ui.separator();
        let removal = locked
            .map(str::to_owned)
            .or_else(|| removal_refusal(cx.model, &reached));
        offer(ui, "Remove", "Del", removal, Choice::Remove);
    });
    if !egui::Popup::is_id_open(ui.ctx(), menu_id) || chosen.is_some() {
        egui::Popup::close_id(ui.ctx(), menu_id);
        cx.state.models.menu = None;
    }
    match chosen {
        Some(Choice::Locate) => locate_file(cx, &shown.library),
        Some(Choice::Copy) => ui.ctx().copy_text(paths),
        Some(Choice::Move(step)) => {
            apply_model_file_action(cx, ModelFileAction::Move(reached, step));
        }
        Some(Choice::Remove) => apply_model_file_action(cx, ModelFileAction::Remove(reached)),
        None => {}
    }
}

/// Locate…: the Models workspace's own, which every door to it calls,
/// so the row is repaired the way the Models page repairs it.
fn locate_file(cx: &mut Cx<'_, SimulateFeature>, library: &str) {
    cx.wb
        .outbox
        .push(crate::workbench::framework::requests::LocateModelFile {
            library: library.to_owned(),
        });
}

/// The id egui keeps the Section menu's open state under.
fn sections_menu_id() -> egui::Id {
    egui::Id::new((TABLE_ID, "sections"))
}

/// The section menu of one row: a tick for each of the file's sections, the
/// ones the test reads ticked. It stays open while sections are ticked, so
/// several are chosen in one visit.
fn section_menu(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>, rows: &[Row]) {
    let Some((row, position)) = cx.state.models.sections else {
        return;
    };
    let Some(shown) = rows.get(row).filter(|row| !row.sections.is_empty()) else {
        cx.state.models.sections = None;
        return;
    };
    let menu_id = sections_menu_id();
    let mut chosen: Option<Vec<String>> = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(position),
        ui.layer_id(),
    )
    .open_memory(None::<egui::SetOpenCommand>)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        // As tall as the room under its top, scrolling when the file
        // has more sections than that.
        let room = ui.ctx().content_rect().bottom()
            - ui.next_widget_position().y
            - 2.0 * ui.spacing().interact_size.y;
        crate::ui::widgets::menu_scroll_area(room, room)
            .id_salt((TABLE_ID, "sections", row))
            .show(ui, |ui| {
                for section in &shown.sections {
                    let held = |picked: &String| picked.eq_ignore_ascii_case(section);
                    let mut on = shown.chosen.iter().any(held);
                    if ui.checkbox(&mut on, section).changed() {
                        let mut next = shown.chosen.clone();
                        if on {
                            next.push(section.clone());
                        } else {
                            next.retain(|picked| !held(picked));
                        }
                        chosen = Some(next);
                    }
                }
            });
    });
    if !egui::Popup::is_id_open(ui.ctx(), menu_id) {
        cx.state.models.sections = None;
    }
    if let Some(sections) = chosen {
        apply_model_file_action(
            cx,
            ModelFileAction::SetSections {
                index: row,
                sections,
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

/// One change to the project's files or to this test's choices on them.
/// Rows are positions in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelFileAction {
    /// The test reads the row's sections `sections`, in that order; none
    /// leaves a run asking for one.
    SetSections { index: usize, sections: Vec<String> },
    /// Tick or untick the rows for this test.
    SetEnabled(Vec<usize>, bool),
    /// Move each row one place in the project's order, as far as the rows
    /// around it let it.
    Move(Vec<usize>, Step),
    /// Remove the rows' files from the project.
    Remove(Vec<usize>),
}

/// The rows `rows` of `items` moved one place `step` each, as far as the
/// rows beside them let them: a block moves together and stops at the end.
fn moved<T>(items: &mut [T], rows: &[usize], step: Step) {
    let count = items.len();
    let mut chosen = vec![false; count];
    for row in rows.iter().filter(|row| **row < count) {
        chosen[*row] = true;
    }
    match step {
        Step::Up => {
            for at in 1..count {
                if chosen[at] && !chosen[at - 1] {
                    items.swap(at - 1, at);
                    chosen.swap(at - 1, at);
                }
            }
        }
        Step::Down => {
            for at in (0..count.saturating_sub(1)).rev() {
                if chosen[at] && !chosen[at + 1] {
                    items.swap(at, at + 1);
                    chosen.swap(at, at + 1);
                }
            }
        }
    }
}

/// This test's choice for `library`, made the default one first when it has
/// none: read it, under the file's typical section.
fn choice_for<'a>(
    choices: &'a mut Vec<ModelFileChoice>,
    library: &ModelLibrary,
) -> &'a mut ModelFileChoice {
    let at = match choices
        .iter()
        .position(|choice| choice.file.eq_ignore_ascii_case(&library.name))
    {
        Some(at) => at,
        None => {
            choices.push(ModelFileChoice {
                file: library.name.clone(),
                enabled: true,
                sections: crate::state::model_library::corners_read(library, &[])
                    .into_iter()
                    .flatten()
                    .collect(),
            });
            choices.len() - 1
        }
    };
    &mut choices[at]
}

/// Make `action` one change and one undo step, or say why it was refused
/// and leave everything as it was.
pub fn apply_model_file_action(cx: &mut Cx<'_, SimulateFeature>, action: ModelFileAction) {
    let gone = || "The model files changed during the edit; make it again.".to_owned();
    let listed = cx
        .model
        .model_library_manager
        .card_files()
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    match action {
        ModelFileAction::SetSections { index, sections } => {
            let Some(library) = listed.get(index) else {
                return record_plan_refusal(cx, gone());
            };
            let held = cx.model.plan_model_sections(&library.name);
            if let Some(section) = sections
                .iter()
                .find(|section| !held.iter().any(|held| held.eq_ignore_ascii_case(section)))
            {
                return record_plan_refusal(
                    cx,
                    format!("{} has no section named {section}.", library.name),
                );
            }
            let mut read: Vec<String> = Vec::new();
            for section in sections {
                if !read.iter().any(|kept| kept.eq_ignore_ascii_case(&section)) {
                    read.push(section);
                }
            }
            let detail = format!("Changed the sections of {}.", library.name);
            change_choices(cx, detail, |choices| {
                choice_for(choices, library).sections = read;
            });
        }
        ModelFileAction::SetEnabled(rows, on) => {
            if rows.iter().any(|row| *row >= listed.len()) {
                return record_plan_refusal(cx, gone());
            }
            let detail = if on {
                "Ticked model files.".to_owned()
            } else {
                "Unticked model files.".to_owned()
            };
            change_choices(cx, detail, |choices| {
                for row in &rows {
                    choice_for(choices, &listed[*row]).enabled = on;
                }
            });
        }
        ModelFileAction::Move(mut rows, step) => {
            rows.sort_unstable();
            rows.dedup();
            if rows.is_empty() || !can_move(&rows, listed.len(), step) {
                return;
            }
            let mut order = listed
                .iter()
                .map(|library| library.name.clone())
                .collect::<Vec<_>>();
            moved(&mut order, &rows, step);
            let mut candidate = cx.model.model_library_manager.clone();
            for (place, name) in order.iter().enumerate() {
                if let Err(error) = candidate.move_library(name, place) {
                    return record_plan_refusal(cx, error);
                }
            }
            publish_files(cx, candidate, "Moved model files.");
        }
        ModelFileAction::Remove(mut rows) => {
            rows.sort_unstable();
            rows.dedup();
            if rows.is_empty() || rows.iter().any(|row| *row >= listed.len()) {
                return;
            }
            if let Some(refusal) = removal_refusal(cx.model, &rows) {
                return record_plan_refusal(cx, refusal);
            }
            let mut candidate = cx.model.model_library_manager.clone();
            for row in &rows {
                candidate.remove_library(&listed[*row].name);
            }
            publish_files(cx, candidate, "Removed model files from the project.");
        }
    }
}

/// Commit `change` to the open test's choices as one undo step.
fn change_choices(
    cx: &mut Cx<'_, SimulateFeature>,
    detail: String,
    change: impl FnOnce(&mut Vec<ModelFileChoice>),
) {
    let before = cx.model.setup_snapshot(SetupParts::MODEL_FILES);
    let mut candidate = cx.model.sim_setup.clone();
    change(&mut candidate.model_file_choices);
    if candidate.model_file_choices == cx.model.sim_setup.model_file_choices {
        return;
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

/// Publish a change to the project's files as one undo step.
fn publish_files(
    cx: &mut Cx<'_, SimulateFeature>,
    candidate: crate::state::ModelLibraryManager,
    detail: &str,
) {
    match crate::workbench::app_state::design_history::publish_model_library_set_candidate(
        cx.model, candidate, detail,
    ) {
        Ok(Some(_)) => invalidate_preflight(cx),
        Ok(None) => {}
        Err(error) => record_plan_refusal(cx, error),
    }
}

#[cfg(test)]
mod tests;
