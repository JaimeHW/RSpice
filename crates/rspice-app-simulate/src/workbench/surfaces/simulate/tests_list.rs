//! The tests list at the top of the Simulate navigator: every test of the
//! project in the order the reader keeps them, each with its tick for the
//! enabled tests' run, its newest run or what keeps it from running, and
//! its row menu and keys.
//!
//! A click opens a test; Ctrl+click and Shift+click select several, which
//! the menu, the ticks and Delete act on together. A double-click or F2
//! renames a test in place. Each command is one step of Simulate's Undo.

use std::collections::HashMap;

use egui::{Key, Modifiers, Ui};

use crate::product::{ObjectRevision, SimulationPlanId};
use crate::state::{PreflightReport, PreparedRunReceipt};
use crate::ui::widgets::table::EditOutcome;
use crate::ui::widgets::{ListRename, ListRow, Problem};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, invalidate_preflight, record_plan_refusal};

#[cfg(test)]
mod tests;

/// The name a new test takes, numbered past the ones the project holds.
const NEW_TEST_NAME: &str = "Test";

/// What the tests list keeps between frames.
#[derive(Debug, Clone, Default)]
pub struct TestsListState {
    /// The tests selected, the open one among them, in the order the reader
    /// picked them.
    selected: Vec<SimulationPlanId>,
    /// The test being renamed in its row, and what has been typed.
    rename: Option<TestRename>,
    /// What the last check found in each test, by the revision it read: a
    /// test put away keeps its mark until it changes.
    findings: HashMap<SimulationPlanId, Findings>,
    /// What the Simulate menu asked of the tests since the surface last drew.
    asked: Vec<TestsAction>,
}

impl TestsListState {
    /// Carry `action` out when the Simulate surface next draws, as if the
    /// list's own menu had asked.
    pub(crate) fn ask(&mut self, action: TestsAction) {
        self.asked.push(action);
    }

    /// What the Simulate menu asked since the last call.
    pub(crate) fn take_asked(&mut self) -> Vec<TestsAction> {
        std::mem::take(&mut self.asked)
    }
}

/// A name being typed into its row.
#[derive(Debug, Clone)]
struct TestRename {
    id: SimulationPlanId,
    text: String,
    focus: bool,
}

/// What a check found in one revision of a test.
#[derive(Debug, Clone, Copy)]
struct Findings {
    revision: ObjectRevision,
    count: usize,
    worst: Option<Problem>,
}

/// What the reader asked of the tests list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TestsAction {
    /// Open the test in place of the one that is.
    Open(SimulationPlanId),
    /// Take the tests into the enabled tests' run, or leave them out.
    SetEnabled(Vec<SimulationPlanId>, bool),
    /// Add an empty test and open it.
    New,
    /// Copy the test, everything it sets up, and open the copy.
    Duplicate(SimulationPlanId),
    /// Open the test's name for typing in its row.
    StartRename(SimulationPlanId),
    /// Name the test what was typed.
    CommitName(SimulationPlanId, String),
    /// Delete the tests; their runs stay in Results.
    Delete(Vec<SimulationPlanId>),
    /// Move the test one place up (-1) or down (1).
    Move(SimulationPlanId, isize),
    /// Compare the test with another.
    Compare(SimulationPlanId),
    /// Write the test's setup to a file.
    Export(SimulationPlanId),
    /// Add a test from a setup file.
    Import,
}

/// One test as its row names it.
struct TestRow {
    id: SimulationPlanId,
    name: String,
    enabled: bool,
    open: bool,
    revision: Option<ObjectRevision>,
    /// The sequence of its newest kept run.
    last_run: Option<u64>,
}

/// The project's tests in the list's order.
fn test_rows(model: &Model) -> Vec<TestRow> {
    let setup = &model.sim_setup;
    let open = setup.stable_analysis_plan().ok().map(|plan| plan.id());
    setup
        .plan_order()
        .into_iter()
        .map(|id| {
            let revision = if open == Some(id) {
                setup
                    .stable_analysis_plan()
                    .ok()
                    .map(|plan| plan.revision())
            } else {
                setup
                    .inactive_plans()
                    .iter()
                    .find(|plan| plan.id() == id)
                    .map(|plan| plan.revision())
            };
            TestRow {
                id,
                name: setup
                    .plan_name(id)
                    .map_or_else(String::new, ToString::to_string),
                enabled: setup.plan_enabled(id).unwrap_or(true),
                open: open == Some(id),
                revision,
                last_run: newest_run(model, id),
            }
        })
        .collect()
}

