//! The status bar's cells: what each one reports, and the order the bar lays
//! them out in.
//!
//! The bar measures and paints; every cell here only says what it shows. A
//! zone's place is taken by the first cell listed for it that applies to the
//! workspace showing and has something to say, so a cell for one workspace is
//! listed before the cell that answers for all the others.

use rspice_app_workbench::workbench::framework::command_registry::ids;
use std::borrow::Cow;

use crate::workbench::chrome::status_bar::shell::platform_label;
use crate::workbench::commands::vocabulary::ShellCommand;
use crate::workbench::features;
use crate::workbench::{AppState, RSpiceApp};
use rspice_app_design::workbench::app::actions::workspace::symbol_in_place::in_place_session;
use rspice_app_design::workbench::chrome::status_bar::design::{
    design_engineering_context, schematic_tool_hint, selection_summary, symbol_tool_hint,
    zoom_factor,
};
use rspice_app_results::workbench::chrome::status_bar::results::{
    format_plot_zoom, results_view_summary,
};
use rspice_app_results::workbench::documents::result_document::{
    SharedXStatus, active_shared_x_status,
};
use rspice_app_results::workbench::results::ResultsFeature;
use rspice_app_runs::simulation::controller::{DeckAction, PreflightStage};
use rspice_app_runs::simulation::status::{
    EngineAvailability, preflight_status, simulation_engine_status,
};
use rspice_app_sheets::workbench::chrome::status_bar::sheets::sheet_position_summary;
use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing_in_pass;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::ui::tokens::Tokens;
use rspice_app_workbench::ui::widgets::Problem;
use rspice_app_workbench::workbench::chrome::status_bar::{
    check_problem, check_summary, current_prompt, engine_status_mark,
};
use rspice_app_workbench::workbench::framework::host::{
    StatusCell, StatusControl, StatusKey, StatusMark, StatusText, StatusZone,
};
use rspice_app_workbench::workbench::localization::MessageId;
use rspice_app_workbench::workbench::text_editor::text_editor_commands::{CaretPlace, caret_place};
use rspice_results::verification::RowStatus;

use crate::workbench::diagnostic_routes::open_specification;

/// What the cells read in common on a frame, worked out before any of them.
pub struct StatusReadings {
    /// The pass the frame is painting, which the checks list is read in.
    pass: u64,
    /// The prompt still showing. One that has gone was dropped as this was
    /// read.
    prompt: Option<String>,
    /// The view the Results instrument shows, while Results is showing.
    results_view: Option<SharedXStatus>,
    /// The engine's state, read once so the engine cell's text and what
    /// pressing it does describe the same engine.
    availability: EngineAvailability,
    /// Where the caret of the Netlist page's editor stood when it was last
    /// drawn, while the page shows a netlist.
    caret: Option<CaretPlace>,
}

pub(super) fn status_readings(
    state: &mut AppState,
    availability: EngineAvailability,
    ctx: &egui::Context,
) -> StatusReadings {
    let t = Tokens::get(ctx);
    // The Results workspace reports the view its instrument shows: the
    // visible X interval in the coordinate segment, and that interval's
    // magnification in the zoom chip beside it.
    let results_view = (state.workbench.workspace == Workspace::Results)
        .then(|| active_shared_x_status(&t, &mut state.results_parts()))
        .flatten();
    // The caret the editor holds, as it published it when it last drew;
    // none with every tab of the page closed, where no editor draws.
    let caret = (state.workbench.workspace == Workspace::Netlist
        && !state.code.netlist.shows_nothing())
    .then_some(state.workbench.active_source_editor)
    .flatten()
    .and_then(|editor| caret_place(ctx, editor.id));
    StatusReadings {
        pass: ctx.cumulative_pass_nr(),
        prompt: current_prompt(ctx, &mut state.workbench.prompt),
        results_view,
        availability,
        caret,
    }
}

/// Every cell, each zone counted from its own edge: the leading zone from the
/// left, the trailing zone from the right. The prompt comes after where the
/// reader is and what is selected, and before the trailing zone, as an
/// editor's status line reads.
pub(super) static STATUS_ORDER: &[StatusCell<RSpiceApp>] = &[
    StatusCell {
        key: StatusKey::Checks,
        zone: StatusZone::Leading,
        order: 0,
        workspace: None,
        content: checks_cell,
        activate: Some(|app, _| app.execute_command_key(ShellCommand::OpenProblems.key())),
        menu: None,
    },
    StatusCell {
        key: StatusKey::Context,
        zone: StatusZone::Leading,
        order: 1,
        workspace: Some(Workspace::Netlist),
        content: caret_cell,
        activate: None,
        menu: None,
    },
    StatusCell {
        key: StatusKey::Context,
        zone: StatusZone::Leading,
        order: 1,
        workspace: None,
        content: no_project_cell,
        activate: None,
        menu: None,
    },
    StatusCell {
        key: StatusKey::Context,
        zone: StatusZone::Leading,
        order: 1,
        workspace: Some(Workspace::Design),
        content: design_context_cell,
        activate: None,
        menu: None,
    },
    StatusCell {
        key: StatusKey::Context,
        zone: StatusZone::Leading,
        order: 1,
        workspace: Some(Workspace::Results),
        content: results_context_cell,
        activate: None,
        menu: None,
    },
    StatusCell {
        key: StatusKey::Selection,
        zone: StatusZone::Leading,
        order: 2,
        workspace: None,
        content: selection_cell,
        activate: None,
        menu: None,
    },
    StatusCell {
        key: StatusKey::Page,
        zone: StatusZone::Leading,
        order: 3,
        workspace: Some(Workspace::Design),
        content: in_place_cell,
        activate: None,
        menu: None,
    },
    StatusCell {
        key: StatusKey::Page,
        zone: StatusZone::Leading,
        order: 3,
        workspace: None,
        content: page_cell,
        activate: None,
        menu: None,
    },
    StatusCell {
        key: StatusKey::Prompt,
        zone: StatusZone::Leading,
        order: 4,
        workspace: None,
        content: prompt_cell,
        activate: None,
        menu: None,
    },
    StatusCell {
        key: StatusKey::Prompt,
        zone: StatusZone::Leading,
        order: 4,
        workspace: Some(Workspace::Design),
        content: tool_hint_cell,
        activate: None,
        menu: None,
    },
    StatusCell {
        key: StatusKey::Zoom,
        zone: StatusZone::Trailing,
        order: 0,
        workspace: Some(Workspace::Results),
        content: plot_zoom_cell,
        activate: Some(|app, _| app.execute_command_key(ids::ZOOM_FIT)),
        menu: None,
    },
    StatusCell {
        key: StatusKey::Zoom,
        zone: StatusZone::Trailing,
        order: 0,
        workspace: None,
        content: canvas_zoom_cell,
        activate: Some(|app, _| app.execute_command_key(ids::ZOOM_ONE_TO_ONE)),
        menu: None,
    },
    StatusCell {
        key: StatusKey::Engine,
        zone: StatusZone::Trailing,
        order: 1,
        workspace: None,
        content: engine_cell,
        activate: Some(|app, readings| {
            let EnginePress {
                can_retry,
                can_open,
            } = engine_press(app, &readings.availability);
            if can_retry {
                if let Err(error) = app.simulation_controller.retry_engine_startup() {
                    app.state.report_failure(
                        "Engine not restarted",
                        format!("Engine startup could not be retried: {error}"),
                    );
                }
            } else if let Some(rollup) = shown_rollup(app, &readings.availability) {
                open_specification(app, rollup.first_failing);
            } else if let Some(outcome) = run_outcome(app, &readings.availability) {
                rspice_app_results::workbench::docks::inspector::run_details::open(
                    &mut app.state.results.run_details,
                    &app.state.model.simulation,
                    outcome.run,
                );
            } else if can_open {
                app.open_newest_retained_run();
            }
        }),
        menu: None,
    },
    StatusCell {
        key: StatusKey::Platform,
        zone: StatusZone::Trailing,
        order: 2,
        workspace: None,
        content: platform_cell,
        activate: None,
        menu: None,
    },
    StatusCell {
        key: StatusKey::Dialect,
        zone: StatusZone::Trailing,
        order: 3,
        workspace: Some(Workspace::Netlist),
        content: dialect_cell,
        activate: None,
        menu: Some(|app, _, ui, response| {
            rspice_app_code::workbench::chrome::status_bar::code::dialect_menu(
                ui,
                response,
                &app.state.model,
                &app.state.code.netlist,
                app.state.workbench.messages(),
            );
        }),
    },
    StatusCell {
        key: StatusKey::Saving,
        zone: StatusZone::Trailing,
        order: 4,
        workspace: None,
        content: results_save_cell,
        activate: Some(|app, _| cancel_results_save(app)),
        menu: None,
    },
    StatusCell {
        key: StatusKey::ResultsWork,
        zone: StatusZone::Trailing,
        order: 5,
        workspace: None,
        content: results_work_cell,
        activate: Some(|app, _| cancel_results_work(app)),
        menu: None,
    },
    StatusCell {
        key: StatusKey::Importing,
        zone: StatusZone::Trailing,
        order: 6,
        workspace: None,
        content: stimulus_import_cell,
        activate: None,
        menu: None,
    },
    StatusCell {
        key: StatusKey::Publishing,
        zone: StatusZone::Trailing,
        order: 7,
        workspace: None,
        content: publishing_cell,
        activate: Some(|app, _| app.execute_command_key(ids::PUBLISH)),
        menu: None,
    },
];

