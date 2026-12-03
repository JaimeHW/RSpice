//! The run controls at the toolbar's trailing edge, drawn in the simulate
//! feature's context: Run with its menu, Stop beside it while there is
//! something to stop, and the run chip that says what Run runs or how the
//! run in hand stands, and picks the run mode, the test, its analyses and
//! the reference PVT.
//!
//! The chrome draws from the parts read here and hands back what the reader
//! pressed. A pressed command is raised, and the shell answers it once the
//! trailing group has drawn; what the reader picked in the run chip is
//! committed here, through the paths the Simulate pages commit it by.

use crate::state::SimulationPage;
use crate::state::command_catalog::CommandKey;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::run_preflight;
use crate::workbench::chrome::toolbar::reference_pvt_label;
use crate::workbench::chrome::toolbar::run_config_chip::{
    ChipState, RunChipRequest, deck_chip, run_config_selector,
};
use crate::workbench::chrome::toolbar::simulate::{RunControls, RunEntry, RunPress, run_controls};
use crate::workbench::docks::setup_panel;
use crate::workbench::framework::command_registry::{CommandAvailability, ids};
use crate::workbench::framework::feature::{CodePort, Cx};
use crate::workbench::layout::LayoutSpec;
use crate::workbench::state::Workspace;

use super::commands::SimulateCommand;
use super::{SimulateFeature, invalidate_preflight};

/// Draw the trailing group: the run controls, then the run chip where
/// `layout` has room for it. Where Run runs a deck, the deck's
/// chip stands in the plan chip's place, and pressing it brings the deck's
/// tab to the front of the Netlist workspace.
pub fn show_trailing(cx: &mut Cx<'_, SimulateFeature>, ui: &mut egui::Ui, layout: LayoutSpec) {
    let names_target = layout.show_run_config_selector;
    let mut controls = run_control_parts(cx, ui);
    let pressed = run_controls(ui, &controls, layout);
    let deck = controls.deck.take();
    match pressed {
        Some(RunPress::Command(key)) => cx.execute(key),
        // A greyed run control pressed says why in the status bar.
        Some(RunPress::Refused(reason)) => cx.wb.prompt(sentence(&reason)),
        Some(RunPress::RunSetup(run)) => {
            crate::workbench::surfaces::simulate::run_setup_view::open(cx, run);
        }
        None => {}
    }
    if let Some(deck) = deck {
        if names_target
            && deck_chip(
                ui,
                &deck,
                cx.foreign_availability(ids::SHOW_RUN_DECK),
                layout.run_control_height,
            )
        {
            cx.execute(ids::SHOW_RUN_DECK);
        }
        return;
    }
    if names_target
        && let Some(request) = run_config_selector(
            ui,
            cx.model,
            &chip_state(cx),
            cx.foreign_availability(SimulateCommand::AddAnalysis.key()),
            layout.run_control_height,
        )
    {
        apply_run_chip_request(cx, request);
    }
}