/// The sequence of the newest kept run of the test `id`.
fn newest_run(model: &Model, id: SimulationPlanId) -> Option<u64> {
    test_runs(model, id).max()
}

/// The sequences of the kept runs of the test `id`.
fn test_runs(model: &Model, id: SimulationPlanId) -> impl Iterator<Item = u64> + '_ {
    model
        .simulation
        .retained
        .runs
        .iter()
        .filter_map(move |run| {
            (run.prepared_receipt()
                .and_then(PreparedRunReceipt::simulation_plan_id)
                == Some(id))
            .then_some(run.id)
        })
}

/// How many findings `report` holds, and the mark of the worst.
fn report_findings(report: &PreflightReport) -> (usize, Option<Problem>) {
    let worst = if !report.blockers.is_empty() {
        Some(Problem::Failure)
    } else if !report.advisories.is_empty() {
        Some(Problem::Warning)
    } else {
        None
    };
    (report.blockers.len() + report.advisories.len(), worst)
}

fn problem_count(count: usize) -> String {
    if count == 1 {
        "1 problem".to_owned()
    } else {
        format!("{count} problems")
    }
}

impl TestsListState {
    /// Keep what `report` found in the test it read, by its revision.
    fn remember(&mut self, report: Option<&PreflightReport>) {
        let Some(report) = report else {
            return;
        };
        let (Some(id), Some(revision)) =
            (report.simulation_plan_id, report.simulation_plan_revision)
        else {
            return;
        };
        let (count, worst) = report_findings(report);
        self.findings.insert(
            id,
            Findings {
                revision,
                count,
                worst,
            },
        );
    }

    /// What the check found in `row`'s test as it stands, when it read it.
    fn findings_for(&self, row: &TestRow) -> Option<Findings> {
        self.findings
            .get(&row.id)
            .filter(|findings| Some(findings.revision) == row.revision)
            .copied()
    }

    /// The tests a command on `pressed` acts on: the selection when it is
    /// among them, else `pressed` alone.
    fn targets(&self, pressed: SimulationPlanId) -> Vec<SimulationPlanId> {
        if self.selected.contains(&pressed) {
            self.selected.clone()
        } else {
            vec![pressed]
        }
    }
}

/// Draw the tests list; what the reader asked of it, in the order asked.
pub(crate) fn tests_list(
    ui: &mut Ui,
    model: &Model,
    report: Option<&PreflightReport>,
    list: &mut TestsListState,
) -> Vec<TestsAction> {
    let rows = test_rows(model);
    list.remember(report);
    list.findings
        .retain(|id, _| rows.iter().any(|row| row.id == *id));
    let open = rows.iter().find(|row| row.open).map(|row| row.id);
    list.selected
        .retain(|id| rows.iter().any(|row| row.id == *id));
    if let Some(open) = open
        && !list.selected.contains(&open)
    {
        list.selected = vec![open];
    }
    if list
        .rename
        .as_ref()
        .is_some_and(|field| !rows.iter().any(|row| row.id == field.id))
    {
        list.rename = None;
    }

    let mut actions = Vec::new();
    let mut menu = None;
    let mut row_ids = Vec::with_capacity(rows.len());
    let mut focused = None;
    for (index, row) in rows.iter().enumerate() {
        let (meta, problem) = match list.findings_for(row) {
            Some(findings) if findings.count > 0 => (problem_count(findings.count), findings.worst),
            _ => (
                row.last_run
                    .map(|sequence| format!("Run {sequence}"))
                    .unwrap_or_default(),
                None,
            ),
        };
        let renaming = list.rename.as_mut().filter(|field| field.id == row.id);
        let rename = renaming.map(|field| ListRename {
            text: &mut field.text,
            focus: std::mem::take(&mut field.focus),
        });
        let mut shown = ListRow::new(&row.name)
            .check(row.enabled)
            .open(row.open)
            .selected(list.selected.contains(&row.id))
            .problem(problem)
            .renaming(rename);
        if !meta.is_empty() {
            shown = shown.meta(&meta);
        }
        let shown = shown.show(ui);
        // Escape in the name being typed is the field's: it drops what was
        // typed, and no shortcut takes the key first.
        if let Some(field) = &shown.rename_field {
            crate::workbench::app_state::session::shortcuts::report_escape_owner(field);
        }
        let response = &shown.response;
        row_ids.push(response.id);
        if response.has_focus() {
            focused = Some(index);
        }
        if let Some(on) = shown.checked {
            actions.push(TestsAction::SetEnabled(list.targets(row.id), on));
        }
        match shown.renamed {
            Some(EditOutcome::Commit | EditOutcome::Left) => {
                if let Some(field) = list.rename.take() {
                    actions.push(TestsAction::CommitName(field.id, field.text));
                }
            }
            Some(EditOutcome::Cancel) => list.rename = None,
            None => {}
        }
        if response.clicked() {
            response.request_focus();
            let modifiers = ui.input(|input| input.modifiers);
            if modifiers.command {
                // Ctrl+click takes a test into the selection or out of it;
                // the open test stays in it.
                if Some(row.id) != open {
                    if let Some(at) = list.selected.iter().position(|id| *id == row.id) {
                        list.selected.remove(at);
                    } else {
                        list.selected.push(row.id);
                    }
                }
            } else if modifiers.shift {
                // Shift+click selects from the open test to this one.
                let from = rows.iter().position(|other| Some(other.id) == open);
                let (low, high) = match from {
                    Some(from) => (from.min(index), from.max(index)),
                    None => (index, index),
                };
                list.selected = rows[low..=high].iter().map(|other| other.id).collect();
                if let Some(open) = open
                    && let Some(at) = list.selected.iter().position(|id| *id == open)
                {
                    list.selected.swap(0, at);
                }
            } else if !row.open {
                actions.push(TestsAction::Open(row.id));
            }
        }
        if response.double_clicked() {
            actions.push(TestsAction::StartRename(row.id));
        }
        if response.secondary_clicked() {
            let at = response
                .interact_pointer_pos()
                .unwrap_or_else(|| response.rect.left_bottom());
            menu = Some((at, row.id));
        }
    }
    if let Some(index) = focused
        && list.rename.is_none()
    {
        keys(ui, &rows, index, &row_ids, list, &mut actions);
    }
    if let Some(action) = row_menu(ui.ctx(), &rows, list, menu) {
        actions.push(action);
    }
    actions
}