/// Where the caret of the Netlist page's editor stands, as it was last
/// drawn: "Ln 9, Col 1", and "Ln 9, Col 1 (12 selected)" with a selection.
/// It stands in place of the workspace's name, which the tab says.
fn caret_cell<'a>(app: &RSpiceApp, readings: &'a StatusReadings) -> Option<StatusText<'a>> {
    let caret = readings.caret?;
    let messages = app.state.workbench.messages();
    let (line, column) = ((caret.line + 1).to_string(), (caret.column + 1).to_string());
    let text = if caret.selected == 0 {
        messages.format(
            MessageId::StatusCaret,
            &[("line", &line), ("column", &column)],
        )
    } else {
        messages.format(
            MessageId::StatusCaretSelected,
            &[
                ("line", &line),
                ("column", &column),
                ("selected", &caret.selected.to_string()),
            ],
        )
    };
    Some(StatusText::label(text))
}

/// How the file in front of the Netlist page is read: on a deck whose
/// dialect can be chosen, the menu of the dialects it can declare.
fn dialect_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    let cell = rspice_app_code::workbench::chrome::status_bar::code::dialect_cell(
        &app.state.model,
        &app.state.code.netlist,
        app.state.workbench.messages(),
    )?;
    Some(StatusText {
        text: Cow::Owned(cell.name),
        mark: StatusMark::None,
        control: if cell.menu {
            StatusControl::Menu
        } else {
            StatusControl::Label
        },
        hover: Some(Cow::Owned(cell.detail)),
        short: None,
    })
}

/// A file being read into a stimulus beside the window, while it is.
fn stimulus_import_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    rspice_app_design::workbench::app::actions::stimulus::importing(
        &app.state.design.stimulus_imports,
    )
    .map(|name| StatusText::label(format!("Importing {name}")))
}

/// How far the page on its way is; it opens the window that sends it.
fn publishing_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    let text = app.cloud.publishing.status()?;
    Some(StatusText {
        text: Cow::Owned(text),
        mark: StatusMark::None,
        control: StatusControl::Button,
        hover: None,
        short: None,
    })
}

fn prompt_cell<'a>(_: &RSpiceApp, readings: &'a StatusReadings) -> Option<StatusText<'a>> {
    readings.prompt.as_deref().map(StatusText::label)
}

/// With no prompt showing, the armed tool's next step: the symbol drawing
/// tool's, or the schematic tool's and what floats on the pointer.
fn tool_hint_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    symbol_tool_hint(
        &app.state.design.symbol,
        &app.state.model,
        &app.state.workbench,
    )
    .map(Cow::Borrowed)
    .or_else(|| schematic_tool_hint(&app.state.design, &app.state.model, &app.state.workbench))
    .map(|hint| StatusText {
        text: hint,
        mark: StatusMark::None,
        control: StatusControl::Label,
        hover: None,
        short: None,
    })
}

/// The bar reads the checks list once per pass, for both the text and the
/// mark.
fn checks_cell<'a>(app: &RSpiceApp, readings: &'a StatusReadings) -> Option<StatusText<'a>> {
    let counts = listing_in_pass(&app.state, readings.pass).counts();
    Some(StatusText {
        text: Cow::Owned(check_summary(counts)?),
        mark: check_problem(counts).map_or(StatusMark::None, StatusMark::Problem),
        control: StatusControl::Button,
        hover: None,
        short: None,
    })
}

/// With nothing open, the context cell says so whatever the workspace.
fn no_project_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    (!app.state.platform.project_lifecycle.is_open())
        .then(|| StatusText::label("No project loaded"))
}

/// Only a drawn view has coordinates to read out; a source or document view
/// leaves the segment empty rather than filling it.
fn design_context_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    let context = design_engineering_context(app.state.design.canvas_hover, &app.state.model);
    (!context.is_empty()).then(|| StatusText::label(context))
}

fn results_context_cell<'a>(_: &RSpiceApp, readings: &'a StatusReadings) -> Option<StatusText<'a>> {
    Some(StatusText::label(results_view_summary(
        readings.results_view.as_ref(),
    )))
}

fn selection_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    let summary = selection_summary(
        &app.state.model,
        &app.state.workbench,
        &app.state.platform,
        &app.state.design.symbol,
    );
    (!summary.is_empty()).then(|| StatusText::label(summary))
}

/// A symbol edited in place says where it stands, in the page's slot: the
/// instance it is edited at and the sheet that places it. Its prompt says so
/// once on the way in and expires; this stays while the session does.
fn in_place_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    let session = in_place_session(&app.state.design.symbol.in_place, &app.state.model)?;
    Some(StatusText {
        text: Cow::Owned(format!(
            "In place on {} \u{00b7} {}",
            session.instance_name, session.parent.cell
        )),
        mark: StatusMark::None,
        control: StatusControl::Label,
        hover: Some(Cow::Owned(format!(
            "Editing the {} symbol where {} stands on {}. Esc or Return goes back to {}.",
            session.symbol.cell, session.instance_name, session.parent.cell, session.parent.cell
        ))),
        short: None,
    })
}

