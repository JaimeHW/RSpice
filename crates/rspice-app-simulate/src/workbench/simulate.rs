//! The simulate feature: the Simulate and Verify workspaces, the plans and
//! analyses a run is made from, and the runs themselves.

pub mod chrome;
pub mod commands;
mod docks;
pub mod enabled_tests;
pub mod run_host;
pub(in crate::workbench) mod run_trials;
#[cfg(test)]
pub(crate) mod test_host;
pub mod toolbar;

use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::SimulationPage;
use crate::state::command_catalog::CommandKey;
use crate::workbench::app_state::Model;
use crate::workbench::framework::command_registry::{CommandAvailability, CommandSpec, ids};
use crate::workbench::framework::feature::{
    CommandSet, Cx, Feature, FeatureInspector, FeatureNavigator, FeatureRegistry, NoHandles, Reads,
};
use crate::workbench::slots::SimulateState;
use crate::workbench::state::{WorkbenchSession, Workspace};
use crate::workbench::surfaces::simulate::drafts;
use crate::workbench::surfaces::simulate::tests_list::TestsAction;
use commands::SimulateCommand;
use rspice_app_runs::workbench::app_state::run_preflight::HeldRun;
use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_simulation_contract::run_set::RunMode;

/// The simulate feature.
pub struct SimulateFeature;

impl Feature for SimulateFeature {
    type State = SimulateState;
    type Session = WorkbenchSession;
    type Handles = NoHandles;
    /// The run history's primary runs or stops what the dispatcher would:
    /// on the Netlist workspace the shell runs that page's deck in place
    /// of the active plan. The Analyses route's heading states why the
    /// split stage will not open, in the dispatcher's own words. The
    /// toolbar's run controls and run chip offer Run or Stop, Run enabled
    /// tests, Check, Options and Add analysis as the dispatcher answers them,
    /// its guards included, and the deck chip that stands in for the run chip
    /// where Run runs a deck offers Show deck.
    const FOREIGN_AVAILABILITY: &'static [CommandKey] = &[
        SimulateCommand::Run.key(),
        SimulateCommand::Stop.key(),
        ids::SHOW_PLOT,
        SimulateCommand::RunEnabledTests.key(),
        SimulateCommand::Check.key(),
        SimulateCommand::Page(SimulationPage::Solver).key(),
        SimulateCommand::AddAnalysis.key(),
        ids::SHOW_RUN_DECK,
    ];

    fn register(registry: &mut FeatureRegistry<Self>) {
        registry.commands::<SimulateCommand>();
        registry.toolbars(toolbar::TOOLBARS);
        registry.navigator(FeatureNavigator {
            show: docks::show_navigator,
        });
        registry.inspector(FeatureInspector {
            show: docks::show_inspector,
            // Nothing the section draws holds an edit for the shell to commit.
            commit_pending_edit: |_, _| {},
        });
    }
}

impl SimulateFeature {
    /// Draw the review of a staged plan removal that orphans something,
    /// while one is staged.
    pub fn render_plan_removal_review(cx: &mut Cx<'_, Self>, ctx: &egui::Context) {
        cx.state.plan_removal_review.process(ctx);
    }

    /// Draw the statement of a plan removal the plan refused, while one
    /// stands.
    pub fn render_plan_removal_refusal(cx: &mut Cx<'_, Self>, ctx: &egui::Context) {
        cx.state.plan_removal_refusal.process(ctx);
    }
}

/// Why Run waits while the run it started is held on the memory question:
/// the band above the plan asks, and only its answer moves the run on.
const HELD_FOR_MEMORY: &str =
    "Run is waiting for your answer to the memory warning: choose Run anyway or Stop";

/// Why Run waits while the run it started is held on the disk question.
const HELD_FOR_DISK: &str =
    "Run is waiting for your answer to the disk space warning: choose Run anyway or Stop";

/// Why Run waits while the run it started has not started yet.
const STILL_STARTING: &str = "the last Run is still starting";

/// Why Run enabled tests waits while the tests of its last press have not
/// started.
const TESTS_STILL_CHECKED: &str = "the enabled tests are still being checked";

/// Why Run refuses an optimization while any run goes: an optimization does
/// not wait behind another run, as the other modes do.
const RUN_IN_PROGRESS: &str = "A run is already in progress. Wait for it to finish, or cancel it.";