/// The list's keys while the row at `index` holds the keyboard: Up and Down
/// open the test above or below, Alt with them moves the test, Enter opens
/// it, F2 renames it, Ctrl+D duplicates it and Delete deletes the selected
/// tests.
fn keys(
    ui: &mut Ui,
    rows: &[TestRow],
    index: usize,
    row_ids: &[egui::Id],
    list: &TestsListState,
    actions: &mut Vec<TestsAction>,
) {
    let row = &rows[index];
    ui.memory_mut(|memory| {
        memory.set_focus_lock_filter(
            row_ids[index],
            egui::EventFilter {
                horizontal_arrows: false,
                vertical_arrows: true,
                tab: false,
                escape: false,
            },
        );
    });
    // Alt with an arrow is read first: the plain arrow's pattern matches it
    // too.
    let (move_up, move_down, up, down, rename, duplicate, delete) = ui.input_mut(|input| {
        (
            input.consume_key(Modifiers::ALT, Key::ArrowUp),
            input.consume_key(Modifiers::ALT, Key::ArrowDown),
            input.consume_key(Modifiers::NONE, Key::ArrowUp),
            input.consume_key(Modifiers::NONE, Key::ArrowDown),
            input.consume_key(Modifiers::NONE, Key::F2),
            input.consume_key(Modifiers::COMMAND, Key::D),
            input.consume_key(Modifiers::NONE, Key::Delete),
        )
    });
    let step = if up {
        index.checked_sub(1)
    } else if down {
        Some(index + 1).filter(|next| *next < rows.len())
    } else {
        None
    };
    if let Some(next) = step {
        ui.memory_mut(|memory| memory.request_focus(row_ids[next]));
        if !rows[next].open {
            actions.push(TestsAction::Open(rows[next].id));
        }
    }
    if move_up && index > 0 {
        actions.push(TestsAction::Move(row.id, -1));
        ui.memory_mut(|memory| memory.request_focus(row_ids[index - 1]));
    }
    if move_down && index + 1 < rows.len() {
        actions.push(TestsAction::Move(row.id, 1));
        ui.memory_mut(|memory| memory.request_focus(row_ids[index + 1]));
    }
    if rename {
        actions.push(TestsAction::StartRename(row.id));
    }
    if duplicate {
        actions.push(TestsAction::Duplicate(row.id));
    }
    if delete {
        actions.push(TestsAction::Delete(list.targets(row.id)));
    }
}

/// The row menu's id, which its anchor is kept under while it is open.
const MENU: &str = "workbench.simulate.tests_list.menu";

/// A command row of the menu, with its key beside it.
fn menu_item(ui: &mut Ui, label: &str, key: &str, enabled: bool) -> bool {
    let response = ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(key));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
        if !key.is_empty() {
            node.set_keyboard_shortcut(key);
        }
    });
    let taken = response.clicked();
    if taken {
        ui.close();
    }
    taken
}