/// The page a multi-sheet drawing is open at reads beside where the cursor
/// is, because both answer where the reader is rather than what is selected.
fn page_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    let (text, detail) = sheet_position_summary(&app.state.model)?;
    Some(StatusText {
        text: Cow::Owned(text),
        mark: StatusMark::None,
        control: StatusControl::Label,
        hover: Some(Cow::Owned(detail)),
        short: None,
    })
}

fn plot_zoom_cell<'a>(app: &RSpiceApp, readings: &'a StatusReadings) -> Option<StatusText<'a>> {
    let text = if let Some(view) = readings.results_view.as_ref() {
        format_plot_zoom(view.zoom)
    } else {
        // A result sheet with nothing plotted still reports in the
        // instrument's unit rather than flipping the chip to a canvas
        // percentage it never uses.
        format_plot_zoom(1.0)
    };
    Some(StatusText {
        text: Cow::Owned(text),
        mark: StatusMark::None,
        control: if app.command_key_enabled(ids::ZOOM_FIT) {
            StatusControl::Button
        } else {
            StatusControl::Label
        },
        hover: Some(Cow::Borrowed("Fit the active result plot")),
        short: None,
    })
}

/// Only a page with a drawn canvas in front has a zoom to report or reset.
fn canvas_zoom_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    let zoom = zoom_factor(
        &app.state.design.symbol,
        &app.state.model,
        &app.state.workbench,
    )?;
    Some(StatusText {
        text: Cow::Owned(format!("{}%", (zoom * 100.0).round())),
        mark: StatusMark::None,
        control: if app.command_key_enabled(ids::ZOOM_ONE_TO_ONE) {
            StatusControl::Button
        } else {
            StatusControl::Label
        },
        hover: Some(Cow::Borrowed("Reset active canvas zoom to 100%")),
        short: None,
    })
}

/// The engine chip reports what the solver is doing; the dataset it produces
/// is the one thing a reader wants next, so the chip is the route to it rather
/// than a label about it. An idle, ready engine is nothing to report, so the
/// bar shows no chip then.
fn engine_cell<'a>(app: &RSpiceApp, readings: &'a StatusReadings) -> Option<StatusText<'a>> {
    let availability = &readings.availability;
    if let Some(rollup) = shown_rollup(app, availability) {
        return Some(StatusText {
            text: Cow::Owned(rollup.text),
            mark: if rollup.failing {
                StatusMark::Problem(Problem::Failure)
            } else {
                StatusMark::None
            },
            control: StatusControl::Button,
            hover: Some(Cow::Owned(format!(
                "Open Run {}'s specifications in Verify",
                rollup.run
            ))),
            short: None,
        });
    }
    let checking = preflight_checking(app);
    let text = engine_words(app, availability);
    let outcome = run_outcome(app, availability);
    let (text, mark) = match (text, &outcome) {
        // A run held for memory or for a file changed on disk, or paused for
        // disk space, is a warning to answer, not a run going.
        (Some(text), _)
            if held_for_memory(app) || paused_for_disk(app) || held_for_a_changed_file(app) =>
        {
            (text, StatusMark::Problem(Problem::Warning))
        }
        (Some(text), _) => (
            text,
            engine_status_mark(
                availability,
                app.state.model.simulation.execution.has_active_execution()
                    || checking.is_some()
                    || app.state.runs.preflight.checking_tests.is_some()
                    || app.state.runs.preparing_deck.is_some()
                    || !app.state.runs.waiting.is_empty(),
            ),
        ),
        (None, Some(outcome)) => (outcome.text.clone(), outcome.mark),
        (None, None) => return None,
    };
    let EnginePress {
        can_retry,
        can_open,
    } = engine_press(app, availability);
    let hover: Cow<'a, str> = if can_retry {
        availability.failure_reason().map_or(
            Cow::Borrowed("Restart the simulation engine. This does not queue a simulation."),
            |reason| {
                Cow::Owned(format!(
                    "{reason}\nRetry engine startup. This does not queue a simulation."
                ))
            },
        )
    } else if let Some(pause) = &app.state.model.simulation.execution.disk_paused {
        Cow::Owned(format!(
            "{} Resume, above Simulate's bar, looks at the drive again; Stop ends the run.",
            pause.message()
        ))
    } else if let Some(warning) = app.state.runs.memory_warning() {
        Cow::Owned(format!(
            "{} Run anyway above the deck runs it; Stop drops it.",
            warning.message_of(rspice_simulation::execution::run_memory::RunOf::Deck)
        ))
    } else if let Some(warning) = app.state.runs.preflight.held_for_memory {
        Cow::Owned(format!(
            "{} Run anyway above the test runs it; Stop drops it.",
            warning.message()
        ))
    } else if let Some(warning) = &app.state.runs.preflight.held_for_disk {
        Cow::Owned(format!(
            "{} Run anyway above the test runs it; Stop drops it.",
            warning.numbers()
        ))
    } else if let Some(deck) = &app.state.runs.preparing_deck {
        Cow::Owned(match (deck.waits_for_answer(), deck.action) {
            (Some(file), _) => format!(
                "The run of {} waits until the question above {file} is answered. Stop drops it.",
                deck.name
            ),
            (None, DeckAction::Run) => {
                format!("Preparing the run of {}. Stop drops it.", deck.name)
            }
            (None, DeckAction::Check) => format!("Checking {}. Stop drops it.", deck.name),
        })
    } else if app.state.runs.preflight.checking_tests.is_some() {
        Cow::Borrowed(
            "Checking and preparing the enabled tests. They start when the last is ready; Stop \
             drops them.",
        )
    } else if !app.state.runs.waiting.is_empty() {
        Cow::Borrowed("Waits for the Verilog-A compile running in the background. Stop drops it.")
    } else if let Some(outcome) = &outcome {
        Cow::Owned(format!("Show Run {}'s details", outcome.run))
    } else if can_open {
        Cow::Borrowed("Open the newest retained result dataset in Results")
    } else {
        Cow::Borrowed(availability.failure_reason().unwrap_or(match availability {
            EngineAvailability::Starting => {
                "The simulation engine is starting. Validated Run requests wait for initialization."
            }
            EngineAvailability::Restartable => {
                "The current execution is finishing its cancellation before the engine can restart."
            }
            _ => "No run has retained a dataset yet, so there is nothing to open in Results.",
        }))
    };
    Some(StatusText {
        text: Cow::Owned(text),
        mark,
        // What it says stands in the bar's own colour whether or not there is
        // anything to press it for.
        control: if can_open || can_retry || outcome.is_some() {
            StatusControl::Button
        } else {
            StatusControl::Label
        },
        hover: Some(hover),
        short: None,
    })
}