/// Why Run cannot start the active test now, known before the press.
enum RunHeld {
    /// The run Run started waits: on the memory or disk question, or to
    /// start. What it waits on stands beside Run.
    Waiting(&'static str),
    /// An optimization is asked for while a run goes.
    InProgress,
    /// The run mode will not run, in the words the run chip says it in.
    Refused(String),
}

impl RunHeld {
    /// Why Run cannot start the active test now: held on the memory or disk
    /// question, still starting, an optimization asked for while a run goes,
    /// or a run mode that will not run. A Run pressed while a run goes
    /// otherwise waits behind it.
    fn of(model: &Model, runs: &RunsState) -> Option<Self> {
        if runs.preflight.held_for_memory.is_some() {
            Some(Self::Waiting(HELD_FOR_MEMORY))
        } else if runs.preflight.held_for_disk.is_some() {
            Some(Self::Waiting(HELD_FOR_DISK))
        } else if model.simulation.execution.trigger_simulation || runs.preparing_deck.is_some() {
            Some(Self::Waiting(STILL_STARTING))
        } else if model.sim_setup.run_set.mode == RunMode::Optimization
            && model.simulation.execution.has_active_execution()
        {
            Some(Self::InProgress)
        } else {
            crate::workbench::surfaces::simulate::page_runset::run_refusal(model).map(Self::Refused)
        }
    }

    /// Run greyed for this reason.
    fn availability(&self) -> CommandAvailability {
        match self {
            Self::Waiting(reason) => CommandAvailability::Disabled(reason),
            Self::InProgress => CommandAvailability::Disabled(RUN_IN_PROGRESS),
            Self::Refused(why) => CommandAvailability::refused(why),
        }
    }
}

/// Drop the enabled tests asked for, none of which has started, and say so.
fn stop_tests_before_they_run(cx: &mut Cx<'_, SimulateFeature>) {
    cx.handles.run_controller.drop_tests_before_they_run();
    let message = "Stopped the enabled tests before they ran.";
    cx.model.record(LogSeverity::Info, LogSource::Run, message);
    cx.wb.prompt(message);
}

impl CommandSet for SimulateCommand {
    type Feature = SimulateFeature;
    const REGISTERED: &'static [Self] = &Self::ALL;

    fn spec(self) -> CommandSpec {
        self.declared_spec()
    }

    /// Run is grey while its run mode will not run, in the run chip's words,
    /// while an optimization would start behind a run, and while the run it
    /// started waits; its key still says why. Stop is enabled while a check
    /// or a run can take it, and names why not otherwise.
    /// Preflight waits for the decks of the last check. The analysis
    /// catalogue edits the plan catalog through the active plan's
    /// stable identity, so a project whose plan never migrated to it has
    /// nothing to select, nothing to add to, and no dialog worth opening.
    /// The run history, the solver settings and the pages always run, but
    /// for a project whose simulation is its deck: it has no plan, so what
    /// opens or edits one says so instead.
    fn availability(self, reads: &Reads<'_, SimulateFeature>) -> CommandAvailability {
        let simulation = &reads.model.simulation;
        let runs_its_deck = reads.model.runs_its_deck();
        let (enabled, reason) = match self {
            Self::AddAnalysis
            | Self::RunEnabledTests
            | Self::Page(_)
            | Self::RunMode(_)
            | Self::NewTest
            | Self::CompareTest
            | Self::ExportSetup
            | Self::ImportSetup
                if runs_its_deck =>
            {
                (false, "this project runs its deck, not a test")
            }
            // As Run: the enabled tests asked for while a run goes wait
            // behind it; only a press not yet started holds the next back.
            Self::RunEnabledTests => {
                if reads.runs.preflight.held_for_memory.is_some() {
                    (false, HELD_FOR_MEMORY)
                } else if reads.runs.preflight.held_for_disk.is_some() {
                    (false, HELD_FOR_DISK)
                } else if simulation.execution.trigger_simulation
                    || reads.runs.preparing_deck.is_some()
                {
                    (false, STILL_STARTING)
                } else if reads.runs.preflight.checking_tests.is_some() {
                    (false, TESTS_STILL_CHECKED)
                } else {
                    (
                        !enabled_tests::enabled_tests(reads.model).is_empty(),
                        "no test is ticked",
                    )
                }
            }
            Self::Run => {
                return RunHeld::of(reads.model, reads.runs)
                    .map_or(CommandAvailability::Available, |held| held.availability());
            }
            Self::Stop => (
                reads.runs.preflight.checking.is_some()
                    || reads.runs.preflight.checking_tests.is_some()
                    || reads.runs.preparing_deck.is_some()
                    || reads.runs.preflight.holds_run()
                    || !reads.runs.waiting.is_empty()
                    || simulation.can_request_abort_active_run(),
                if simulation.cancellation_is_pending() {
                    "simulation cancellation is already in progress"
                } else if simulation.execution.has_active_execution() {
                    "the active simulation execution cannot accept cancellation"
                } else {
                    "no simulation is running"
                },
            ),
            Self::Check => (
                reads.runs.preflight.checking.is_none(),
                "the engine is still building the decks of the last check",
            ),
            Self::AddAnalysis | Self::ExportSetup | Self::RunMode(_) => (
                reads.model.sim_setup.stable_analysis_plan().is_ok(),
                "no test is open",
            ),
            Self::CompareTest => {
                if reads.model.sim_setup.stable_analysis_plan().is_err() {
                    (false, "no test is open")
                } else {
                    (
                        reads.model.sim_setup.plan_order().len() > 1,
                        "the project has no other test to compare it with",
                    )
                }
            }
            Self::NewTest | Self::ImportSetup | Self::Page(_) | Self::Verify(_) => (true, ""),
        };
        if enabled {
            CommandAvailability::Available
        } else {
            CommandAvailability::Disabled(reason)
        }
    }