/// The row menu, on the tests the press named: the selection when the
/// pressed test is among it, else that test alone.
fn row_menu(
    ctx: &egui::Context,
    rows: &[TestRow],
    list: &TestsListState,
    asked: Option<(egui::Pos2, SimulationPlanId)>,
) -> Option<TestsAction> {
    let id = egui::Id::new(MENU);
    let at = id.with("at");
    if let Some(asked) = asked {
        ctx.data_mut(|data| data.insert_temp(at, (asked.0, list.targets(asked.1))));
    }
    let (position, chosen) =
        ctx.data(|data| data.get_temp::<(egui::Pos2, Vec<SimulationPlanId>)>(at))?;
    if asked.is_none() && !egui::Popup::is_id_open(ctx, id) {
        return None;
    }
    let chosen = chosen
        .into_iter()
        .filter(|chosen| rows.iter().any(|row| row.id == *chosen))
        .collect::<Vec<_>>();
    let one = match chosen.as_slice() {
        [one] => Some(*one),
        _ => None,
    };
    let place = one.and_then(|one| rows.iter().position(|row| row.id == one));
    let mut action = None;
    crate::ui::widgets::menu_popup_at(
        id,
        ctx.clone(),
        egui::PopupAnchor::Position(position),
        egui::LayerId::new(egui::Order::Foreground, id),
    )
    .layout(egui::Layout::top_down_justified(egui::Align::Min))
    .open_memory(asked.is_some().then_some(egui::SetOpenCommand::Bool(true)))
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        if menu_item(ui, "New test", "", true) {
            action = Some(TestsAction::New);
        }
        if menu_item(ui, "Duplicate", "Ctrl+D", one.is_some()) {
            action = one.map(TestsAction::Duplicate);
        }
        if menu_item(ui, "Rename", "F2", one.is_some()) {
            action = one.map(TestsAction::StartRename);
        }
        if menu_item(ui, "Delete", "Del", !chosen.is_empty()) {
            action = Some(TestsAction::Delete(chosen.clone()));
        }
        ui.separator();
        if menu_item(
            ui,
            "Move up",
            "Alt+Up",
            place.is_some_and(|place| place > 0),
        ) {
            action = one.map(|one| TestsAction::Move(one, -1));
        }
        let last = rows.len().saturating_sub(1);
        if menu_item(
            ui,
            "Move down",
            "Alt+Down",
            place.is_some_and(|place| place < last),
        ) {
            action = one.map(|one| TestsAction::Move(one, 1));
        }
        ui.separator();
        if menu_item(ui, "Compare with…", "", one.is_some() && rows.len() > 1) {
            action = one.map(TestsAction::Compare);
        }
        if menu_item(ui, "Export setup…", "", one.is_some()) {
            action = one.map(TestsAction::Export);
        }
        if menu_item(ui, "Import setup…", "", true) {
            action = Some(TestsAction::Import);
        }
    });
    action
}

/// Carry out what the reader asked of the tests list, in order, and take
/// a setup file the browser's chooser read since the last frame.
pub(crate) fn apply_tests_actions(
    ctx: &egui::Context,
    cx: &mut Cx<'_, SimulateFeature>,
    actions: Vec<TestsAction>,
) {
    super::tests_exchange::poll(ctx, cx);
    for action in actions {
        apply(ctx, cx, action);
    }
}