/// How the last run that ended went, as the run segment states it once the
/// engine has nothing of its own to say.
struct RunOutcome {
    /// The run's sequence number.
    run: u64,
    /// `Run 1 complete · 2 warnings · 1.76 s`, or `Run 2 complete ·
    /// 3 tasks · 0.52 s` for a run of several tasks, as the run chip counts
    /// them.
    text: String,
    mark: StatusMark,
}

/// The outcome of the run seen running that ended last, while the engine is
/// idle and ready and no check is preparing another; `None` before any run
/// has ended in this session, or once that run has left the history.
fn run_outcome(app: &RSpiceApp, availability: &EngineAvailability) -> Option<RunOutcome> {
    use rspice_app_state::diagnostics::LogSeverity;
    use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;

    let simulation = &app.state.model.simulation;
    if app.state.runs.preflight.checking.is_some()
        || app.state.runs.preparing_deck.is_some()
        || simulation_engine_status(simulation, availability).is_some()
    {
        return None;
    }
    let run = simulation
        .retained
        .run_by_stable_id(app.state.runs.run_watch.last_ended?)?;
    if let Some(tests) = tests_outcome(app, run) {
        return Some(tests);
    }
    let unmet = run
        .unmet_specifications()
        .map(|unmet| (unmet.words(), unmet.fails()));
    let count = |severity, one: &str, many: &str| match run.log.findings(severity) {
        0 => None,
        1 => Some(format!("1 {one}")),
        count => Some(format!("{count} {many}")),
    };
    let warnings = count(LogSeverity::Warning, "warning", "warnings");
    // A run that failed says how many of its tasks failed, in the run chip's
    // words and by its count: one failure is one count, not one for each line
    // the run's log gives it, its own closing line among them.
    let failed = || {
        let (failed, tasks) = run.failed_tasks();
        (failed > 0 && tasks > 1).then(|| format!("{failed} of {tasks} tasks failed"))
    };
    let (verdict, raised, mark) = match run.lifecycle {
        // A transient its results storage stopped kept what it wrote; the
        // run says where it stopped and why, before any count.
        Lifecycle::Completed | Lifecycle::Failed if run.results_storage_stop().is_some() => {
            let at = run
                .results_storage_stop()
                .and_then(|stop| stop.at)
                .map(|at| {
                    format!(
                        " at {}s",
                        rspice_app_state::quantity::engineering::format_engineering_display_with(
                            at,
                            rspice_app_state::quantity::engineering::EngineeringPrecision::Adaptive,
                        )
                    )
                })
                .unwrap_or_default();
            let cause = if run
                .results_storage_stop()
                .is_some_and(|stop| stop.budget.is_some())
            {
                "storage limit reached"
            } else {
                "results storage full"
            };
            // A run the store kept none of did not stop: its results are not kept.
            let verdict = match run.results_storage_stop() {
                Some(stop) if stop.kept_nothing() => {
                    format!("results not kept: {}", stop.unkept_cause())
                }
                _ => format!("stopped{at}: {cause}"),
            };
            (
                Cow::Owned(verdict),
                failed(),
                StatusMark::Problem(Problem::Failure),
            )
        }
        // It ran, and what it found is not what its test asks for.
        Lifecycle::Completed if let Some((words, fails)) = unmet => (
            Cow::Borrowed("complete"),
            Some(words),
            StatusMark::Problem(if fails {
                Problem::Failure
            } else {
                Problem::Warning
            }),
        ),
        Lifecycle::Completed => (
            Cow::Borrowed("complete"),
            warnings.clone(),
            if warnings.is_some() {
                StatusMark::Problem(Problem::Warning)
            } else {
                StatusMark::None
            },
        ),
        Lifecycle::Failed if run.analyses.iter().any(|analysis| analysis.success) => (
            Cow::Borrowed("completed with errors"),
            failed(),
            StatusMark::Problem(Problem::Failure),
        ),
        Lifecycle::Failed => (
            Cow::Borrowed("failed"),
            failed(),
            StatusMark::Problem(Problem::Failure),
        ),
        Lifecycle::Interrupted => (
            Cow::Borrowed("interrupted"),
            None,
            StatusMark::Problem(Problem::Warning),
        ),
        // As the run chip counts them: how far the run had come.
        Lifecycle::Aborted => {
            let (unfinished, tasks) = run.failed_tasks();
            (
                Cow::Borrowed("stopped"),
                (tasks > 1).then(|| format!("{} of {tasks} tasks finished", tasks - unfinished)),
                StatusMark::None,
            )
        }
        _ => return None,
    };
    // A run of several tasks says how many it held, by the name the run chip
    // gives them, unless it said so in how many of them failed or finished;
    // one task goes without saying.
    let counted = raised.is_some()
        && (mark == StatusMark::Problem(Problem::Failure) || run.lifecycle == Lifecycle::Aborted);
    let tasks =
        (run.analyses.len() > 1 && !counted).then(|| format!("{} tasks", run.analyses.len()));
    let text = std::iter::once(format!("Run {} {verdict}", run.id))
        .chain(tasks)
        .chain(raised)
        .chain(std::iter::once(rspice_app_state::quantity::format_elapsed(
            run.elapsed_time,
        )))
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    Some(RunOutcome {
        run: run.id,
        text,
        mark,
    })
}

/// `1 of 2 tests does not meet its specifications`, as the notice of the
/// enabled tests and the status bar say it.
pub(in crate::workbench) fn unmet_tests_title(
    failing: usize,
    undecided: usize,
    tests: u32,
) -> String {
    match (failing, undecided, tests) {
        (0, 1, 1) => "The test is not decided".to_owned(),
        (0, 1, tests) => format!("1 of {tests} tests is not decided"),
        (0, undecided, tests) => format!("{undecided} of {tests} tests are not decided"),
        (1, _, 1) => "The test does not meet its specifications".to_owned(),
        (1, _, tests) => format!("1 of {tests} tests does not meet its specifications"),
        (failing, _, tests) => {
            format!("{failing} of {tests} tests do not meet their specifications")
        }
    }
}

/// How the enabled tests went, once `run`, the last of them, has ended and
/// one of them does not meet its specifications. The run it names is the
/// first that does not.
fn tests_outcome(
    app: &RSpiceApp,
    run: &rspice_app_state::state::SimulationRun,
) -> Option<RunOutcome> {
    use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;

    let tests = run.campaign_membership()?;
    if app.simulation_controller.active_campaign.is_some()
        || !matches!(run.lifecycle, Lifecycle::Completed | Lifecycle::Failed)
    {
        return None;
    }
    // The first test that fails and how many do, then those the run was cut
    // short of deciding.
    let mut failing: (Option<u64>, usize) = (None, 0);
    let mut undecided = failing;
    for other in &app.state.model.simulation.retained.runs {
        let of_these = other.lifecycle == Lifecycle::Completed
            && other
                .campaign_membership()
                .is_some_and(|of| of.campaign_id() == tests.campaign_id());
        if let Some(unmet) = other.unmet_specifications().filter(|_| of_these) {
            let (first, count) = if unmet.fails() {
                &mut failing
            } else {
                &mut undecided
            };
            *first = Some(first.map_or(other.id, |first| first.min(other.id)));
            *count += 1;
        }
    }
    Some(RunOutcome {
        run: failing.0.or(undecided.0)?,
        text: unmet_tests_title(failing.1, undecided.1, tests.member_count()),
        mark: StatusMark::Problem(if failing.1 > 0 {
            Problem::Failure
        } else {
            Problem::Warning
        }),
    })
}