/// Do what the reader asked of the run chip, each through the path the
/// Simulate pages take: choose the run mode as the palette does, open a
/// mode's Setup page, open the analysis catalogue, open a test as the
/// tests list does, include an analysis or leave it
/// out as the Analyses page does, open an analysis there, or set the
/// reference PVT.
fn apply_run_chip_request(cx: &mut Cx<'_, SimulateFeature>, request: RunChipRequest) {
    match request {
        RunChipRequest::Mode(mode) => cx.execute(SimulateCommand::RunMode(mode).key()),
        RunChipRequest::SetUp(mode) => {
            cx.execute(SimulateCommand::Page(SimulationPage::of_run_mode(mode)).key());
        }
        RunChipRequest::Fix(mode) => {
            let page = crate::workbench::surfaces::simulate::page_runset::fix_page(cx, mode);
            cx.execute(SimulateCommand::Page(page).key());
        }
        RunChipRequest::AddAnalysis => cx.execute(SimulateCommand::AddAnalysis.key()),
        // In Design the setup opens beside the drawing; elsewhere on
        // Simulate's Setup, at the page last open there.
        RunChipRequest::EditSetup if cx.wb.workspace == Workspace::Design => {
            setup_panel::open(cx, None);
        }
        RunChipRequest::EditSetup => {
            cx.execute(SimulateCommand::Page(cx.state.simulation_page).key());
        }
        RunChipRequest::ActivatePlan(id) => {
            crate::workbench::surfaces::simulate::tests_list::open_test(cx, id);
        }
        RunChipRequest::Include(id, included) => {
            crate::workbench::surfaces::simulate::lifecycle::apply_analysis_action(
                cx,
                id,
                crate::workbench::surfaces::simulate::AnalysisAction::SetEnabled(included),
            );
        }
        // In Design the analysis opens beside the drawing, so a changed
        // field runs without leaving it.
        RunChipRequest::Open(id) if cx.wb.workspace == Workspace::Design => {
            setup_panel::open(cx, Some(id));
        }
        RunChipRequest::Open(id) => {
            SimulateFeature::select_analysis_instance(cx, Some(id));
            cx.execute(ids::SIMULATION_ANALYSES);
        }
        RunChipRequest::Reference(process, celsius) => {
            match commit_reference_pvt(cx, process, celsius) {
                Ok(true) => {
                    let label = reference_pvt_label(cx.model);
                    cx.wb.prompt(format!("Nominal point changed to {label}."));
                }
                Ok(false) => {}
                Err(error) => cx
                    .wb
                    .prompt(format!("Nominal point was not changed: {error}")),
            }
        }
        RunChipRequest::Repair(remediation) => cx.model.diagnostics.request_route(
            rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRoute::Repair(
                remediation,
            ),
        ),
        RunChipRequest::Unreadable(why) => cx
            .wb
            .prompt(format!("Nominal point was not changed: {why}")),
        RunChipRequest::Refused(why) => cx.wb.prompt(sentence(&why)),
    }
}

/// What the run controls and the menu show, as the context stands: Run and
/// Stop, the dispatcher's answers for them and the menu's other entries, and
/// why each is unavailable.
fn run_control_parts<'a>(cx: &'a Cx<'_, SimulateFeature>, ui: &egui::Ui) -> RunControls<'a> {
    // A check preparing its run or building its decks, a deck's run being
    // prepared, and a plan's run waiting for memory are stopped the way a
    // run is: Stop stands beside Run until they finish.
    let checking = cx.runs.preflight.checking.is_some();
    let preparing_deck = cx.runs.preparing_deck.is_some();
    let held_for_memory = cx.runs.preflight.held_for_memory.is_some();
    let held_for_disk = cx.runs.preflight.held_for_disk.is_some();
    let execution_active = cx.model.simulation.execution.has_active_execution()
        || checking
        || preparing_deck
        || held_for_memory
        || held_for_disk;
    let primary = SimulateCommand::Run.key();
    let entry = |key: CommandKey| {
        let availability = cx.foreign_availability(key);
        RunEntry {
            key,
            label: cx.commands.label(key).to_owned(),
            enabled: availability.is_available(),
            refusal: match availability {
                CommandAvailability::Disabled(reason) => Some(reason.to_owned()),
                CommandAvailability::Available | CommandAvailability::Hidden => None,
            },
            shortcut: cx.model.preferences.shortcuts().resolved_label(
                cx.commands,
                key,
                crate::workbench::app_state::runtime_command_platform(ui.ctx()),
                ui.ctx().os(),
            ),
        }
    };
    let mut primary = entry(primary);
    let mut check = entry(SimulateCommand::Check.key());
    let (unreadable, deck) = run_deck(cx.wb.workspace, cx.peers.code(), cx.model);
    // The menu names what Run and Check run: "Run deck" for a deck, which is
    // not the open test, and "Run ota_ac" for the open test.
    if deck.is_some() && primary.key == SimulateCommand::Run.key() {
        primary.label = RUN_DECK.to_owned();
    }
    if deck.is_none() {
        let test = cx.model.sim_setup.active_plan_name();
        primary.label = format!("{} {}", primary.label, test.as_str());
        check.label = format!("{} {}", check.label, test.as_str());
    }
    // "Run enabled tests (3)": how many it runs.
    let mut enabled_tests = entry(SimulateCommand::RunEnabledTests.key());
    enabled_tests.label = format!(
        "{} ({})",
        enabled_tests.label,
        super::enabled_tests::enabled_tests(cx.model).len()
    );
    primary.refusal = (!primary.enabled).then(|| match unreadable {
        Some(deck) if !execution_active => missing_deck_reason(cx, deck),
        _ => unavailable_reason(cx, primary.key, execution_active),
    });
    RunControls {
        model: cx.model,
        checking,
        preparing_deck,
        held_for_memory,
        held_for_disk,
        primary,
        enabled_tests,
        stop: entry(SimulateCommand::Stop.key()),
        check,
        options: entry(SimulateCommand::Page(SimulationPage::Solver).key()),
        deck,
        last_run: last_run(cx.model),
    }
}