    fn execute(self, cx: &mut Cx<'_, SimulateFeature>) {
        match self {
            // The open field commits first; text there that does not read
            // starts nothing. Run states its own refusal, so its key reaches
            // it while it is greyed: a run mode that will not run, or an
            // optimization while a run goes, is answered in the greyed Run's
            // words, before anything is prepared. A run held or still
            // starting already shows why beside Run.
            Self::Run => {
                if drafts::commit_every_field(cx).is_err() {
                    return;
                }
                match RunHeld::of(cx.model, cx.runs) {
                    None => cx.runs.preflight.request_run_and_queue(),
                    Some(RunHeld::Waiting(_)) => {}
                    Some(RunHeld::InProgress) => cx.wb.prompt_warning(RUN_IN_PROGRESS),
                    Some(RunHeld::Refused(why)) => {
                        cx.model
                            .record(LogSeverity::Error, LogSource::Run, why.clone());
                        cx.model.simulation.execution.status = "Run blocked".to_owned();
                        cx.wb.prompt_warning(why);
                    }
                }
            }
            // Stop is disabled, and names why, while the run cannot take it.
            Self::Stop => {
                if cx.runs.preflight.checking.is_some() {
                    // The frame loop stops it before it looks for a verdict.
                    cx.runs.preflight.request_check_cancel();
                } else if let Some(deck) = cx.runs.stop_preparing_deck(cx.handles.run_controller) {
                    // Nothing of a run still being prepared has started.
                    let message = deck.stopped();
                    cx.model
                        .record(LogSeverity::Info, LogSource::Run, message.clone());
                    cx.wb.prompt(message);
                } else if cx.runs.preflight.checking_tests.take().is_some() {
                    stop_tests_before_they_run(cx);
                } else if let Some(held) = cx.runs.preflight.take_held_run() {
                    // Nothing of what is held for memory or for disk space
                    // has started.
                    match held {
                        HeldRun::Tests => stop_tests_before_they_run(cx),
                        HeldRun::Plan => {
                            let plan = cx.model.sim_setup.active_plan_name().as_str();
                            let message = format!("Stopped {plan} before it ran.");
                            cx.model
                                .record(LogSeverity::Info, LogSource::Run, message.clone());
                            cx.wb.prompt(message);
                        }
                    }
                } else if cx.runs.waiting.cancel() {
                    let message = "Stopped the deck's run waiting for the Verilog-A compile.";
                    cx.model.record(LogSeverity::Info, LogSource::Run, message);
                    cx.wb.prompt(message);
                } else if cx.model.simulation.can_request_abort_active_run()
                    && let Err(error) = cx.model.simulation.request_abort_active_run()
                {
                    cx.wb.prompt_warning(error);
                }
            }
            Self::RunEnabledTests => {
                if drafts::commit_every_field(cx).is_ok() {
                    enabled_tests::run_enabled_tests(cx);
                }
            }
            Self::Check => {
                if drafts::commit_every_field(cx).is_err() {
                    return;
                }
                let (mut host, controller) = run_host::run_host(cx);
                rspice_app_runs::workbench::preflight::start(&mut host, controller, false);
            }
            Self::AddAnalysis => open_analysis_catalog(cx.model, cx.wb),
            // The tests list carries them out on the Simulate surface, which
            // lends the frame a setup file is chosen in.
            Self::NewTest | Self::CompareTest | Self::ExportSetup | Self::ImportSetup => {
                let open = cx
                    .model
                    .sim_setup
                    .stable_analysis_plan()
                    .ok()
                    .map(|plan| plan.id());
                let action = match self {
                    Self::NewTest => Some(TestsAction::New),
                    Self::CompareTest => open.map(TestsAction::Compare),
                    Self::ExportSetup => open.map(TestsAction::Export),
                    _ => Some(TestsAction::Import),
                };
                if let Some(action) = action {
                    cx.wb.activate(Workspace::Simulate);
                    cx.state.tests_list.ask(action);
                }
            }
            Self::Page(page) => {
                if drafts::commit_open_drafts(cx).is_err() {
                    return;
                }
                // The Options page is the only editor of the test's engine
                // options, and it opens on them as they stand.
                if page == SimulationPage::Solver {
                    open_simulation_options(cx.model);
                }
                cx.wb.activate(Workspace::Simulate);
                cx.state.simulation_page = page;
            }
            Self::Verify(page) => {
                cx.wb.activate(Workspace::Verify);
                cx.state.verification_page = page;
            }
            Self::RunMode(mode) => {
                if drafts::commit_open_drafts(cx).is_ok() {
                    crate::workbench::surfaces::simulate::page_runset::set_run_mode(cx, mode);
                }
            }
        }
    }