/// What the run segment says of the last run that ended, and the run it
/// leads to.
#[cfg(test)]
pub(crate) fn last_run_words(app: &RSpiceApp) -> Option<(u64, String)> {
    run_outcome(app, &EngineAvailability::Ready).map(|outcome| (outcome.run, outcome.text))
}

/// Whether a preflight check is building its decks, and how far it is.
fn preflight_checking(app: &RSpiceApp) -> Option<PreflightStage> {
    app.state
        .runs
        .preflight
        .checking
        .as_ref()
        .and(app.simulation_controller.preflight_stage())
}

/// What the engine is doing, when that is worth a word: a check, a run
/// being prepared or running, a start or a failure. An idle, ready engine
/// says nothing.
fn engine_words(app: &RSpiceApp, availability: &EngineAvailability) -> Option<String> {
    match preflight_checking(app) {
        Some(stage) => Some(preflight_status(stage)),
        None => paused_words(app)
            .or_else(|| memory_words(app))
            .or_else(|| deck_preparing_words(app))
            .or_else(|| tests_checking_words(app))
            .or_else(|| waiting_words(app))
            .or_else(|| simulation_engine_status(&app.state.model.simulation, availability)),
    }
}

/// What the bar says while a deck's run is prepared away from the frame:
/// the phase, as a run set's preparation names it, or the file changed on
/// disk that it waits for the reader to answer.
fn deck_preparing_words(app: &RSpiceApp) -> Option<String> {
    app.state.runs.preparing_deck.as_ref().map(|deck| {
        deck.waits_for_answer().map_or_else(
            || "Preparing".to_owned(),
            |file| format!("Waiting: {file} changed on disk"),
        )
    })
}

/// Whether the deck's run waits for an answer about a file changed on disk.
fn held_for_a_changed_file(app: &RSpiceApp) -> bool {
    preflight_checking(app).is_none()
        && app
            .state
            .runs
            .preparing_deck
            .as_ref()
            .is_some_and(|deck| deck.waits_for_answer().is_some())
}

/// What the bar says while the enabled tests are checked and prepared:
/// which of them is in hand.
fn tests_checking_words(app: &RSpiceApp) -> Option<String> {
    let (test, tests) = app.state.runs.preflight.checking_tests?;
    Some(format!("Checking enabled test {test} of {tests}"))
}

/// What a run waiting for more memory than is free needs, against what is
/// free: "Needs about 3.5 GB of memory · 3.1 GB free". The deck's run,
/// prepared, or the plan's, authorized. A plan's run waiting for more disk
/// than its drive has above the reserve says what it may write, against
/// what the drive has.
fn memory_words(app: &RSpiceApp) -> Option<String> {
    held_warning(app)
        .map(|warning| warning.status())
        .or_else(|| {
            app.state
                .runs
                .preflight
                .held_for_disk
                .as_ref()
                .map(rspice_simulation::execution::run_disk::DiskWarning::status)
        })
}

/// What the run waiting for Run anyway needs: the deck's, or the plan's.
fn held_warning(
    app: &RSpiceApp,
) -> Option<rspice_simulation::execution::run_memory::MemoryWarning> {
    app.state
        .runs
        .memory_warning()
        .or(app.state.runs.preflight.held_for_memory)
}

/// Whether a run waits for the reader to run it anyway or stop it, and no
/// check speaks over it.
fn held_for_memory(app: &RSpiceApp) -> bool {
    (held_warning(app).is_some() || app.state.runs.preflight.held_for_disk.is_some())
        && preflight_checking(app).is_none()
}

/// What the running run paused for disk space says of its drive: "Paused ·
/// 1.9 GiB free on C:".
fn paused_words(app: &RSpiceApp) -> Option<String> {
    app.state
        .model
        .simulation
        .execution
        .disk_paused
        .as_ref()
        .map(rspice_simulation::execution::run_disk::DiskPause::status)
}

/// Whether the running run waits for room on its results drive, and no
/// check speaks over it.
fn paused_for_disk(app: &RSpiceApp) -> bool {
    app.state.model.simulation.execution.disk_paused.is_some() && preflight_checking(app).is_none()
}

/// What waits for a Verilog-A compile before it is prepared: a manual deck's
/// validation.
fn waiting_words(app: &RSpiceApp) -> Option<String> {
    app.state.runs.waiting.status().map(str::to_owned)
}

/// The active run's specifications as the verification sheet judged them,
/// which the run segment states while the plan has any.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SpecificationRollup {
    /// The judged run's sequence number.
    run: u64,
    text: String,
    /// Some specification fails or errs.
    failing: bool,
    /// The first specification that fails or errs, which pressing the
    /// segment selects.
    first_failing: Option<String>,
}

/// The run segment's roll-up, when the engine has nothing to say and the
/// sheet judges the active run against specifications. A run that ended
/// since, while another is the one judged, keeps its own words.
fn shown_rollup(app: &RSpiceApp, availability: &EngineAvailability) -> Option<SpecificationRollup> {
    if engine_words(app, availability).is_some() {
        return None;
    }
    let simulation = &app.state.model.simulation;
    let run = simulation.active_run()?;
    if app
        .state
        .runs
        .run_watch
        .last_ended
        .is_some_and(|last| last != run.run_id)
    {
        return None;
    }
    let sheet = simulation.verification_sheet()?;
    let words =
        rspice_app_project::workbench::project::health::verification_words(&app.state.model)?;
    let counts = sheet.summary.counts;
    Some(SpecificationRollup {
        run: run.id,
        text: format!("Run {} \u{b7} {words}", run.id),
        failing: counts.fail + counts.error > 0,
        first_failing: sheet
            .rows
            .iter()
            .find(|row| matches!(row.status, Some(RowStatus::Fail | RowStatus::Error)))
            .map(|row| row.measurement.clone()),
    })
}

impl RSpiceApp {
    /// Open Results on a run a press of Run finished, in the results feature's
    /// context, then answer what it raised; false when Results stays on what
    /// the reader keeps there.
    pub(crate) fn open_finished_run(&mut self, run_sequence: u64) -> bool {
        let shown = ResultsFeature::open_finished_run(&mut features::cx(self), run_sequence);
        self.after_contribution();
        shown
    }

    /// Show a run a press of Run on the drawing finished in the plot pane
    /// beside it, in the results feature's context, then answer what it
    /// raised; false when the reader closed the pane and the plot stays
    /// off-screen.
    pub(crate) fn plot_finished_run(&mut self, run_sequence: u64) -> bool {
        let shown = ResultsFeature::plot_finished_run(&mut features::cx(self), run_sequence);
        self.after_contribution();
        shown
    }