/// The open test's newest kept run that kept its setup, by its name.
fn last_run(model: &Model) -> Option<(crate::product::RunId, String)> {
    let open = model.sim_setup.stable_analysis_plan().ok()?.id();
    model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.setup.as_ref().is_some_and(|setup| setup.test == open))
        .map(|run| (run.run_id, run.name().to_owned()))
}

/// An engine error's lead, before the detail its later clauses give: the
/// first clause of two words or more, "Periodic steady state failed" of
/// "Periodic steady state failed: Invalid configuration: …".
fn error_lead(message: &str) -> &str {
    let message = message.trim();
    message
        .match_indices(": ")
        .map(|(at, _)| &message[..at])
        .find(|lead| lead.contains(' '))
        .unwrap_or(message)
}

/// Why a run control cannot act, written as a clause, as the status bar's
/// sentence.
fn sentence(clause: &str) -> String {
    let clause = clause.trim().trim_end_matches('.');
    let mut chars = clause.chars();
    chars.next().map_or_else(String::new, |first| {
        format!("{}{}.", first.to_uppercase(), chars.as_str())
    })
}

/// What the run chip says: a check or a run going, the check's first
/// finding, how the test's last run ended while the test and the project
/// stand as it left them, or else what Run runs.
fn chip_state<'a>(cx: &'a Cx<'_, SimulateFeature>) -> ChipState<'a> {
    let model = &*cx.model;
    if cx.runs.preflight.checking.is_some() {
        return ChipState::Checking;
    }
    if model.simulation.execution.has_active_execution() {
        return ChipState::Running(model.simulation.execution.task_progress.as_ref());
    }
    if let Some(issue) = cx
        .runs
        .preflight
        .report
        .as_ref()
        .and_then(|report| report.blockers.first())
    {
        return ChipState::Finding(issue);
    }
    let Some(ended) = model.simulation.execution.ended else {
        return ChipState::Idle;
    };
    let standing = ended.test.is_some()
        && ended.test == model.active_plan_revision()
        && ended.project == model.workspace.content.project.revision().get();
    let Some(run) = model
        .simulation
        .retained
        .run_by_sequence(ended.run)
        .filter(|_| standing)
    else {
        return ChipState::Idle;
    };
    let tasks = run
        .prepared_receipt()
        .map_or(0, |receipt| receipt.tasks().len())
        .max(run.analyses.len())
        .max(1);
    if run.success {
        return ChipState::Finished {
            run: run.id,
            name: run.own_name(),
            tasks,
            seconds: run.elapsed_time,
            known_after: known_after(model, run),
        };
    }
    let solved = run
        .analyses
        .iter()
        .filter(|analysis| analysis.error_message.is_none())
        .count();
    ChipState::Failed {
        run: run.id,
        name: run.own_name(),
        failed: tasks.saturating_sub(solved).max(1),
        tasks,
        why: run
            .log
            .lines()
            .iter()
            .find(|line| line.severity == crate::diagnostics::LogSeverity::Error)
            .map(|line| error_lead(&line.message).to_owned()),
    }
}

/// The trials a Monte Carlo run ran of those its setup asks for, where it
/// stopped once its yield was known.
fn known_after(model: &Model, run: &crate::state::SimulationRun) -> Option<(usize, u32)> {
    use rspice_simulation_contract::run_set::RunMode;
    let setup = &model.sim_setup.run_set;
    if setup.mode != RunMode::MonteCarlo || !setup.monte_carlo.stop_when_known {
        return None;
    }
    let ran = run
        .analyses
        .iter()
        .filter_map(|analysis| Some(analysis.provenance()?.pvt_point()?.trial()?.number))
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let trials = setup.monte_carlo.trials;
    (ran > 0 && ran < trials as usize).then_some((ran, trials))
}