    /// The run mode Run uses is the one of the three that is on.
    fn checked(self, reads: &Reads<'_, SimulateFeature>) -> Option<bool> {
        match self {
            Self::RunMode(mode) => Some(reads.model.sim_setup.run_set.mode == mode),
            _ => None,
        }
    }
}

/// Drop what the last preflight check authorised, as any edit to what a
/// run reads does: the check's verdict, and the run it prepared.
pub(in crate::workbench) fn invalidate_preflight(cx: &mut Cx<'_, SimulateFeature>) {
    rspice_app_runs::workbench::preflight::invalidate(
        &mut cx.runs.preflight,
        cx.handles.run_controller,
    );
}

/// [`Model::record_plan_refusal`] in the feature's context, answering the
/// gesture on the status bar when the outcome is new.
///
/// [`Model::record_plan_refusal`]: crate::workbench::app_state::Model::record_plan_refusal
pub fn record_plan_refusal(cx: &mut Cx<'_, SimulateFeature>, message: impl Into<String>) {
    if let Some(prompt) = cx.model.record_plan_refusal(message) {
        cx.wb.prompt_warning(prompt);
    }
}

impl SimulateFeature {
    /// Whether the analysis form changed the plan in the frame it last drew.
    /// A frame that edits the plan drops every check started in it, so a
    /// command that reads the plan waits for the form to draw once more.
    pub fn form_just_committed(state: &mut SimulateState) -> bool {
        std::mem::take(&mut state.form_committed)
    }

    /// Open Verify's Specifications on the run `run_sequence`, with the test
    /// it is of open: Verify judges a run by the open test's limits. Where
    /// the test cannot be opened, what stops it is said and nothing moves.
    pub fn show_run_in_verify(cx: &mut Cx<'_, Self>, run_sequence: u64) {
        let Some(run) = cx.model.simulation.retained.run_by_sequence(run_sequence) else {
            cx.wb
                .prompt_warning(crate::state::RetainedSimulationState::retired_run_message(
                    run_sequence,
                ));
            return;
        };
        let test = run
            .prepared_receipt()
            .and_then(crate::state::PreparedRunReceipt::simulation_plan_id);
        if let Some(test) = test {
            crate::workbench::surfaces::simulate::tests_list::open_test(cx, test);
            let open = cx.model.sim_setup.stable_analysis_plan().ok();
            if open.map(|plan| plan.id()) != Some(test) {
                return;
            }
        }
        let unmet = cx
            .model
            .simulation
            .retained
            .run_by_sequence(run_sequence)
            .and_then(|run| {
                rspice_results::verification::shortfalls(run)
                    .into_iter()
                    .next()
            });
        if let Some(unmet) = unmet {
            cx.state.selected_specification = Some(unmet.measurement);
        }
        let _ = cx.model.simulation.select_run_by_sequence(run_sequence);
        cx.state.verification_page = crate::state::VerificationPage::Specifications;
        cx.wb.activate(Workspace::Verify);
    }

