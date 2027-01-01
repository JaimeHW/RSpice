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
    ChipState, DrawnPoint, RunChipRequest, clear_temperature_refusal, deck_chip,
    refuse_temperature, run_config_selector,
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
        // A greyed run control pressed says why in a notice.
        Some(RunPress::Refused(reason)) => cx.wb.prompt_warning(sentence(&reason)),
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
    let drawn = (cx.wb.workspace == Workspace::Design)
        .then(|| DrawnPoint::of(cx.model))
        .flatten();
    if names_target
        && let Some(request) = run_config_selector(
            ui,
            cx.model,
            cx.wb.number_locale,
            (&chip_state(cx), drawn.as_ref()),
            cx.foreign_availability(SimulateCommand::AddAnalysis.key()),
            layout.run_control_height,
        )
    {
        apply_run_chip_request(cx, ui.ctx(), request);
    }
}

/// Do what the reader asked of the run chip, each through the path the
/// Simulate pages take: choose the run mode as the palette does, open a
/// mode's Setup page, make a new test or open one as the tests list does,
/// open the setup, or set the reference PVT.
fn apply_run_chip_request(
    cx: &mut Cx<'_, SimulateFeature>,
    ctx: &egui::Context,
    request: RunChipRequest,
) {
    match request {
        RunChipRequest::Mode(mode) => cx.execute(SimulateCommand::RunMode(mode).key()),
        RunChipRequest::SetUp(mode) => {
            cx.execute(SimulateCommand::Page(SimulationPage::of_run_mode(mode)).key());
        }
        RunChipRequest::Fix(mode) => {
            let page = crate::workbench::surfaces::simulate::page_runset::fix_page(cx, mode);
            cx.execute(SimulateCommand::Page(page).key());
        }
        RunChipRequest::NewTest => cx.execute(SimulateCommand::NewTest.key()),
        // In Design the setup opens beside the drawing; elsewhere on
        // Simulate's Setup, at the page last open there.
        RunChipRequest::EditSetup if cx.wb.workspace == Workspace::Design => {
            setup_panel::open(cx);
        }
        RunChipRequest::EditSetup => {
            cx.execute(SimulateCommand::Page(cx.state.simulation_page).key());
        }
        RunChipRequest::DrawingPoint(analysis) => {
            cx.model.simulation.select_point_of(analysis);
        }
        RunChipRequest::ActivatePlan(id) => {
            crate::workbench::surfaces::simulate::tests_list::open_test(cx, id);
        }
        // A refused temperature stays in its field, with why under it.
        RunChipRequest::Reference(celsius) => match commit_reference_pvt(cx, celsius) {
            Ok(changed) => {
                clear_temperature_refusal(ctx);
                if changed {
                    let label = reference_pvt_label(cx.model);
                    cx.wb.prompt(format!("Nominal point changed to {label}."));
                }
            }
            Err(error) => {
                cx.wb
                    .prompt_warning(format!("Nominal point was not changed: {error}"));
                refuse_temperature(ctx, celsius, error);
            }
        },
        RunChipRequest::Repair(remediation) => cx.model.diagnostics.request_route(
            rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRoute::Repair(
                remediation,
            ),
        ),
        RunChipRequest::Unreadable(why) => cx
            .wb
            .prompt_warning(format!("Nominal point was not changed: {why}")),
        RunChipRequest::Refused(why) => cx.wb.prompt_warning(sentence(&why)),
    }
}