    /// Open Results on the newest run that holds a dataset, in the results
    /// feature's context, then answer what it raised; false when there is
    /// none.
    pub(crate) fn open_newest_retained_run(&mut self) -> bool {
        let opened = ResultsFeature::open_newest_retained_run(&mut features::cx(self));
        self.after_contribution();
        opened
    }
}

/// What pressing the engine chip can do: restart an engine that stopped or
/// failed, or open the dataset a ready engine last retained.
struct EnginePress {
    can_retry: bool,
    can_open: bool,
}

fn engine_press(app: &RSpiceApp, availability: &EngineAvailability) -> EnginePress {
    let can_retry = (*availability == EngineAvailability::Restartable
        || availability.failure_reason().is_some())
        && !app.state.model.simulation.execution.has_active_execution();
    let can_open = *availability == EngineAvailability::Ready
        && app.state.platform.project_lifecycle.is_open()
        && app
            .state
            .model
            .simulation
            .retained
            .newest_retained_result_run_index()
            .is_some();
    EnginePress {
        can_retry,
        can_open,
    }
}

/// Where the application runs, and its detail, which a narrow bar gives up
/// first: "Desktop · 28 threads", then "Desktop".
fn platform_cell<'a>(_: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    let (place, detail) = platform_label();
    Some(StatusText {
        text: Cow::Owned(format!("{place} \u{b7} {detail}")),
        mark: StatusMark::Processor,
        control: StatusControl::Label,
        hover: None,
        short: Some(place.chars().count()),
    })
}

/// A save copying its results to another volume, while it copies: how far it got, and pressing
/// it cancels the save.
fn results_save_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let placement = app.state.platform.results_save.as_ref()?.placement()?;
        let (kept, total) = placement.copy_progress()?;
        Some(StatusText {
            text: Cow::Owned(format!("Saving results {} · Cancel", saved_of(kept, total))),
            mark: StatusMark::None,
            control: StatusControl::Button,
            hover: Some(Cow::Owned(format!(
                "Copying the results to {}. Cancel leaves the project file as it was, and the \
                 project keeps its unsaved changes.",
                placement.volume()
            ))),
            short: None,
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        None
    }
}

/// Results work run beside the window, while it runs: a pack being written or opened, or else an
/// export being written, how far it got, and pressing it cancels it; else how far the checks of
/// kept results got.
fn results_work_cell<'a>(app: &RSpiceApp, _: &'a StatusReadings) -> Option<StatusText<'a>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rspice_app_services::workbench::results_job::JobState;
        if let Some(pack) = &app.state.platform.project_pack
            && let JobState::Running { step, done, total } = pack.state()
        {
            return Some(StatusText {
                text: Cow::Owned(format!("{step} {} · Cancel", saved_of(done, total))),
                mark: StatusMark::None,
                control: StatusControl::Button,
                hover: Some(Cow::Borrowed("Cancel leaves nothing of the pack.")),
                short: None,
            });
        }
        if let Some(export) = &app.state.results.dataset_export_job
            && let JobState::Running { done, total, .. } = export.state()
        {
            return Some(StatusText {
                text: Cow::Owned(exporting(&export.file_name(), done, total)),
                mark: StatusMark::None,
                control: StatusControl::Button,
                hover: Some(Cow::Borrowed(
                    "Cancel leaves the file the export was writing as it was.",
                )),
                short: None,
            });
        }
        let checks = &app.state.platform.segment_checks;
        if checks.is_empty() {
            return None;
        }
        let (done, total) = checks
            .iter()
            .filter_map(|check| match check.state() {
                JobState::Running { done, total, .. } => Some((done, total)),
                JobState::Finished | JobState::Taken => None,
            })
            .fold((0, 0), |(done, total), check| {
                (done + check.0, total + check.1)
            });
        let text = match done.saturating_mul(100).checked_div(total) {
            Some(percent) => format!("Checking results {percent}%"),
            None => "Checking results".to_owned(),
        };
        Some(StatusText {
            text: Cow::Owned(text),
            mark: StatusMark::None,
            control: StatusControl::Label,
            hover: Some(Cow::Borrowed(
                "Each kept results store is read whole once, to show it holds the results it is \
                 named for. Its runs read their samples once it has.",
            )),
            short: None,
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        None
    }
}

/// Cancel the Results work the status bar shows: the pack, or else the export.
fn cancel_results_work(app: &mut RSpiceApp) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rspice_app_services::workbench::results_job::JobState;
        let packing = app
            .state
            .platform
            .project_pack
            .as_ref()
            .is_some_and(|pack| matches!(pack.state(), JobState::Running { .. }));
        if packing {
            app.state.cancel_project_pack();
        } else if let Some(export) = &app.state.results.dataset_export_job {
            export.cancel();
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = app;
}

fn cancel_results_save(app: &mut RSpiceApp) {
    #[cfg(not(target_arch = "wasm32"))]
    app.state.cancel_results_save();
    #[cfg(target_arch = "wasm32")]
    let _ = app;
}

/// What the status bar says of an export of the file `name` while it is written: the file, the
/// share of the samples it reads that it has read, and Cancel. An export that reads no samples
/// (a dump of event timelines) has no share to state.
#[cfg(any(test, not(target_arch = "wasm32")))]
fn exporting(name: &str, read: u64, samples: u64) -> String {
    match read.min(samples).saturating_mul(100).checked_div(samples) {
        Some(percent) => format!("Exporting {name} · {percent}% · Cancel"),
        None => format!("Exporting {name} · Cancel"),
    }
}