/// What Run reads as wherever it runs a deck: the run menu's entry, the run
/// history's primary and every list of the commands.
pub const RUN_DECK: &str = "Run deck";

/// The deck Run runs as the context stands, by its file's name, and the
/// project's entry for it while that file cannot be read; no name while Run
/// runs the plan. On the Netlist workspace that is the deck tab Run runs;
/// elsewhere, the project's deck while the deck is the project's
/// simulation. A deck whose file is missing is named too, and Run waits
/// until it is found.
pub fn run_deck<'m>(
    workspace: Workspace,
    code: &dyn CodePort,
    model: &'m Model,
) -> (Option<&'m crate::state::ProjectDeck>, Option<String>) {
    let project_deck = |id| {
        model
            .workspace
            .content
            .decks
            .iter()
            .find(|deck| deck.id == id)
    };
    if workspace == Workspace::Netlist {
        let unreadable = code.unreadable_run_deck().and_then(project_deck);
        let deck = code
            .manual_deck()
            .map(|deck| deck.name.to_owned())
            .or_else(|| unreadable.map(crate::state::ProjectDeck::name));
        (unreadable, deck)
    } else {
        let run_deck = code.project_run_deck(model);
        let named = run_deck.and_then(|deck| project_deck(deck.id));
        let unreadable = named.filter(|_| run_deck.is_some_and(|deck| deck.missing));
        (unreadable, named.map(crate::state::ProjectDeck::name))
    }
}

/// Whether Run runs a deck as the context stands, rather than the plan.
pub fn runs_deck(workspace: Workspace, code: &dyn CodePort, model: &Model) -> bool {
    run_deck(workspace, code, model).1.is_some()
}

/// Why Run cannot run `deck`: its file is not where the project says.
fn missing_deck_reason(cx: &Cx<'_, SimulateFeature>, deck: &crate::state::ProjectDeck) -> String {
    let path = deck
        .file_path(cx.model.workspace.content.project.data_root())
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    cx.wb.messages().format(
        crate::workbench::localization::MessageId::NetlistDeckMissing,
        &[("name", &deck.name()), ("path", &path)],
    )
}

/// Why Run or Stop, `command`, is unavailable: while a run is active, the
/// dispatcher's reason; otherwise why the active plan cannot run.
fn unavailable_reason(
    cx: &Cx<'_, SimulateFeature>,
    command: CommandKey,
    execution_active: bool,
) -> String {
    let reason = if execution_active {
        match cx.foreign_availability(command) {
            CommandAvailability::Disabled(reason) => Some(reason.to_owned()),
            CommandAvailability::Available | CommandAvailability::Hidden => None,
        }
    } else {
        run_preflight::simulation_run_block_reason(
            cx.model,
            cx.runs.slot_facts(cx.peers.design().review_markers()),
        )
    };
    reason.unwrap_or_else(|| "Command unavailable".to_owned())
}

/// Make (`process`, `temperature_celsius`) the reference PVT, as a change to
/// the active plan's configuration with its receipt. Returns whether it
/// changed anything; why the plan refused it is the error.
pub fn commit_reference_pvt(
    cx: &mut Cx<'_, SimulateFeature>,
    process: crate::product::ProcessCorner,
    temperature_celsius: f64,
) -> Result<bool, String> {
    let current = cx.model.sim_setup.reference_pvt;
    if current.process == process
        && (current.temperature_celsius - temperature_celsius).abs() < f64::EPSILON
    {
        return Ok(false);
    }
    let step = cx.model.setup_snapshot(
        crate::workbench::app_state::design_history::SetupParts::REFERENCE_PVT
            .and(crate::workbench::app_state::design_history::SetupParts::OPTIONS),
    );
    let mut setup = cx.model.sim_setup.clone();
    setup.set_reference_pvt(process, temperature_celsius)?;
    let receipt = setup
        .commit_active_plan_configuration_change(format!(
            "Reference PVT changed to {} at {temperature_celsius} degrees Celsius.",
            process.short_name()
        ))
        .map_err(|error| error.to_string())?;
    cx.model.sim_setup = setup;
    cx.model.record_setup_change("reference PVT", step);
    invalidate_preflight(cx);
    cx.model.record_plan_receipt(receipt.status_line());
    Ok(true)
}