fn apply(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>, action: TestsAction) {
    match action {
        TestsAction::Open(id) => open_test(cx, id),
        TestsAction::SetEnabled(ids, enabled) => {
            if let Err(error) = cx.model.set_tests_enabled(&ids, enabled) {
                record_plan_refusal(cx, error);
            }
        }
        TestsAction::New => {
            if crate::workbench::surfaces::simulate::drafts::commit_open_drafts(cx).is_err() {
                return;
            }
            let name = cx.model.sim_setup.unused_plan_name(NEW_TEST_NAME);
            match cx.model.add_test(&name) {
                Ok(id) => {
                    opened(cx);
                    // A new test is named at once, in its row.
                    cx.state.tests_list.rename = Some(TestRename {
                        id,
                        text: name,
                        focus: true,
                    });
                }
                Err(error) => record_plan_refusal(cx, error),
            }
        }
        TestsAction::Duplicate(id) => {
            if crate::workbench::surfaces::simulate::drafts::commit_open_drafts(cx).is_err() {
                return;
            }
            let source = cx
                .model
                .sim_setup
                .plan_name(id)
                .map_or_else(String::new, ToString::to_string);
            let name = cx
                .model
                .sim_setup
                .unused_plan_name(&format!("{} copy", copied_from(&source)));
            match cx.model.duplicate_test(id, &name) {
                Ok(_) => opened(cx),
                Err(error) => record_plan_refusal(cx, error),
            }
        }
        TestsAction::StartRename(id) => {
            let text = cx
                .model
                .sim_setup
                .plan_name(id)
                .map_or_else(String::new, ToString::to_string);
            cx.state.tests_list.rename = Some(TestRename {
                id,
                text,
                focus: true,
            });
        }
        TestsAction::CommitName(id, text) => {
            let text = text.trim();
            let unchanged = cx
                .model
                .sim_setup
                .plan_name(id)
                .is_some_and(|name| name.as_str() == text);
            if unchanged {
                return;
            }
            let open = cx
                .model
                .sim_setup
                .stable_analysis_plan()
                .ok()
                .map(|plan| plan.id());
            match cx.model.rename_test(id, text) {
                Ok(()) if open == Some(id) => invalidate_preflight(cx),
                Ok(()) => {}
                Err(error) => record_plan_refusal(cx, error),
            }
        }
        TestsAction::Delete(ids) => delete(cx, &ids),
        TestsAction::Move(id, step) => {
            let order = cx.model.sim_setup.plan_order();
            let Some(from) = order.iter().position(|other| *other == id) else {
                return;
            };
            let Some(to) = from.checked_add_signed(step).filter(|to| *to < order.len()) else {
                return;
            };
            if let Err(error) = cx.model.move_test(id, to) {
                record_plan_refusal(cx, error);
            }
        }
        TestsAction::Compare(id) => super::tests_compare::open_compare(cx, id),
        TestsAction::Export(id) => super::tests_exchange::export_to_file(cx, id),
        TestsAction::Import => {
            if crate::workbench::surfaces::simulate::drafts::commit_open_drafts(cx).is_ok() {
                super::tests_exchange::import_from_file(ctx, cx);
            }
        }
    }
}

/// The name a copy of the test named `name` is named after: a copy's copy
/// is numbered among the copies of the first, not called a copy of a copy.
fn copied_from(name: &str) -> &str {
    let stem = name
        .rsplit_once(' ')
        .filter(|(_, number)| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
        .map_or(name, |(stem, _)| stem);
    stem.strip_suffix(" copy").unwrap_or(name)
}

/// Delete `ids` as one step; the status bar says where their runs are when
/// they have any.
fn delete(cx: &mut Cx<'_, SimulateFeature>, ids: &[SimulationPlanId]) {
    if crate::workbench::surfaces::simulate::drafts::commit_open_drafts(cx).is_err() {
        return;
    }
    let open = cx
        .model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| plan.id());
    let runs = ids
        .iter()
        .map(|id| test_runs(cx.model, *id).count())
        .sum::<usize>();
    let named = match ids {
        [id] => cx.model.sim_setup.plan_name(*id).map(ToString::to_string),
        _ => None,
    };
    if let Err(error) = cx.model.delete_tests(ids) {
        record_plan_refusal(cx, error);
        return;
    }
    if open.is_some_and(|open| ids.contains(&open)) {
        opened(cx);
    }
    if runs > 0 {
        let whose = named.map_or_else(
            || "The deleted tests'".to_owned(),
            |name| format!("{name}'s"),
        );
        let kept = if runs == 1 {
            format!("{whose} run stays in Results.")
        } else {
            format!("{whose} {runs} runs stay in Results.")
        };
        cx.model.record_plan_receipt(kept.clone());
        cx.wb.prompt(kept);
    }
}

/// Open `id` in place of the open test, as a click on its row does. The
/// open field commits before the test it belongs to goes. A test that opens
/// says nothing; one that cannot says why.
pub(crate) fn open_test(cx: &mut Cx<'_, SimulateFeature>, id: SimulationPlanId) {
    if crate::workbench::surfaces::simulate::drafts::commit_open_drafts(cx).is_err() {
        return;
    }
    match cx.model.open_test(id) {
        Ok(true) => opened(cx),
        Ok(false) => {}
        Err(error) => record_plan_refusal(cx, error),
    }
}

/// Another test opened: its editor opens on its first analysis, and what
/// the last check found no longer stands.
pub(super) fn opened(cx: &mut Cx<'_, SimulateFeature>) {
    cx.state.active_analysis_instance = cx
        .model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .and_then(|plan| plan.instances().first().map(|instance| instance.id()));
    invalidate_preflight(cx);
}