/// `1.2 of 3.4 GB`, or `120 of 850 MB` below a gigabyte: decimal units, as the file manager
/// counts them.
#[cfg(not(target_arch = "wasm32"))]
fn saved_of(kept: u64, total: u64) -> String {
    const GB: f64 = 1e9;
    const MB: f64 = 1e6;
    let (kept, total) = (kept as f64, total as f64);
    if total >= GB {
        format!("{:.1} of {:.1} GB", kept / GB, total / GB)
    } else {
        format!("{:.0} of {:.0} MB", kept / MB, total / MB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An export names its file and the share of its samples read; one that reads none states no
    /// share.
    #[test]
    fn an_export_names_its_file_and_the_share_it_has_read() {
        assert_eq!(
            exporting("out.npz", 14_000, 100_000),
            "Exporting out.npz \u{00b7} 14% \u{00b7} Cancel"
        );
        assert_eq!(
            exporting("events.vcd", 0, 0),
            "Exporting events.vcd \u{00b7} Cancel"
        );
    }

    /// Results states the run once, in the run segment at the bar's right,
    /// which counts the run's tasks when it held several.
    #[test]
    fn results_state_the_run_once() {
        use rspice_app_state::state::{
            AnalysisResult, AnalysisType, SimulationRun, SimulationRunLifecycle,
        };
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        let mut run = SimulationRun::new(1);
        run.add_analysis(AnalysisResult::new(1, AnalysisType::Transient, "TRAN"));
        run.add_analysis(AnalysisResult::new(2, AnalysisType::Ac, "AC"));
        run.lifecycle = SimulationRunLifecycle::Completed;
        run.elapsed_time = 0.52;
        let (run_id, elapsed) = (run.run_id, run.elapsed_time);
        app.state.model.simulation.retained.runs = vec![run].into();
        assert!(app.state.model.simulation.select_run(0));
        app.state.runs.run_watch.last_ended = Some(run_id);
        app.state.workbench.activate(Workspace::Results);
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);

        let readings = status_readings(&mut app.state, EngineAvailability::Ready, &ctx);

        let mut placed = std::collections::BTreeSet::new();
        let said = STATUS_ORDER
            .iter()
            .filter(|cell| {
                cell.workspace
                    .is_none_or(|workspace| workspace == Workspace::Results)
            })
            .filter_map(|cell| {
                let text = (cell.content)(&app, &readings)?;
                placed
                    .insert((cell.zone == StatusZone::Leading, cell.order))
                    .then(|| text.text.into_owned())
            })
            .filter(|text| text.contains("Run 1"))
            .collect::<Vec<_>>();
        let elapsed = rspice_app_state::quantity::format_elapsed(elapsed);
        assert_eq!(
            said,
            [format!("Run 1 complete \u{b7} 2 tasks \u{b7} {elapsed}")]
        );
    }

    /// A run with one failed task says so once, in the run chip's words,
    /// though its log has two error lines: the failure and the run's own
    /// closing line.
    #[test]
    fn one_failed_task_is_one_count_in_the_run_segment() {
        use rspice_app_state::diagnostics::{LogSeverity, LogSource};
        use rspice_app_state::state::{
            AnalysisResult, AnalysisType, SimulationRun, SimulationRunLifecycle,
        };
        use rspice_vocabulary::run_log::RunLogLine;
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        let mut run = SimulationRun::new(1);
        run.add_analysis(AnalysisResult::new(1, AnalysisType::Transient, "TRAN"));
        run.add_analysis(AnalysisResult::new(2, AnalysisType::Ac, "AC"));
        run.add_analysis(AnalysisResult::failed(
            3,
            AnalysisType::AcMismatch,
            "AC mismatch",
            "The design declares no statistics.".to_owned(),
        ));
        for message in [
            "AC mismatch failed: the design declares no statistics",
            "Run 1 completed with errors in 0.311 s: 1 error, 0 warnings",
        ] {
            run.log.push(RunLogLine {
                unix_ms: 0,
                severity: LogSeverity::Error,
                source: LogSource::Run,
                message: message.to_owned(),
            });
        }
        run.success = false;
        run.lifecycle = SimulationRunLifecycle::Failed;
        run.elapsed_time = 0.311;
        let (run_id, elapsed) = (run.run_id, run.elapsed_time);
        assert_eq!(run.failed_tasks(), (1, 3), "the run chip's count");
        app.state.model.simulation.retained.runs = vec![run].into();
        app.state.runs.run_watch.last_ended = Some(run_id);

        let outcome = run_outcome(&app, &EngineAvailability::Ready).expect("the run ended");

        let elapsed = rspice_app_state::quantity::format_elapsed(elapsed);
        assert_eq!(
            outcome.text,
            format!("Run 1 completed with errors \u{b7} 1 of 3 tasks failed \u{b7} {elapsed}")
        );
        assert_eq!(outcome.mark, StatusMark::Problem(Problem::Failure));
    }

    /// A run the reader stopped says how many of its tasks had finished, as
    /// the run chip does: what was stopped is no result.
    #[test]
    fn the_run_segment_says_how_much_of_a_stopped_run_had_finished() {
        use rspice_app_state::state::{
            AnalysisResult, AnalysisType, SimulationRun, SimulationRunLifecycle,
        };
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        let mut run = SimulationRun::new(1);
        run.add_analysis(AnalysisResult::new(1, AnalysisType::Ac, "AC"));
        run.add_analysis(AnalysisResult::failed(
            2,
            AnalysisType::Transient,
            "TRAN",
            "Simulation aborted by user".to_owned(),
        ));
        run.success = false;
        run.lifecycle = SimulationRunLifecycle::Aborted;
        run.elapsed_time = 0.311;
        let (run_id, elapsed) = (run.run_id, run.elapsed_time);
        app.state.model.simulation.retained.runs = vec![run].into();
        app.state.runs.run_watch.last_ended = Some(run_id);

        let outcome = run_outcome(&app, &EngineAvailability::Ready).expect("the run ended");

        let elapsed = rspice_app_state::quantity::format_elapsed(elapsed);
        assert_eq!(
            outcome.text,
            format!("Run 1 stopped \u{b7} 1 of 2 tasks finished \u{b7} {elapsed}")
        );
    }

    /// A transient its results storage stopped kept what it wrote, so its
    /// run completed; the run segment says where it stopped and why, in
    /// plain text with the failure mark, before how many tasks failed.
    #[test]
    fn the_run_segment_says_a_full_results_storage_stopped_the_run() {
        use rspice_app_state::state::{
            AnalysisResult, AnalysisType, ResultsStorageStop, SimulationRun, SimulationRunLifecycle,
        };
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        let mut run = SimulationRun::new(1);
        run.add_analysis(AnalysisResult::new(1, AnalysisType::Transient, "TRAN"));
        run.stop_on_results_storage(ResultsStorageStop {
            analysis: "TRAN".to_owned(),
            at: Some(2.31e-3),
            rows: 2_310_004,
            bytes: 1 << 30,
            free: Some(84 << 20),
            folder: "/Volumes/X/rspice-results/7-1-0".to_owned(),
            budget: None,
            refused: None,
        });
        run.lifecycle = SimulationRunLifecycle::Completed;
        run.elapsed_time = 0.52;
        let (run_id, elapsed) = (run.run_id, run.elapsed_time);
        app.state.model.simulation.retained.runs = vec![run].into();
        app.state.runs.run_watch.last_ended = Some(run_id);

        let outcome = run_outcome(&app, &EngineAvailability::Ready).expect("the run ended");

        let elapsed = rspice_app_state::quantity::format_elapsed(elapsed);
        assert_eq!(
            outcome.text,
            format!("Run 1 stopped at 2.31ms: results storage full \u{b7} {elapsed}")
        );
        assert_eq!(outcome.mark, StatusMark::Problem(Problem::Failure));
    }

    /// A source view has no coordinates to read out, and the project's
    /// revision counter is nothing a reader acts on: no cell fills the slot
    /// with it.
    #[test]
    fn a_source_view_reports_no_revision() {
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        let mut cell = rspice_app_state::state::Cell::new("amp");
        cell.add_view(rspice_app_state::state::View::new(
            "veriloga",
            rspice_app_state::state::ViewType::VerilogA,
        ));
        let mut library = rspice_app_state::state::Library::new("analog");
        library.add_cell(cell);
        app.state.model.library_manager.add_library(library);
        app.state
            .open_workspace_view(rspice_app_state::state::CellViewRef::new(
                "analog", "amp", "veriloga",
            ));
        app.state.workbench.activate(Workspace::Design);
        assert_eq!(
            app.state.model.workspace.content.active_view_type(),
            Some(rspice_app_state::state::ViewType::VerilogA)
        );
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);

        let readings = status_readings(&mut app.state, EngineAvailability::Ready, &ctx);

        let said = STATUS_ORDER
            .iter()
            .filter(|cell| {
                cell.workspace
                    .is_none_or(|workspace| workspace == Workspace::Design)
            })
            .filter_map(|cell| (cell.content)(&app, &readings))
            .map(|status| status.text.into_owned())
            .collect::<Vec<_>>();
        assert!(
            !said.iter().any(|text| text.contains("revision")),
            "{said:?}"
        );
    }

    /// What the bar shows in `key`'s place: the first cell listed for it
    /// that applies to the workspace in front and has something to say.
    fn shown(app: &mut RSpiceApp, key: StatusKey) -> Option<String> {
        let ctx = egui::Context::default();
        let readings = status_readings(&mut app.state, EngineAvailability::Ready, &ctx);
        let workspace = app.state.workbench.workspace;
        STATUS_ORDER
            .iter()
            .filter(|cell| cell.key == key && cell.workspace.is_none_or(|own| own == workspace))
            .find_map(|cell| (cell.content)(app, &readings))
            .map(|text| text.text.into_owned())
    }

    /// The zoom chip reports and resets a canvas's zoom, so only a page with
    /// a schematic or a symbol in front shows it.
    #[test]
    fn the_zoom_chip_shows_only_where_a_canvas_is_in_front() {
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        app.state.workbench.activate(Workspace::Design);
        app.state.model.schematic.session.editor.zoom = 1.5;
        assert_eq!(shown(&mut app, StatusKey::Zoom).as_deref(), Some("150%"));
        for page in [
            Workspace::Project,
            Workspace::Simulate,
            Workspace::Stimulus,
            Workspace::Verify,
            Workspace::Models,
            Workspace::Netlist,
        ] {
            app.state.workbench.activate(page);
            assert_eq!(shown(&mut app, StatusKey::Zoom), None, "{page:?}");
        }
    }

    /// With no prompt showing, the prompt's place states the armed tool's
    /// next step, and the zoom box armed from its command asks for the box.
    #[test]
    fn the_prompt_place_states_the_armed_tool_s_next_step() {
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        app.state.workbench.activate(Workspace::Design);
        app.state.workbench.prompt = None;
        assert_eq!(shown(&mut app, StatusKey::Prompt), None);
        app.state
            .model
            .schematic
            .arm_tool(rspice_app_state::state::Tool::Place(
                rspice_app_state::state::ComponentType::Resistor,
            ));
        assert_eq!(
            shown(&mut app, StatusKey::Prompt).as_deref(),
            Some("Place resistor: click to place, R rotate, M mirror, Esc to stop")
        );
        app.state.model.schematic.cancel_tool();
        app.execute_command_key(ids::ZOOM_BOX);
        app.state.workbench.prompt = None;
        assert_eq!(
            shown(&mut app, StatusKey::Prompt).as_deref(),
            Some("Drag a box to zoom to it")
        );
    }

    /// The engine segment as the bar would show it, with a ready, idle
    /// engine.
    fn run_segment(app: &mut RSpiceApp) -> Option<(String, StatusMark)> {
        let ctx = egui::Context::default();
        let readings = status_readings(&mut app.state, EngineAvailability::Ready, &ctx);
        engine_cell(app, &readings).map(|status| (status.text.into_owned(), status.mark))
    }

    /// After a run of a plan with specifications, the run segment states the
    /// sheet's roll-up: neutral while every specification passes, marked
    /// failing when one fails. With no specifications it says nothing.
    #[test]
    fn the_run_segment_states_the_specifications_roll_up() {
        use rspice_app_simulate::workbench::surfaces::verify::raster::{seed_corner, seed_run_set};

        let mut app = RSpiceApp::test_instance();
        assert_eq!(run_segment(&mut app), None);

        seed_corner(&mut app.state.model);
        let run = app.state.model.simulation.active_run().map(|run| run.id);
        let run = run.expect("the corner run is active");
        assert_eq!(
            run_segment(&mut app),
            Some((
                format!("Run {run} \u{b7} 3 of 4 specifications pass \u{b7} 1 fails"),
                StatusMark::Problem(Problem::Failure)
            ))
        );

        let mut app = RSpiceApp::test_instance();
        seed_run_set(&mut app.state.model, &["TT"], &[1.8], &[27.0]);
        let run = app.state.model.simulation.active_run().map(|run| run.id);
        assert_eq!(
            run_segment(&mut app),
            Some((
                format!(
                    "Run {} \u{b7} 2 of 2 specifications pass",
                    run.expect("the sweep is active")
                ),
                StatusMark::None
            ))
        );
    }

    /// The Overview's outputs and the run segment agree on what the run
    /// fails: the outputs' failing verdicts are the ones the segment counts,
    /// marked alike.
    #[test]
    fn the_overview_and_the_run_segment_agree_on_what_fails() {
        use rspice_app_project::workbench::surfaces::project::overview::{
            Outputs, OverviewSnapshot, Tone,
        };
        use rspice_app_simulate::workbench::surfaces::verify::raster::seed_corner;

        let mut app = RSpiceApp::test_instance();
        seed_corner(&mut app.state.model);
        let snapshot = OverviewSnapshot::capture(
            &egui::Context::default(),
            &crate::workbench::features::cx_with_foreign_answers(&mut app, |_| true),
        );
        let Outputs::Judged { rows, .. } = &snapshot.outputs else {
            panic!("the corner run is judged: {:?}", snapshot.outputs);
        };
        let failing = rows
            .iter()
            .filter(|row| row.verdict == Some(("Fail", Tone::Error)))
            .count();
        assert!(failing > 0, "{rows:?}");
        let (words, mark) = run_segment(&mut app).expect("the corner run has a segment");
        let counted = format!("{failing} {}", if failing == 1 { "fails" } else { "fail" });
        assert!(words.ends_with(&counted), "{words} counts {counted}");
        assert!(
            words.contains(&format!("of {} specification", rows.len())),
            "{words}"
        );
        assert_eq!(mark, StatusMark::Problem(Problem::Failure));
    }

    /// Pressing the roll-up opens Verify on Specifications with the failing
    /// specification selected.
    #[test]
    fn pressing_the_roll_up_opens_the_failing_specification() {
        use rspice_app_simulate::workbench::surfaces::verify::raster::seed_corner;
        use rspice_app_state::state::VerificationPage;

        let mut app = RSpiceApp::test_instance();
        seed_corner(&mut app.state.model);
        app.state.workbench.activate(Workspace::Results);
        let ctx = egui::Context::default();
        let readings = status_readings(&mut app.state, EngineAvailability::Ready, &ctx);
        let engine = STATUS_ORDER
            .iter()
            .find(|cell| cell.key == StatusKey::Engine)
            .and_then(|cell| cell.activate)
            .expect("the engine segment answers a press");
        engine(&mut app, &readings);

        assert_eq!(app.state.workbench.workspace, Workspace::Verify);
        assert_eq!(
            app.state.simulate.verification_page,
            VerificationPage::Specifications
        );
        assert_eq!(
            app.state.simulate.selected_specification.as_deref(),
            Some("gain")
        );
    }
}