/// What the run controls and the menu show, as the context stands: Run and
/// Stop, the dispatcher's answers for them and the menu's other entries, and
/// why each is unavailable.
fn run_control_parts<'a>(cx: &'a Cx<'_, SimulateFeature>, ui: &egui::Ui) -> RunControls<'a> {
    // A check preparing its run or building its decks, a deck's run being
    // prepared, and a plan's run waiting for memory are stopped the way a
    // run is: Stop stands beside Run until they finish.
    let checking =
        cx.runs.preflight.checking.is_some() || cx.runs.preflight.checking_tests.is_some();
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
    let (unreadable, deck) = run_deck(cx.wb.workspace, cx.peers.code(), cx.model, cx.wb.messages());
    // The menu names what Run and Check run: "Run front_end.sp" for a deck,
    // which is not the open test, and "Run ota_ac" for the open test.
    if let Some(deck) = deck.as_deref()
        && primary.key == SimulateCommand::Run.key()
    {
        primary.label = format!("{} {deck}", primary.label);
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
    // A deck Run runs is refused for what the deck says, such as being
    // empty, not for what keeps the open test from running.
    primary.refusal = (!primary.enabled).then(|| match unreadable {
        Some(deck) if !execution_active => missing_deck_reason(cx, deck),
        _ => unavailable_reason(cx, primary.key, execution_active || deck.is_some()),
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
/// first clause of two words or more, "PAC failed" of
/// "PAC failed: it could not run the PSS it needs: …".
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
    let (failed, tasks) = run.failed_tasks();
    if run.success {
        return ChipState::Finished {
            run: run.id,
            name: run.own_name(),
            tasks,
            seconds: run.elapsed_time,
            known_after: known_after(model, run),
            unmet: run.unmet_specifications(),
        };
    }
    if run.lifecycle == crate::state::SimulationRunLifecycle::Aborted {
        return ChipState::Stopped {
            run: run.id,
            name: run.own_name(),
            finished: tasks - failed,
            tasks,
        };
    }
    ChipState::Failed {
        run: run.id,
        name: run.own_name(),
        failed,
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

/// The deck Run runs as the context stands, by its file's name (with the
/// folder that tells it apart from another deck of its name), and the
/// project's entry for it while that file cannot be read; no name while Run
/// runs the plan. On the Netlist workspace that is the deck tab Run runs;
/// elsewhere, the project's deck while the deck is the project's
/// simulation. A deck whose file is missing is named too, and Run waits
/// until it is found.
pub fn run_deck<'m>(
    workspace: Workspace,
    code: &dyn CodePort,
    model: &'m Model,
    messages: crate::workbench::localization::MessageCatalog,
) -> (Option<&'m crate::state::ProjectDeck>, Option<String>) {
    // Two decks of one name are told apart by their folders, as the
    // Netlists list and the tabs tell them apart.
    let named = |id: Option<crate::state::DeckId>, name: String| match id
        .and_then(|id| code.deck_folder_hint(model, id))
    {
        Some(folder) => messages.format(
            crate::workbench::localization::MessageId::NetlistTabNameInFolder,
            &[("name", &name), ("folder", &folder)],
        ),
        None => name,
    };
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
        (
            unreadable,
            deck.map(|name| named(code.netlist_run_deck(), name)),
        )
    } else {
        let run_deck = code.project_run_deck(model);
        let deck = run_deck.and_then(|deck| project_deck(deck.id));
        let unreadable = deck.filter(|_| run_deck.is_some_and(|deck| deck.missing));
        (
            unreadable,
            deck.map(|deck| named(Some(deck.id), deck.name())),
        )
    }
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

/// Why Run or Stop, `command`, is unavailable: while a run is active, or
/// while a deck is what Run runs (`dispatcher_first`), the dispatcher's
/// reason; otherwise why the active plan cannot run, or else the
/// dispatcher's reason, such as a run mode that will not run.
fn unavailable_reason(
    cx: &Cx<'_, SimulateFeature>,
    command: CommandKey,
    dispatcher_first: bool,
) -> String {
    let dispatcher = || match cx.foreign_availability(command) {
        CommandAvailability::Disabled(reason) => Some(reason.to_owned()),
        CommandAvailability::Available | CommandAvailability::Hidden => None,
    };
    let reason = if dispatcher_first {
        dispatcher()
    } else {
        run_preflight::simulation_run_block_reason(cx.model, cx.runs.slot_facts())
            .or_else(dispatcher)
    };
    reason.unwrap_or_else(|| "Command unavailable".to_owned())
}

/// Make `temperature_celsius` the nominal point's temperature, as a change
/// to the active plan's configuration with its receipt. Returns whether it
/// changed anything; why the plan refused it is the error.
pub fn commit_reference_pvt(
    cx: &mut Cx<'_, SimulateFeature>,
    temperature_celsius: f64,
) -> Result<bool, String> {
    let current = cx.model.sim_setup.reference_pvt;
    if (current.temperature_celsius - temperature_celsius).abs() < f64::EPSILON {
        return Ok(false);
    }
    let step = cx.model.setup_snapshot(
        crate::workbench::app_state::design_history::SetupParts::REFERENCE_PVT
            .and(crate::workbench::app_state::design_history::SetupParts::OPTIONS),
    );
    let mut setup = cx.model.sim_setup.clone();
    setup.set_reference_pvt(temperature_celsius)?;
    let receipt = setup
        .commit_active_plan_configuration_change(format!(
            "Nominal temperature changed to {temperature_celsius} degrees Celsius."
        ))
        .map_err(|error| error.to_string())?;
    cx.model.sim_setup = setup;
    cx.model.record_setup_change("reference PVT", step);
    invalidate_preflight(cx);
    cx.model.record_plan_receipt(receipt.status_line());
    Ok(true)
}