    /// Commit the open Simulate field before a command that reads what it
    /// holds. False when its text does not read: the field keeps the text
    /// and takes the keyboard back, and the status line names it.
    pub fn commit_open_drafts(cx: &mut Cx<'_, Self>) -> bool {
        drafts::commit_open_drafts(cx).is_ok()
    }

    /// [`Self::commit_open_drafts`] before a save: false too while a field
    /// refused earlier still shows what was typed in it.
    pub fn commit_every_field(cx: &mut Cx<'_, Self>) -> bool {
        drafts::commit_every_field(cx).is_ok()
    }

    /// Select analysis instance `instance` on the Analyses page, or none, as
    /// a results command asks.
    pub fn select_analysis_instance(
        cx: &mut Cx<'_, Self>,
        instance: Option<crate::product::AnalysisInstanceId>,
    ) {
        cx.state.active_analysis_instance = instance;
    }

    /// Open the test `test` with the analysis `analysis` selected, or none,
    /// and say `note` once it is open, as Open producing test asks.
    pub fn open_test_at(
        cx: &mut Cx<'_, Self>,
        test: crate::product::SimulationPlanId,
        analysis: Option<crate::product::AnalysisInstanceId>,
        note: String,
    ) {
        crate::workbench::surfaces::simulate::tests_list::open_test(cx, test);
        let open = cx.model.sim_setup.stable_analysis_plan().ok();
        if open.is_some_and(|plan| plan.id() == test) {
            // Selected unconditionally, `None` included: a hop whose analysis
            // is gone must not arrive with another one lit while the status
            // bar says nothing was selected.
            cx.state.active_analysis_instance = analysis;
            cx.wb.prompt(note);
        }
    }

    /// Open Setup of this run on the run `run`, as a run's menu or Run
    /// details asks, or say why it has none.
    pub fn open_run_setup(cx: &mut Cx<'_, Self>, run: crate::product::RunId) {
        crate::workbench::surfaces::simulate::run_setup_view::open(cx, run);
    }

    /// Add `expression` to the open test's outputs as one step of Undo, or
    /// select the output that already reads it, as Results, the calculator
    /// or the dock's measurement form asks. The status bar names the test.
    pub fn add_to_outputs(cx: &mut Cx<'_, Self>, expression: &str) {
        crate::workbench::surfaces::simulate::add_to_outputs(cx, expression);
    }

    /// Sweep `parameter` of the part `part` over what `values` writes, or
    /// stop sweeping it when `values` is `None`, as the canvas's Sweep value
    /// asks: one axis of the run set, named `name` when it is new, as one
    /// step of Undo. Returns whether the run set took it; a refusal is said
    /// on the status line.
    pub fn sweep_part(
        cx: &mut Cx<'_, Self>,
        part: &rspice_vocabulary::hierarchy_path::InstancePath,
        parameter: &str,
        name: &str,
        values: Option<&str>,
    ) -> bool {
        crate::workbench::surfaces::simulate::page_runset::sweep_part(
            cx, part, parameter, name, values,
        )
        .is_ok()
    }
}

/// Arm the analysis catalogue, from wherever the reader asked for it.
///
/// `palette_open` withdraws the application's keyboard. The three routes that
/// arm the catalogue (the navigator's creating action, the empty analysis rail
/// and the Simulate menu) all come here, so every one sets the four fields
/// together and the catalogue never opens filtered by the last search.
fn open_analysis_catalog(model: &mut Model, wb: &mut WorkbenchSession) {
    // On tablet and phone the creating action is hosted by the navigator
    // drawer. Close that transient layer first, so the modal is never
    // obscured by its own invoker.
    wb.close_drawer();
    model.sim_setup.session.palette_open = true;
    model.sim_setup.session.palette_query.clear();
    model.sim_setup.session.palette_active = 0;
    model.sim_setup.session.palette_scroll_to_active = true;
}

/// Prepare the solver options for editing.
///
/// The draft is refreshed from the currently-effective options so the Solver &
/// convergence page opens on what the next run would actually use, never on a
/// stale draft left behind by an abandoned edit.
fn open_simulation_options(model: &mut Model) {
    model.sim_setup.session.options_draft =
        crate::simulation::plan::OptionsDialogState::from_options(&model.sim_setup.options);
}
