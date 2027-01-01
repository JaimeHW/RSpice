//! One workbench frame: chrome, docks, and the central surface.
//!
//! This is the shell's rendering entry point. It lived in `workbench.rs`
//! itself, which meant the module root declared 58 submodules and then also
//! painted the application — so the file that should answer "what is the
//! shell made of" was 470 lines of layout code with the answer buried at the
//! top.

use egui::{CentralPanel, Context, Frame};

use crate::workbench::session::project_transactions::{open_confirmed, request_example};
use rspice_app_cloud::workbench::cloud::CloudFeature;
use rspice_app_code::workbench::code::SourceFeature;
use rspice_app_results::workbench::chrome::document_bar::results::settle_shown_run;
use rspice_app_results::workbench::results::ResultsFeature;
use rspice_app_results::workbench::results::commands::ResultsCommand;
use rspice_app_runs::workbench::preflight;
use rspice_app_state::diagnostics::LogSeverity;
use rspice_app_state::state::notices::NoticeSubject;
use rspice_app_state::workbench::preferences::{BackgroundTaskAttention, TogglePreference};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::ui::tokens::Tokens;
use rspice_app_workbench::workbench::app_state::session::shortcuts::escape_is_in_use;
use rspice_app_workbench::workbench::state::pane_focus::Pane;
use rspice_app_workbench::workbench::{docks, surfaces};

// The shell's submodules and re-exports, as this code saw them when it lived
// in `workbench.rs` itself.
use super::features;
use super::*;
use rspice_app_workbench::workbench::framework::dialogs::DialogKey;
use rspice_app_workbench::workbench::framework::requests::{
    self, ExportCsv, ExportResultQuantities, FullScreen, OpenProducingPlan, Outbox,
    SaveCursorTable, WindowFrame,
};
use rspice_app_workbench::workbench::layout::{LayoutSpec, SurfaceDocks};
use rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId;

pub(in crate::workbench) mod dialog_order;
#[cfg(not(target_arch = "wasm32"))]
mod plot_window;

/// The docks beside `workspace`'s page. A palette, a manager or any other
/// overlay over the page leaves them as they are, so the page under it keeps
/// its place.
const fn docks_in(workspace: Workspace) -> SurfaceDocks {
    SurfaceDocks::of(SurfaceId::from_workspace(workspace))
}

/// Carry out a deck's run that waits for a Verilog-A compile, once it has
/// ended. Nothing is lent while nothing waits.
fn poll_waiting_preparations(app: &mut RSpiceApp) {
    if app.state.runs.waiting.deck_run.is_some() {
        rspice_app_code::workbench::code::deck_run::poll_waiting_deck_run(&mut features::cx::<
            rspice_app_code::workbench::code::SourceFeature,
        >(app));
    }
}

/// Draw the page in front, and then carry out the commands that waited for
/// its editor to apply the frame's keys. A frame that carried one out asks
/// for the next at once, so what it changed is drawn.
fn show_document(ui: &mut egui::Ui, app: &mut RSpiceApp) {
    surfaces::show(ui, app);
    // The Results stage draws a result's forms over its sheet. Add
    // measurement also opens over the dock's Plot page on any other page,
    // and its form draws over that page here.
    let results_key = DialogKey("results.result_document");
    if app.state.workbench.working_route().surface_id() != SurfaceId::Results
        && features::dialog_open(&app.state, results_key)
    {
        features::render_dialog(app, ui.ctx(), results_key);
    }
    if app.carry_out_held_commands() {
        ui.ctx().request_repaint();
    }
}

/// Render one complete workbench frame.
///
/// `root` is the frame `Ui` eframe hands to [`eframe::App::ui`]. Panels are
/// allocated out of it in order: egui subtracts each panel's edge from the
/// remaining rect, so call order is the layout.
pub fn show(root: &mut egui::Ui, app: &mut RSpiceApp) {
    let ctx = root.ctx().clone();
    let ctx = &ctx;
    app.state.workbench.pane_focus.begin_frame();
    // A file dropped on the window opens before any page draws.
    crate::workbench::shell_host::project::dropped::open_dropped_file(ctx, app);
    app.state.reconcile_schematic_drag(ctx, false);
    app.state.apply_schematic_editing_preferences();
    reconcile_platform_full_screen(app);
    // Preflight's engine pass builds the run's decks off the UI thread, and
    // is finished, or stopped, on whichever frame finds it so, whatever that
    // frame shows.
    preflight::poll(&mut app.state, &mut app.simulation_controller);
    // The enabled tests are checked beside the window too, and start on the
    // first frame after the last of them is ready.
    rspice_app_runs::workbench::enabled_tests::poll(&mut app.state, &mut app.simulation_controller);
    // So is a manual deck's validation that waits for a Verilog-A compile: it
    // is carried out on the first frame after the compile ends.
    poll_waiting_preparations(app);
    // A file imported into a stimulus is read beside the window, and goes
    // in on the first frame after, whatever that frame shows.
    rspice_app_design::workbench::app::actions::stimulus::poll_imports(
        &mut app.state.design.stimulus_imports,
        &mut app.state.model,
        &mut app.state.workbench,
        ctx,
    );
    app.state.drain_notices(ctx);
    announce_run_completion(ctx, app);
    settle_shown_run(&mut app.state.results_parts());
    app.state.workbench.coarse_pointer = pointer_is_coarse(ctx, app.state.workbench.coarse_pointer);
    let viewport = ctx.content_rect().size();
    let docks = docks_in(app.state.workbench.workspace);
    let layout = LayoutSpec::resolve_for_shell(
        viewport.x,
        viewport.y,
        app.state.workbench.coarse_pointer,
        rspice_app_workbench::workbench::chrome::document_bar::is_visible(app),
        app.state.platform.project_lifecycle.is_open(),
        docks,
        &app.state.workbench,
    );
    // egui persists panel rectangles independently of application state.
    // Reconcile that cache before any command or panel is rendered so
    // responsive defaults and Reset Layout remain authoritative.
    docks::synchronize_panel_memory(ctx, app, layout);
    app.state
        .results
        .follow_preferences(&app.state.model.preferences);
    // A finger keeps the density's sizes; the theme only tells the widgets
    // that nothing hovers.
    app.state
        .workbench
        .theme
        .apply_for_pointer(ctx, app.state.workbench.coarse_pointer);
    let reduced_motion = app
        .state
        .model
        .preferences
        .toggle(TogglePreference::ReducedMotion);
    // Custom widgets read this same policy instead of hard-coding their own
    // durations, so reduced motion is an application-wide contract rather
    // than an egui-default-only hint.
    ctx.global_style_mut(|style| style.animation_time = if reduced_motion { 0.0 } else { 0.16 });
    app.state.workbench.reconcile_drawer_mode(
        layout.navigator_uses_drawer,
        layout.inspector_uses_drawer,
        layout.workspaces_uses_drawer,
    );
    if app.state.workbench.full_screen_presentation {
        // What is in use on the page has Escape first: a field gives up what
        // was typed in it, a list or the find bar closes.
        let escape_in_use = app.state.application_modal_open()
            || escape_is_in_use(ctx, &app.state.workbench.open_field);
        show_full_screen_presentation(root, app, layout);
        if !escape_in_use
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            app.state.exit_full_screen_presentation();
            ctx.request_repaint();
        }
        return;
    }

    // Global chrome is allocated first. Workbench columns are then allocated
    // before the document strip and console so both rows remain confined to
    // the center stack exactly as in the mockup grid.
    if layout.show_status_bar {
        app.show_status_bar(root, layout);
    }
    if layout.show_phone_navigation {
        rspice_app_workbench::workbench::chrome::phone_navigation::show(root, app, layout);
    }
    rspice_app_workbench::workbench::chrome::title_bar::show(root, app, layout);
    rspice_app_workbench::workbench::chrome::toolbar::show(root, app, layout);
    // Why the project is read-only, and the action that changes it, hang
    // under the toolbar in every workspace.
    if rspice_app_project::workbench::project::ProjectFeature::show_read_only_notice(
        &mut features::cx(app),
        root,
        layout,
    ) {
        app.after_contribution();
    }
    // egui allocates same-edge side panels from the outside inward in call
    // order. Reserve the canonical 51 px activity rail first, then place the
    // navigator between that rail and the active document surface.
    if layout.show_activity_rail {
        rspice_app_workbench::workbench::chrome::activity_rail::show(root, app);
    }
    if layout.show_navigator_dock {
        docks::show_navigator(root, app, layout);
    }
    if layout.show_inspector_dock {
        app.show_inspector(root, layout);
    }
    rspice_app_workbench::workbench::chrome::document_bar::show(root, app, layout);
    docks::show_console(root, app, layout);

    let t = Tokens::get(ctx);
    let document = CentralPanel::default()
        .frame(Frame::new().fill(t.color.bg_app))
        .show(root, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            show_document(ui, app);
        });
    let without_status_bar = (!layout.show_status_bar).then_some(if layout.show_phone_navigation {
        layout.phone_navigation_height
    } else {
        0.0
    });
    app.show_followed(ctx, without_status_bar);
    docks::claim_console_splitter(root, app, layout);
    app.state
        .workbench
        .pane_focus
        .record(ctx, Pane::Document, &document.response);
    app.state.take_pane_focus_step(ctx);

    if layout.has_overlay_drawer {
        docks::show_drawers(root, app, layout);
    }

    answer_frame(ctx, app);
    if let Some(action) = show_toasts(ctx, &mut app.state, layout) {
        ResultsFeature::perform_notification_action(&mut features::cx(app), action);
        app.after_contribution();
    }
    apply_platform_full_screen_request(ctx, app);
}

/// What every frame of the main window does once its page has drawn, in the
/// window's own layout and in full screen alike: the start screen and the
/// Examples, the run asked for, the finding followed, and what the pages and
/// their dialogs asked for while they drew.
fn answer_frame(ctx: &Context, app: &mut RSpiceApp) {
    // The launcher is a canonical route even though its mockup composition is
    // an application-modal manager. Browser navigation and restored history
    // therefore own its lifetime; the transient flag only retains modal focus
    // state for the current frame.
    let launcher_route_active =
        app.state.workbench.current_route().surface_id() == SurfaceId::ProjectLauncher;
    if launcher_route_active && !app.state.project.project_launcher_open {
        rspice_app_project::workbench::project::open_project_launcher(
            &mut app.state.project,
            &mut app.state.workbench,
            &mut app.state.platform,
        );
    } else if !launcher_route_active && app.state.project.project_launcher_open {
        app.state.project.project_launcher_open = false;
    }
    shell_host::project::launcher::show(ctx, app);
    // The example New project's prompt let through opens first. Then the
    // Examples dialog draws in the project feature's context, and the example
    // it asked for is requested in place of the open project as it returns.
    open_confirmed(&mut app.state);
    if let Some(example) =
        rspice_app_project::workbench::tools::examples_browser::show(ctx, &mut features::cx(app))
    {
        app.take_fields();
        request_example(&mut app.state, example);
    }
    // Shortcuts and dialogs record the intent to run; the pass itself belongs
    // to the frame loop, so a caller never has to name the workflow to ask
    // for it. Consumed before the dialog so a blocked report opens this frame.
    if app.state.runs.preflight.take_run_and_queue_request() {
        // A run uses the Verilog-A files as they stand on disk.
        {
            let cx = &mut features::cx::<SourceFeature>(app);
            rspice_app_code::workbench::documents::source_editing::read_veriloga_files(
                cx.model,
                &mut cx.state.source_editing,
            );
        }
        preflight::start(&mut app.state, &mut app.simulation_controller, true);
        note_run_press(app);
    }
    // A finding the reader chose to follow. The page that offered it holds
    // the session, not the application root, so the jump happens here.
    crate::workbench::diagnostic_routes::apply_pending(ctx, app);
    features::render_dialog(app, ctx, DialogKey("results.run_details"));
    app.state.drain_notices(ctx);
    // Export requests originate in retained result-document engines but IO is
    // owned by the app boundary.
    answer_result_requests(ctx, app);

    app.state
        .design
        .follow_workspace(app.state.workbench.workspace);
    app.state.reconcile_schematic_drag(ctx, true);
}

/// The application window with the keyboard, or the main window when none
/// of them has it: the window the toasts are drawn in. The plot's own window
/// holds only the plot, so a reader working in it has the main window's
/// corner hold them.
fn toast_window(ctx: &Context) -> egui::ViewportId {
    let plot = rspice_app_workbench::workbench::state::workbench_session::PlotWindow::viewport_id();
    ctx.input(|input| {
        input.raw.viewports.iter().find_map(|(window, info)| {
            (info.focused == Some(true) && *window != plot).then_some(*window)
        })
    })
    .unwrap_or(egui::ViewportId::ROOT)
}

/// Whether the toasts raise their controls to touch size: in a narrow
/// window, as the rest of its responsive layout does. A wide window keeps
/// the density's sizes under a finger as under a mouse.
fn toast_large_targets(ctx: &Context) -> bool {
    ctx.content_rect().width() <= 820.0
}

/// Draw the toasts if this is the window they belong in: the one with the
/// keyboard, or the main window when none has it, so they are never drawn in
/// two windows at once. Returns the offer the reader took.
fn show_toasts(
    ctx: &Context,
    state: &mut AppState,
    layout: LayoutSpec,
) -> Option<rspice_app_workbench::ui::widgets::NotificationAction> {
    state.drain_notices(ctx);
    if toast_window(ctx) != ctx.viewport_id() {
        return None;
    }
    let large_targets = toast_large_targets(ctx);
    // Every notice stands in the window's bottom-right corner, on the chrome
    // along its bottom edge, as ADE's and ADS's status areas do: never over
    // the middle of the window, where a page draws its data. Hung under the
    // toolbar beside the right dock, a run's notice covered the top of the
    // waveform's lanes.
    let bottom_bar = if layout.show_phone_navigation {
        layout.phone_navigation_height
    } else if layout.show_status_bar {
        layout.status_bar_height
    } else {
        0.0
    };
    // The bottom dock's strip counts as that chrome too. Its Expand and
    // Maximize buttons are at its right end, in the corner the notices stand
    // in: standing on the status bar, an error notice, which stays until it is
    // dismissed, covered the very button that opens the Console it points to.
    // Counted whether the dock is closed, open or maximized, so the stack
    // stays put when the dock moves.
    let dock_strip = if layout.show_console_strip {
        docks::console::CONSOLE_HEADER_HEIGHT
    } else {
        0.0
    };
    let bottom_chrome = bottom_bar + dock_strip;
    let workspace = state.workbench.workspace;
    state
        .workbench
        .toasts
        .show(ctx, bottom_chrome, large_targets, leads_on_from(workspace))
}

/// Whether a notice's offer leads anywhere from `workspace`: on Verify, "Open
/// in Verify" does not.
fn leads_on_from(
    workspace: rspice_app_state::workbench::workspace::Workspace,
) -> impl Fn(rspice_app_workbench::ui::widgets::NotificationAction) -> bool {
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::ui::widgets::NotificationAction;

    move |action| {
        workspace != Workspace::Verify
            || !matches!(action, NotificationAction::OpenRunInVerify { .. })
    }
}

fn outbox(app: &mut RSpiceApp) -> &mut Outbox {
    &mut app.state.workbench.outbox
}

impl RSpiceApp {
    /// Have the cloud feature say what its account service settled since
    /// the last frame, in its context.
    pub(in crate::workbench) fn poll_cloud_account(&mut self, ctx: &Context) {
        CloudFeature::poll_account(&mut features::cx(self), ctx);
    }

    /// Have the source feature settle what its compiles finished since the
    /// last frame, in its context.
    pub(in crate::workbench) fn poll_code(&mut self, ctx: &Context) {
        SourceFeature::poll(&mut features::cx(self), ctx);
        // Show in Netlist pressed while the deck was being built shows the
        // selection once the build has answered.
        let netlist_shown = self.state.workbench.workspace
            == rspice_app_state::workbench::workspace::Workspace::Netlist;
        if self.state.code.generated.reveal_due(netlist_shown) {
            self.state.show_selected_instance_in_netlist();
        }
    }

    /// Have the source feature start its workspace over for a project that
    /// replaced the one it answered for, in its context.
    pub(in crate::workbench) fn reset_code_after_project_change(&mut self) {
        SourceFeature::reset_after_project_change(&mut features::cx(self));
    }

    /// Have the cloud feature go on with the pages and the projects on their
    /// way, in its context.
    pub(crate) fn poll_publishing(&mut self, ctx: &Context) {
        CloudFeature::poll_publishing(&mut features::cx(self), ctx);
        self.poll_cloud_version();
        let goes_on = self.state.asked_save_goes_on();
        self.cloud.saves.note_save(goes_on);
        CloudFeature::poll_saves(&mut features::cx(self), ctx);
        let is_free = !self.state.application_modal_open();
        CloudFeature::ask_about_saves(&mut features::cx(self), is_free);
    }

    /// Have the project feature take the next project the browser finished
    /// reading or promoting, in its context, for the shell to open.
    #[cfg(target_arch = "wasm32")]
    pub(in crate::workbench) fn poll_browser_project_import(
        &mut self,
    ) -> Option<rspice_app_project::workbench::workflows::project_workflow::BrowserProjectOpen>
    {
        use rspice_app_project::workbench::project::ProjectFeature;

        ProjectFeature::poll_browser_project_import(&mut features::cx(self))
    }
}

/// The requests the result documents and the data browser raise while they
/// are drawn, answered at [`requests::Drain::BeforeToasts`] in this order,
/// with Export dataset… drawn where its request is answered.
fn answer_result_requests(ctx: &Context, app: &mut RSpiceApp) {
    requests::drain(app, outbox, |app, ExportResultQuantities(keys)| {
        rspice_app_results::workbench::menu_bar::waveform_export::action_export_result_selection_with_io(
            &mut app.state.results_parts(),
            app.export_workflow_io.as_ref(),
            &keys,
        );
    });
    requests::drain(app, outbox, |app, SaveCursorTable { contents }| {
        rspice_app_results::workbench::documents::result_document::waves::save_cursor_table_with_io(
            &mut app.state.results_parts(),
            app.export_workflow_io.as_ref(),
            &contents,
        );
    });
    // "Export dataset…" asks for a format before it writes; a result
    // document's own export button arrives here as a request.
    requests::drain(app, outbox, |app, ExportCsv| {
        crate::workbench::menu_bar::open_dataset_export_picker(&mut app.state);
    });
    features::render_dialog(app, ctx, DialogKey("results.dataset_export"));
    requests::drain(app, outbox, |app, OpenProducingPlan| {
        app.execute_command_key(ResultsCommand::OpenProducingPlan.key());
    });
}

/// Announce each run the moment it stops running, and the enabled tests when
/// they end, and offer what they left.
///
/// The console already records the batch outcome, but a console line is not a
/// notice and carries nowhere to go. This watches every run's lifecycle
/// rather than reading the log, so the offer is bound to a run identity
/// instead of to the wording of a message. The enabled tests' end is not a
/// run, so the controller reports it.
/// Remember the page Run was pressed on, when the press started a run or
/// waits on the engine's check to start one. A press the gate refused, or one
/// made while a run was going, leaves nothing to follow.
fn note_run_press(app: &mut RSpiceApp) {
    if app.state.model.simulation.execution.trigger_simulation
        || app.state.runs.preflight.run_awaits_check()
    {
        app.state.workbench.run_press_route = Some(app.state.workbench.current_route());
    }
}

/// How the end of the run a press of Run asked for met the reader.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PressedRunEnd {
    /// The reader stayed on the page Run was pressed on.
    stayed: bool,
    /// The run's end was put in front of the reader where they stand.
    shown: bool,
    /// The run, by its display sequence, that finished on the drawing while
    /// the reader had the plot pane closed: its plot is off-screen.
    plot_hidden: Option<u64>,
}

impl PressedRunEnd {
    /// Whether the run's end is in front of the reader.
    fn in_view(self) -> bool {
        self.stayed && self.shown
    }
}

/// Where the reader lands when the run they pressed Run for ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunLanding {
    /// Nothing moves; the window's corner offers what the run left.
    Stay,
    /// The run's plot opens on the dock's Plot tab under the page.
    DockPlot,
    /// The run opens in Results, the page Run was pressed on.
    Results,
    /// The dock opens on Runs with this failed task selected.
    FailedTask(rspice_app_workbench::workbench::state::workbench_session::RunTask),
    /// The run failed before any task did: the Console opens on the line
    /// that says why.
    RunLog,
}

/// The one rule for where the reader lands when the run they pressed Run
/// for ends: never off the page they are on. A run with a failed task opens
/// the dock on Runs with its first failed task selected, whose message says
/// what to change, and one that failed before any task did opens the
/// Console on the line that says why; both wherever the reader is. A run
/// that completed shows itself where Run was pressed while the reader is
/// still there: its plot in the dock under a page that plots there, the run
/// itself in Results. On any other page, and after a stop, nothing moves:
/// the window's corner offers what the run left.
fn run_landing(
    state: &AppState,
    run: &rspice_app_state::state::SimulationRun,
    stayed: bool,
) -> RunLanding {
    use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;

    if let Some(task) =
        rspice_app_workbench::workbench::docks::console::runs::first_failed_task(&state.model, run)
    {
        return RunLanding::FailedTask(task);
    }
    let workbench = &state.workbench;
    match run.lifecycle {
        Lifecycle::Failed => RunLanding::RunLog,
        Lifecycle::Completed if stayed && !run.analyses.is_empty() => {
            if workbench.plots_in_dock() {
                RunLanding::DockPlot
            } else if workbench.workspace
                == rspice_app_state::workbench::workspace::Workspace::Results
            {
                RunLanding::Results
            } else {
                RunLanding::Stay
            }
        }
        _ => RunLanding::Stay,
    }
}

/// Answer the end of the run a press of Run asked for, as [`run_landing`]
/// says.
fn follow_pressed_run(
    app: &mut RSpiceApp,
    ended: &[rspice_app_state::product::RunId],
) -> PressedRunEnd {
    use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;
    use rspice_app_workbench::ui::widgets::NotificationAction;

    let Some(route) = app.state.workbench.run_press_route else {
        return PressedRunEnd::default();
    };
    let simulation = &app.state.model.simulation;
    let pressed = ended
        .iter()
        .rev()
        .filter_map(|run_id| simulation.retained.run_by_stable_id(*run_id))
        .find(|run| run.campaign_membership().is_none());
    let Some(run) = pressed else {
        // A check that refused the run leaves no run to wait for.
        let execution = &simulation.execution;
        let live = simulation.retained.runs.iter().any(|run| {
            matches!(
                run.lifecycle,
                Lifecycle::Preparing | Lifecycle::Running | Lifecycle::Cancelling
            )
        });
        if !live
            && !execution.trigger_simulation
            && !execution.has_active_execution()
            && !app.state.runs.preflight.run_awaits_check()
            && !app.state.runs.preflight.holds_run()
            && app.state.runs.preparing_deck.is_none()
        {
            app.state.workbench.run_press_route = None;
        }
        return PressedRunEnd::default();
    };
    let sequence = run.id;
    let stayed = app.state.workbench.current_route() == route;
    let landing = run_landing(&app.state, run, stayed);
    // A run that failed is answered by what says why it failed.
    let ran = matches!(
        landing,
        RunLanding::DockPlot | RunLanding::Results | RunLanding::Stay
    );
    app.state.workbench.run_press_route = None;
    let mut plot_hidden = None;
    let shown = match landing {
        RunLanding::DockPlot => {
            let shown = app.plot_finished_run(sequence);
            if !shown {
                plot_hidden = Some(sequence);
            }
            shown
        }
        RunLanding::Results => app.open_finished_run(sequence),
        RunLanding::FailedTask(task) => {
            app.state.workbench.show_failed_task(task);
            mark_failure_on_the_drawing(app, sequence, stayed);
            true
        }
        RunLanding::RunLog => {
            if let Some(log_id) = app.state.model.log_buffer.end_of_run(sequence) {
                ResultsFeature::perform_notification_action(
                    &mut features::cx(app),
                    NotificationAction::ShowInConsole { log_id },
                );
                app.after_contribution();
            }
            keep_the_plot_window_on_its_curves(app);
            mark_failure_on_the_drawing(app, sequence, stayed);
            true
        }
        RunLanding::Stay => false,
    };
    if ran {
        show_what_the_run_printed(app, sequence, shown);
    }
    PressedRunEnd {
        stayed,
        shown,
        plot_hidden,
    }
}

/// A run whose models printed (`$strobe`, `$display`) is read on its own
/// channel: the Console page reads that run's log, which holds what they
/// printed, and the dock opens on it where the run's end showed nothing
/// else.
fn show_what_the_run_printed(app: &mut RSpiceApp, sequence: u64, shown: bool) {
    let printed = app
        .state
        .model
        .simulation
        .retained
        .run_by_sequence(sequence)
        .is_some_and(|run| (0..run.log.lines().len()).any(|line| run.log.source(line).is_some()));
    if !printed {
        return;
    }
    let workbench = &mut app.state.workbench;
    workbench
        .console_view
        .open(rspice_app_workbench::workbench::state::ConsoleChannel::Run(
            sequence,
        ));
    if !shown {
        workbench.open_console();
        workbench.console_page =
            rspice_app_workbench::workbench::state::workbench_session::ConsolePage::Console;
    }
}

/// Leave the plot's own window on the curves it showed when a run fails, as
/// ViVA keeps its waveforms when an ADE run fails: a run selects itself as it
/// starts, and the window, which plots the selected run beside every page but
/// Results, would otherwise blank to the failed run's card. It goes back to
/// the newest run with something to plot; the failure is told in the Console,
/// the status bar and Problems.
fn keep_the_plot_window_on_its_curves(app: &mut RSpiceApp) {
    let workbench = &app.state.workbench;
    if !workbench.plot_window_open()
        || workbench.workspace == rspice_app_state::workbench::workspace::Workspace::Results
    {
        return;
    }
    let simulation = &mut app.state.model.simulation;
    if simulation
        .active_run()
        .is_some_and(|run| !run.analyses.is_empty())
    {
        return;
    }
    if let Some(index) = simulation.retained.newest_retained_result_run_index() {
        simulation.select_run(index);
    }
}

/// Point at what a failed run names while the reader is still on the drawing
/// they pressed Run on: the nets and parts its failure is attributed to are
/// marked on the open sheet, as the Results failure banner marks them.
fn mark_failure_on_the_drawing(app: &mut RSpiceApp, run_sequence: u64, stayed: bool) {
    if !stayed
        || app.state.workbench.workspace
            != rspice_app_state::workbench::workspace::Workspace::Design
    {
        return;
    }
    let Some(run) = app
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.id == run_sequence)
    else {
        return;
    };
    let (mut nets, mut devices) = (Vec::new(), Vec::new());
    for attribution in run
        .analyses
        .iter()
        .filter_map(|analysis| analysis.failure_attribution.as_ref())
    {
        nets.extend(attribution.nets().map(str::to_owned));
        devices.extend(attribution.devices().map(str::to_owned));
    }
    if nets.is_empty() && devices.is_empty() {
        return;
    }
    if rspice_app_design::workbench::app::actions::workspace::highlight_failed_run_sites(
        &mut app.state.model,
        &mut app.state.workbench,
        &nets,
        &devices,
    ) {
        ResultsFeature::mark_failure_run(&mut features::cx(app), Some(run_sequence));
    }
}

fn announce_run_completion(ctx: &Context, app: &mut RSpiceApp) {
    let runs = app
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .map(|run| (run.run_id, run.lifecycle));
    let ended = app.state.runs.run_watch.observe(runs);
    let pressed = follow_pressed_run(app, &ended);
    // A reader in Results, or still on the page they pressed Run on with its
    // results in view, has the run's end in front of them: the status bar's
    // run segment states it and the Problems count beside it holds what it
    // raised, as ADE and ADS keep run status in the window's status and log
    // areas. Nothing floats over the data. A reader who closed the plot pane
    // is offered the plot in the corner.
    let watched = pressed.in_view()
        || app.state.workbench.workspace
            == rspice_app_state::workbench::workspace::Workspace::Results;
    let campaigns = app.state.runs.run_watch.take_campaign_outcomes();
    // A run whose results were refused after it ended says so in place of
    // what its end said.
    let changed = app.state.runs.run_watch.take_changed();
    if ended.is_empty() && changed.is_empty() && campaigns.is_empty() {
        return;
    }
    let ended = changed.into_iter().chain(ended).collect::<Vec<_>>();
    // A run that ended answers what is still said of the earlier runs of its
    // deck or test, whether it says anything itself or not.
    let answered = ended
        .iter()
        .filter_map(|run_id| answered_by_run(&app.state, *run_id))
        .collect::<Vec<_>>();
    let notices = ended
        .into_iter()
        .filter_map(|run_id| run_notice(&app.state, run_id))
        .map(|notice| offer_hidden_plot(notice, pressed.plot_hidden))
        .chain(campaigns.into_iter().map(campaign_notice))
        .collect::<Vec<_>>();
    let said = notices.iter().filter_map(|notice| notice.subject.clone());
    for subject in answered.into_iter().chain(said) {
        app.state.workbench.toasts.withdraw(egui::Id::new(subject));
    }
    // The reader's Task attention setting says which outcomes may interrupt
    // them.
    let attention = app
        .state
        .model
        .preferences
        .workspace()
        .background_task_attention();
    // A browser reports no window focus, so there the page says whether the
    // reader is at it.
    let focused = ctx
        .input(|input| input.viewport().focused)
        .or_else(rspice_app_services::workbench::browser::background_alerts::reader_present);
    let mut request = None;
    for notice in notices {
        let wanted = attention_request(focused, notice.elapsed_seconds, notice.kind, attention);
        if wanted.is_some() {
            // The host's own notification says it outside the window: the
            // desktop's notification centre, or a tab's notification where
            // the reader turned those on (a tab has no taskbar to mark).
            rspice_app_services::workbench::system_notification::post(
                &notice.title,
                &notice.detail,
            );
        }
        request = match (request, wanted) {
            (Some(egui::UserAttentionType::Critical), _)
            | (_, Some(egui::UserAttentionType::Critical)) => {
                Some(egui::UserAttentionType::Critical)
            }
            (request, wanted) => request.or(wanted),
        };
        // A reader watching the results, or one who asked not to be
        // interrupted for this outcome, has the status bar's run segment and
        // the Runs tab say it.
        if watched || !attention.retains(notice.is_failure()) {
            continue;
        }
        // A clean finish leaves on its own; a warning or a failure waits
        // in the corner until the reader answers it.
        app.state.workbench.toasts.notify_outcome(
            ctx,
            notice.kind,
            notice.title,
            notice.detail,
            notice.action,
            notice.subject.map(egui::Id::new),
        );
    }
    // Once a frame, as urgently as the most serious outcome asks. The window
    // is marked in the taskbar or dock; it never takes focus. A browser has
    // neither, and ignores the request.
    if let Some(urgency) = request {
        ctx.send_viewport_cmd_to(
            egui::ViewportId::ROOT,
            egui::ViewportCommand::RequestUserAttention(urgency),
        );
    }
}

/// What the end of the run `run_id` answers: the notices of the earlier runs
/// of its deck or its test. `None` for a run the reader stopped, which tells
/// nothing of either, and for one that names neither.
fn answered_by_run(
    state: &AppState,
    run_id: rspice_app_state::product::RunId,
) -> Option<NoticeSubject> {
    let run = state.model.simulation.retained.run_by_stable_id(run_id)?;
    if run.lifecycle == rspice_app_state::state::SimulationRunLifecycle::Aborted {
        return None;
    }
    if let Some(facts) = run.facts.as_ref().filter(|facts| !facts.deck.is_empty()) {
        return Some(NoticeSubject::DeckRun(facts.deck.clone()));
    }
    run.prepared_receipt()
        .and_then(|receipt| receipt.simulation_plan_id())
        .map(NoticeSubject::TestRun)
}

/// A run that finished on a page that plots in the dock, with the dock put
/// away or on another page, offers the dock's plot rather than a trip to
/// Results.
fn offer_hidden_plot(mut notice: RunNotice, plot_hidden: Option<u64>) -> RunNotice {
    use rspice_app_workbench::ui::widgets::NotificationAction;

    if let (Some(hidden), Some(NotificationAction::OpenRunInResults { run_sequence })) =
        (plot_hidden, notice.action)
        && hidden == run_sequence
    {
        notice.action = Some(NotificationAction::ShowPlot { run_sequence });
    }
    notice
}

/// Whether an outcome just announced asks for the reader's attention from
/// outside the window, and how urgently.
///
/// Only an outcome that raised a toast, only while the main window is not
/// the one in front, and only for work long enough that the reader may have
/// turned to something else. A browser tab out of sight is a window not in
/// front; it raises the browser's notification instead of a taskbar mark.
fn attention_request(
    window_focused: Option<bool>,
    elapsed_seconds: f64,
    kind: rspice_app_workbench::ui::widgets::ToastKind,
    attention: BackgroundTaskAttention,
) -> Option<egui::UserAttentionType> {
    use rspice_app_services::workbench::browser::background_alerts::AWAY_AFTER_SECONDS;
    use rspice_app_workbench::ui::widgets::ToastKind;

    if window_focused != Some(false)
        || elapsed_seconds.is_nan()
        || elapsed_seconds < AWAY_AFTER_SECONDS
        || !attention.retains(kind != ToastKind::Success)
    {
        return None;
    }
    Some(if kind == ToastKind::Error {
        egui::UserAttentionType::Critical
    } else {
        egui::UserAttentionType::Informational
    })
}

/// One run's outcome, or the enabled tests', in the words the shell
/// announces it with.
struct RunNotice {
    kind: rspice_app_workbench::ui::widgets::ToastKind,
    title: String,
    detail: String,
    action: Option<rspice_app_workbench::ui::widgets::NotificationAction>,
    /// What a later outcome of the same thing takes this back for.
    subject: Option<NoticeSubject>,
    /// How long the work took, in seconds.
    elapsed_seconds: f64,
}

impl RunNotice {
    /// Anything short of a clean finish, for the Task attention setting
    /// that notifies on failure only: a warning is something to look at.
    fn is_failure(&self) -> bool {
        self.kind != rspice_app_workbench::ui::widgets::ToastKind::Success
    }
}

/// What a run that kept no analysis has to say for itself.
const NOTHING_RETAINED: &str =
    "No analysis result was retained, so there is nothing to open in Results.";

/// What one ended run announces, or `None` when its end is not news.
///
/// The words agree with the run's end line in the Console: a run that
/// finished some analyses and failed others "completed with errors", and the
/// warning count is the run log's own.
fn run_notice(state: &AppState, run_id: rspice_app_state::product::RunId) -> Option<RunNotice> {
    use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;
    use rspice_app_workbench::ui::widgets::{NotificationAction, ToastKind};

    let run = state.model.simulation.retained.run_by_stable_id(run_id)?;
    let sequence = run.id;
    let retained = run.analyses.len();
    let membership = run.campaign_membership();
    let plan = run
        .prepared_receipt()
        .and_then(|receipt| receipt.simulation_plan_id())
        .and_then(|plan_id| state.model.sim_setup.plan_name(plan_id))
        .map(|name| name.as_str().to_owned());
    // A run that ended as some of its tasks ran again in it says what ran
    // again and what that took, not what the whole run holds; a run with a
    // name of its own is named by it rather than by its test, and one of
    // the enabled tests is named in its title instead.
    let rerun = run.reruns.last();
    let elapsed_seconds = rerun.map_or(run.elapsed_time, |rerun| {
        (rerun.ended - rerun.started).max(0.0)
    });
    let saved = match rerun {
        Some(rerun) => rerun_detail(rerun.tasks.len(), elapsed_seconds),
        None => saved_detail(
            run.own_name()
                .or_else(|| plan.as_deref().filter(|_| membership.is_none())),
            retained,
            run.elapsed_time,
        ),
    };
    let unmet = run
        .unmet_specifications()
        .filter(|_| run.lifecycle == Lifecycle::Completed);
    let (kind, title, detail) = match run.lifecycle {
        // The reader's own Stop. The Console and the status bar already say
        // it, and a warning for doing what they asked would be noise.
        Lifecycle::Aborted => return None,
        // The volume holding its results store filled, or its results
        // reached its plan's storage budget: what it kept is its result, and
        // the notice says where it stopped.
        Lifecycle::Completed | Lifecycle::Failed if run.results_storage_stop().is_some() => (
            ToastKind::Error,
            match run.results_storage_stop() {
                Some(stop) if stop.budget.is_some() => {
                    format!("Run {sequence} stopped: storage limit reached")
                }
                Some(stop) if stop.kept_nothing() => {
                    format!("Run {sequence} results not kept: {}", stop.unkept_cause())
                }
                _ => format!("Run {sequence} stopped: results storage full"),
            },
            run.results_storage_stop()
                .map(rspice_app_state::workbench::app_state::diagnostic_store::run_notices::storage_stop_message)
                .unwrap_or_default(),
        ),
        // One of the enabled tests that finished is counted in their
        // summary; a notice per test would bury the one that failed.
        Lifecycle::Completed if membership.is_some() => return None,
        // It simulated, and what it found is not what the test asks for:
        // that is the news, each specification with its value and its limit,
        // and the warnings follow it. One it was cut short of deciding has
        // not failed.
        Lifecycle::Completed if let Some(unmet) = unmet => (
            if unmet.fails() {
                ToastKind::Error
            } else {
                ToastKind::Warn
            },
            format!("Run {sequence}: {}", unmet.words()),
            rspice_results::verification::told_lines(
                rspice_results::verification::shortfalls(run)
                    .into_iter()
                    .map(|shortfall| shortfall.sentence)
                    .collect(),
            )
            .into_iter()
            .chain(match run.log.findings(LogSeverity::Warning) {
                0 => None,
                1 => Some("1 warning".to_owned()),
                warnings => Some(format!("{warnings} warnings")),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        ),
        Lifecycle::Completed => match run.log.findings(LogSeverity::Warning) {
            0 => (
                ToastKind::Success,
                format!("Run {sequence} complete"),
                saved,
            ),
            1 => (
                ToastKind::Warn,
                format!("Run {sequence} complete with 1 warning"),
                saved,
            ),
            warnings => (
                ToastKind::Warn,
                format!("Run {sequence} complete with {warnings} warnings"),
                saved,
            ),
        },
        Lifecycle::Failed if run.analyses.iter().any(|analysis| analysis.success) => (
            ToastKind::Error,
            format!("Run {sequence} completed with errors"),
            saved,
        ),
        Lifecycle::Failed => (
            ToastKind::Error,
            format!("Run {sequence} failed"),
            rspice_app_runs::simulation::controller::SimulationController::run_failure(
                sequence, &run.log,
            )
            .map_or_else(
                || {
                    if retained == 0 {
                        NOTHING_RETAINED.to_owned()
                    } else {
                        saved
                    }
                },
                str::to_owned,
            ),
        ),
        Lifecycle::Interrupted => (
            ToastKind::Warn,
            format!("Run {sequence} interrupted"),
            match retained {
                0 => NOTHING_RETAINED.to_owned(),
                1 => "1 analysis saved with this run.".to_owned(),
                _ => format!("{retained} analyses saved with this run."),
            },
        ),
        _ => return None,
    };
    // One of the enabled tests that failed is announced by the test; what
    // the run itself would have said follows.
    let (title, detail) = match membership {
        Some(member) if kind == ToastKind::Error => (
            match &plan {
                Some(plan) => format!("{plan} failed"),
                None => format!(
                    "Enabled test {} of {} failed",
                    member.member_index(),
                    member.member_count()
                ),
            },
            format!("{title} \u{b7} {detail}"),
        ),
        _ => (title, detail),
    };
    let action = if unmet.is_some() {
        Some(NotificationAction::OpenRunInVerify {
            run_sequence: sequence,
        })
    } else if retained > 0 {
        Some(NotificationAction::OpenRunInResults {
            run_sequence: sequence,
        })
    } else if run.lifecycle == Lifecycle::Failed {
        // Nothing to open in Results, so Results is not offered: a control
        // that arrives at an empty dataset would be worse than none. A
        // failure still has an account of itself, and it starts at the
        // run's line in the session's log, which the run wrote as it ended.
        (state.model.log_buffer.end_of_run(sequence))
            .map(|log_id| NotificationAction::ShowInConsole { log_id })
    } else {
        None
    };
    Some(RunNotice {
        kind,
        title,
        detail,
        action,
        subject: answered_by_run(state, run_id),
        elapsed_seconds,
    })
}

/// What an outcome of the enabled tests the controller reported announces.
/// Each offers the Console line that says what happened, but for tests that
/// do not meet their specifications: that offers the first one's in Verify.
fn campaign_notice(
    outcome: rspice_app_runs::simulation::controller::prepared_run::CampaignOutcome,
) -> RunNotice {
    use rspice_app_runs::simulation::controller::{UnmetTest, prepared_run::CampaignOutcome};
    use rspice_app_workbench::ui::widgets::{NotificationAction, ToastKind};

    match outcome {
        CampaignOutcome::MemberRefused {
            test,
            plan,
            reason,
            log_id,
        } => RunNotice {
            kind: ToastKind::Error,
            title: format!("{test} was skipped"),
            detail: reason,
            action: Some(NotificationAction::ShowInConsole { log_id }),
            subject: Some(NoticeSubject::TestRefused(plan)),
            // Skipped before it ran; the tests' end speaks for the wait.
            elapsed_seconds: 0.0,
        },
        CampaignOutcome::Finished {
            completed,
            failed,
            skipped,
            unmet,
            elapsed_seconds,
            log_id,
        } => {
            let counts = format!(
                "{completed} completed, {failed} failed{}",
                if skipped == 0 {
                    String::new()
                } else {
                    format!(", {skipped} skipped")
                }
            );
            let failing = unmet.iter().filter(|test| test.fails).count();
            let (title, detail) = if unmet.is_empty() {
                let elapsed = rspice_app_state::quantity::format_elapsed(elapsed_seconds);
                (
                    "Enabled tests finished".to_owned(),
                    format!("{counts} \u{b7} {elapsed}"),
                )
            } else {
                // The title counts the tests; how the others ended is said
                // where one of them did not complete.
                let others = (failed + skipped > 0).then_some(counts);
                (
                    shell_host::unmet_tests_title(
                        failing,
                        unmet.len() - failing,
                        completed + failed + skipped,
                    ),
                    UnmetTest::told(&unmet)
                        .into_iter()
                        .chain(others)
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            };
            RunNotice {
                kind: if failed + skipped > 0 || failing > 0 {
                    ToastKind::Error
                } else if unmet.is_empty() {
                    ToastKind::Success
                } else {
                    ToastKind::Warn
                },
                title,
                detail,
                action: Some(
                    match unmet.iter().find(|test| test.fails).or(unmet.first()) {
                        Some(first) => NotificationAction::OpenRunInVerify {
                            run_sequence: first.run_sequence,
                        },
                        None => NotificationAction::ShowInConsole { log_id },
                    },
                ),
                subject: Some(NoticeSubject::EnabledTests),
                elapsed_seconds,
            }
        }
    }
}

/// `Nightly AC · 3 analyses saved · 12.40 s`. The plan is left out for a run
/// that had none, such as a typed deck. The time is written the way the
/// run's end line in the Console writes it.
/// What running some of a run's tasks again in it did: `1 point run again ·
/// 0.046 s`.
fn rerun_detail(points: usize, elapsed_seconds: f64) -> String {
    let points = rspice_app_workbench::ui::accessibility::counted(points, "point", "points");
    format!(
        "{points} run again \u{b7} {}",
        rspice_app_state::quantity::format_elapsed(elapsed_seconds)
    )
}

fn saved_detail(plan: Option<&str>, retained: usize, elapsed_seconds: f64) -> String {
    let saved = match retained {
        0 => "no analyses saved".to_owned(),
        1 => "1 analysis saved".to_owned(),
        _ => format!("{retained} analyses saved"),
    };
    plan.map(str::to_owned)
        .into_iter()
        .chain([
            saved,
            rspice_app_state::quantity::format_elapsed(elapsed_seconds),
        ])
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}

fn show_full_screen_presentation(root: &mut egui::Ui, app: &mut RSpiceApp, layout: LayoutSpec) {
    let ctx = root.ctx().clone();
    let ctx = &ctx;
    // Why the project is read-only stands at the top here too.
    if rspice_app_project::workbench::project::ProjectFeature::show_read_only_notice(
        &mut features::cx(app),
        root,
        layout,
    ) {
        app.after_contribution();
    }
    if layout.show_navigator_dock {
        docks::show_navigator(root, app, layout);
    }
    if layout.show_inspector_dock {
        app.show_inspector(root, layout);
    }
    docks::show_console(root, app, layout);

    let t = Tokens::get(ctx);
    let document = CentralPanel::default()
        .frame(Frame::new().fill(t.color.bg_app))
        .show(root, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            show_document(ui, app);
        });
    app.show_followed(ctx, Some(0.0));
    docks::claim_console_splitter(root, app, layout);
    app.state
        .workbench
        .pane_focus
        .record(ctx, Pane::Document, &document.response);
    app.state.take_pane_focus_step(ctx);

    if layout.has_overlay_drawer {
        docks::show_drawers(root, app, layout);
    }

    // The console's strip holds the way out; a phone on its side draws no
    // strip, so there it stands over the page's foot.
    if !layout.show_console_strip {
        let exit = egui::Area::new(egui::Id::new("rspice-full-screen-exit"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-12.0, -12.0))
            .show(ctx, |ui| ui.button("Exit full screen").clicked());
        if exit.inner {
            app.state.exit_full_screen_presentation();
        }
    }

    answer_frame(ctx, app);
    // A detached window with the keyboard draws the toasts instead.
    if toast_window(ctx) == ctx.viewport_id() {
        let large_targets = toast_large_targets(ctx);
        let leads_on = leads_on_from(app.state.workbench.workspace);
        let toasts = &mut app.state.workbench.toasts;
        if let Some(action) = toasts.show(ctx, 0.0, large_targets, leads_on) {
            ResultsFeature::perform_notification_action(&mut features::cx(app), action);
            app.after_contribution();
        }
    }
    apply_platform_full_screen_request(ctx, app);
}

/// Render one secondary native application viewport.
///
/// Application-global modal owners and exports remain in the primary
/// viewport. The window still receives the complete workbench chrome, dock
/// composition, active document, and workspace surface; the toasts while it
/// has the keyboard; and the shortcuts typed into it.
pub(crate) fn show_secondary(root: &mut egui::Ui, app: &mut RSpiceApp) {
    let ctx = root.ctx().clone();
    let ctx = &ctx;
    // The keys typed into this window run their commands here, on the
    // window's own projection.
    app.dispatch_shortcut_keys(ctx);
    app.state.reconcile_schematic_drag(ctx, false);
    app.state.apply_schematic_editing_preferences();
    reconcile_platform_full_screen(app);
    settle_shown_run(&mut app.state.results_parts());
    app.state.workbench.coarse_pointer = pointer_is_coarse(ctx, app.state.workbench.coarse_pointer);
    let viewport = ctx.content_rect().size();
    let docks = docks_in(app.state.workbench.workspace);
    let layout = LayoutSpec::resolve_for_shell(
        viewport.x,
        viewport.y,
        app.state.workbench.coarse_pointer,
        rspice_app_workbench::workbench::chrome::document_bar::is_visible(app),
        app.state.platform.project_lifecycle.is_open(),
        docks,
        &app.state.workbench,
    );
    docks::synchronize_panel_memory(ctx, app, layout);
    app.state.workbench.reconcile_drawer_mode(
        layout.navigator_uses_drawer,
        layout.inspector_uses_drawer,
        layout.workspaces_uses_drawer,
    );

    if layout.show_status_bar {
        rspice_app_workbench::workbench::chrome::status_bar::show(root, app, layout);
    }
    if layout.show_phone_navigation {
        rspice_app_workbench::workbench::chrome::phone_navigation::show(root, app, layout);
    }
    rspice_app_workbench::workbench::chrome::title_bar::show(root, app, layout);
    rspice_app_workbench::workbench::chrome::toolbar::show(root, app, layout);
    if rspice_app_project::workbench::project::ProjectFeature::show_read_only_notice(
        &mut features::cx(app),
        root,
        layout,
    ) {
        app.after_contribution();
    }
    if layout.show_activity_rail {
        rspice_app_workbench::workbench::chrome::activity_rail::show(root, app);
    }
    if layout.show_navigator_dock {
        docks::show_navigator(root, app, layout);
    }
    if layout.show_inspector_dock {
        docks::show_inspector(root, app, layout);
    }
    rspice_app_workbench::workbench::chrome::document_bar::show(root, app, layout);
    docks::show_console(root, app, layout);

    let t = Tokens::get(ctx);
    CentralPanel::default()
        .frame(Frame::new().fill(t.color.bg_app))
        .show(root, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            show_document(ui, app);
        });
    docks::claim_console_splitter(root, app, layout);
    if layout.has_overlay_drawer {
        docks::show_drawers(root, app, layout);
    }
    app.state.drain_notices(ctx);
    if let Some(action) = show_toasts(ctx, &mut app.state, layout) {
        ResultsFeature::perform_notification_action(&mut features::cx(app), action);
        app.after_contribution();
    }
    app.state.reconcile_schematic_drag(ctx, true);
    apply_platform_full_screen_request(ctx, app);
}

/// A secondary window drawn by a host that opens no window of its own, as
/// the headless test host: its document alone, inside the frame egui gives
/// it, whose input is the main window's. A browser opens no second window.
pub(crate) fn show_embedded_secondary(ui: &mut egui::Ui, app: &mut RSpiceApp) {
    app.state.reconcile_schematic_drag(ui.ctx(), false);
    settle_shown_run(&mut app.state.results_parts());
    show_document(ui, app);
    app.state.reconcile_schematic_drag(ui.ctx(), true);
}

fn pointer_is_coarse(ctx: &Context, retained_touch_capability: bool) -> bool {
    let touch_event = ctx.input(|input| {
        input
            .events
            .iter()
            .any(|event| matches!(event, egui::Event::Touch { .. }))
    });
    retained_touch_capability || touch_event || platform_pointer_is_coarse()
}

#[cfg(not(target_arch = "wasm32"))]
const fn platform_pointer_is_coarse() -> bool {
    cfg!(any(target_os = "android", target_os = "ios"))
}

#[cfg(target_arch = "wasm32")]
fn platform_pointer_is_coarse() -> bool {
    use wasm_bindgen::{JsCast as _, JsValue};

    let Some(window) = web_sys::window() else {
        return false;
    };
    let Ok(callable) = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("matchMedia"))
    else {
        return false;
    };
    let Ok(match_media) = callable.dyn_into::<js_sys::Function>() else {
        return false;
    };
    let Ok(result) = match_media.call1(window.as_ref(), &JsValue::from_str("(pointer: coarse)"))
    else {
        return false;
    };
    js_sys::Reflect::get(&result, &JsValue::from_str("matches"))
        .ok()
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

#[cfg(not(target_arch = "wasm32"))]
fn reconcile_platform_full_screen(_app: &mut RSpiceApp) {}

#[cfg(target_arch = "wasm32")]
fn reconcile_platform_full_screen(app: &mut RSpiceApp) {
    // Browser chrome (notably Escape) may leave fullscreen without routing a
    // command through egui. Reflect the platform truth back into retained UI
    // state so the menu checkmark and next toggle remain accurate.
    if !app
        .state
        .workbench
        .outbox
        .waits_at(requests::Drain::AfterChrome)
        && let Some(document) = web_sys::window().and_then(|window| window.document())
    {
        let platform_full_screen = document.fullscreen_element().is_some();
        let platform_exit_ended_presentation =
            app.state.workbench.full_screen && !platform_full_screen;
        app.state.workbench.full_screen = platform_full_screen;
        if platform_exit_ended_presentation {
            app.state.clear_full_screen_presentation(false);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn apply_platform_full_screen_request(ctx: &Context, app: &mut RSpiceApp) {
    requests::drain(app, outbox, |_, FullScreen(enabled)| {
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(enabled));
    });
    // Minimize and Zoom go to the platform's window the same way.
    requests::drain(app, outbox, |_, frame: WindowFrame| match frame {
        WindowFrame::Minimize => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
        WindowFrame::Zoom => {
            let zoomed = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!zoomed));
        }
    });
}

#[cfg(target_arch = "wasm32")]
fn apply_platform_full_screen_request(_ctx: &Context, app: &mut RSpiceApp) {
    requests::drain(app, outbox, |app, FullScreen(enabled)| {
        apply_browser_full_screen(app, enabled);
    });
    // A page has no window of its own to minimize or zoom.
    requests::drain(app, outbox, |_, _: WindowFrame| {});
}

#[cfg(target_arch = "wasm32")]
fn apply_browser_full_screen(app: &mut RSpiceApp, enabled: bool) {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        app.state.clear_full_screen_presentation(false);
        log::error!("Fullscreen request failed: browser document is unavailable");
        return;
    };

    if enabled {
        let Some(root) = document.document_element() else {
            app.state.clear_full_screen_presentation(false);
            log::error!("Fullscreen request failed: document root is unavailable");
            return;
        };
        if let Err(error) = root.request_fullscreen() {
            app.state.clear_full_screen_presentation(false);
            log::warn!("Browser rejected fullscreen request: {error:?}");
        }
    } else {
        document.exit_fullscreen();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_app_state::diagnostics::LogSource;
    use rspice_app_state::workbench::workspace::Workspace;
    #[cfg(not(target_arch = "wasm32"))]
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// Where the end of a run pressed on `workspace` lands, the reader still
    /// there or not, for a run that ended `lifecycle` holding one result per
    /// entry of `results`, each solved or not.
    fn landing(
        workspace: Workspace,
        stayed: bool,
        lifecycle: rspice_app_state::state::SimulationRunLifecycle,
        results: &[bool],
    ) -> RunLanding {
        use rspice_app_state::state::{AnalysisResult, AnalysisType};

        let mut state = AppState::default();
        state.workbench.activate(workspace);
        let run = state.model.simulation.start_run();
        for (index, solved) in results.iter().enumerate() {
            let id = index as u64 + 1;
            run.add_analysis(if *solved {
                AnalysisResult::new(id, AnalysisType::Transient, "TRAN")
            } else {
                AnalysisResult::failed(
                    id,
                    AnalysisType::Transient,
                    "TRAN",
                    "Timestep too small at 1.2 ns: raise Max step",
                )
            });
        }
        run.lifecycle = lifecycle;
        let run = state.model.simulation.retained.runs[0].clone();
        run_landing(&state, &run, stayed)
    }

    /// The one rule for where a run's end lands: never off the reader's
    /// page. A failure opens the dock on what failed, wherever the reader
    /// is; a completed run shows itself where Run was pressed while the
    /// reader is still there, in the dock's plot or in Results; anywhere
    /// else, and after a stop, nothing moves.
    #[test]
    fn where_the_end_of_a_run_lands_is_one_rule() {
        use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;
        use rspice_app_workbench::workbench::state::workbench_session::RunTask;

        let run = rspice_app_state::state::SimulationState::default()
            .start_run()
            .run_id;
        let failed_second = RunLanding::FailedTask(RunTask { run, task: 1 });
        let cases = [
            (
                Workspace::Netlist,
                true,
                Lifecycle::Completed,
                &[true][..],
                RunLanding::DockPlot,
            ),
            (
                Workspace::Design,
                true,
                Lifecycle::Completed,
                &[true],
                RunLanding::DockPlot,
            ),
            (
                Workspace::Results,
                true,
                Lifecycle::Completed,
                &[true],
                RunLanding::Results,
            ),
            (
                Workspace::Project,
                true,
                Lifecycle::Completed,
                &[true],
                RunLanding::Stay,
            ),
            (
                Workspace::Netlist,
                false,
                Lifecycle::Completed,
                &[true],
                RunLanding::Stay,
            ),
            (
                Workspace::Netlist,
                true,
                Lifecycle::Completed,
                &[],
                RunLanding::Stay,
            ),
            (
                Workspace::Netlist,
                true,
                Lifecycle::Completed,
                &[true, false],
                failed_second,
            ),
            (
                Workspace::Project,
                false,
                Lifecycle::Failed,
                &[true, false],
                failed_second,
            ),
            (
                Workspace::Netlist,
                true,
                Lifecycle::Failed,
                &[],
                RunLanding::RunLog,
            ),
            (
                Workspace::Project,
                false,
                Lifecycle::Failed,
                &[],
                RunLanding::RunLog,
            ),
            (
                Workspace::Netlist,
                true,
                Lifecycle::Aborted,
                &[true, false],
                RunLanding::Stay,
            ),
        ];
        for (workspace, stayed, lifecycle, results, expected) in cases {
            let landed = landing(workspace, stayed, lifecycle, results);
            let landed = match (landed, expected) {
                // Each case's run is a run of its own, with its own identity.
                (RunLanding::FailedTask(task), RunLanding::FailedTask(_)) => {
                    RunLanding::FailedTask(RunTask { run, ..task })
                }
                _ => landed,
            };
            assert_eq!(
                landed,
                expected,
                "a run that ended {lifecycle:?} with {results:?}, pressed on {workspace:?},                  the reader {}",
                if stayed { "still there" } else { "gone" }
            );
        }
    }

    /// A reported failure is toasted with an offer to show its Console line.
    #[test]
    fn a_reported_failure_offers_its_console_line() {
        use rspice_app_workbench::ui::widgets::{NotificationAction, ToastKind};

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        app.state
            .report_failure("Project save failed", "The disk is full.");
        app.state.drain_notices(&ctx);

        let line = app
            .state
            .model
            .log_buffer
            .entries()
            .last()
            .expect("the failure is in the Console");
        assert_eq!(line.severity, LogSeverity::Error);
        assert_eq!(line.message, "Project save failed: The disk is full.");
        let line = line.id;
        let activity = app.state.workbench.toasts.queued();
        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].title(), "Project save failed");
        assert_eq!(activity[0].kind(), ToastKind::Error);
        assert_eq!(
            activity[0].action(),
            Some(NotificationAction::ShowInConsole { log_id: line })
        );
    }

    /// A failure reported outside the shell's frame, by a save or the
    /// autosave, is on screen in the next frame the shell draws, once.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_failure_reported_before_the_frame_is_toasted_in_it_once() {
        let ctx = Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        app.state
            .report_failure("Project save failed", "The disk is full.");

        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1_440.0, 900.0),
                )),
                ..Default::default()
            },
            |ui| show(ui, &mut app),
        );

        let labels: Vec<String> = output
            .platform_output
            .accesskit_update
            .map(|update| {
                update
                    .nodes
                    .iter()
                    .filter_map(|(_, node)| node.label().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        // The toast's own control: the Console's copy of the line is drawn too.
        assert!(
            labels
                .iter()
                .any(|label| label == "Dismiss Project save failed"),
            "the toast is drawn in this frame: {labels:?}"
        );
        assert_eq!(app.state.workbench.toasts.queued().len(), 1);
        assert!(app.state.model.notices.is_empty());
    }

    /// A completion is announced on the transition into a terminal lifecycle,
    /// not on the terminal state itself. Opening a project whose history
    /// already holds a finished run must not claim one just completed — and
    /// the notice that is raised has to carry the dataset it announces.
    ///
    /// A failure that finished an analysis first "completed with errors", as
    /// the run's end line in the Console says. The reader's own Stop is not
    /// announced at all: the Console and the status bar already say it.
    #[test]
    fn run_outcome_notices_distinguish_failure_and_interruption_and_leave_a_stop_unannounced() {
        use rspice_app_state::diagnostics::LogAnchor;
        use rspice_app_state::state::{
            AnalysisResult, AnalysisType, SimulationRunLifecycle as Lifecycle,
        };
        use rspice_app_workbench::ui::widgets::{NotificationAction, ToastKind};

        for retained in [false, true] {
            let ctx = Context::default();
            let mut app = RSpiceApp::test_instance();
            let run = app.state.model.simulation.start_run();
            if retained {
                run.add_analysis(AnalysisResult::new(1, AnalysisType::Transient, "partial"));
            }
            run.lifecycle = Lifecycle::Running;
            announce_run_completion(&ctx, &mut app);
            app.state.model.simulation.retained.runs[0].success = false;
            app.state.model.simulation.retained.runs[0]
                .finish_lifecycle(Lifecycle::Aborted)
                .unwrap();
            announce_run_completion(&ctx, &mut app);
            assert!(
                app.state.workbench.toasts.queued().is_empty(),
                "a run the reader stopped is not news to them"
            );
        }

        let mut observed = Vec::new();
        let mut expected = Vec::new();
        for retained in [false, true] {
            for (lifecycle, title, kind) in [
                (
                    Lifecycle::Failed,
                    if retained {
                        "Run 1 completed with errors"
                    } else {
                        "Run 1 failed"
                    },
                    ToastKind::Error,
                ),
                (Lifecycle::Interrupted, "Run 1 interrupted", ToastKind::Warn),
            ] {
                let ctx = Context::default();
                let mut app = RSpiceApp::test_instance();
                let run = app.state.model.simulation.start_run();
                if retained {
                    run.add_analysis(AnalysisResult::new(1, AnalysisType::Transient, "partial"));
                }
                run.lifecycle = Lifecycle::Running;
                announce_run_completion(&ctx, &mut app);
                app.state.model.simulation.retained.runs[0].success = false;
                app.state.model.simulation.retained.runs[0]
                    .finish_lifecycle(lifecycle)
                    .unwrap();
                // The line the run writes in the session's log as it ends.
                let end_line = app.state.model.log_buffer.log_anchored(
                    LogSeverity::Error,
                    LogSource::Run,
                    title,
                    Some(LogAnchor::ResultRun { run_sequence: 1 }),
                );
                announce_run_completion(&ctx, &mut app);
                announce_run_completion(&ctx, &mut app);
                let activity = app.state.workbench.toasts.queued();
                assert_eq!(activity.len(), 1, "one terminal transition, one notice");
                observed.push((activity[0].title().to_owned(), activity[0].kind()));
                expected.push((title.to_owned(), kind));
                // One offer per notice. A retained dataset is the better
                // destination; without one, only a failure has an account
                // worth reading, and it starts at the run's line in the
                // session's log.
                let offer = if retained {
                    Some(NotificationAction::OpenRunInResults { run_sequence: 1 })
                } else {
                    matches!(lifecycle, Lifecycle::Failed)
                        .then_some(NotificationAction::ShowInConsole { log_id: end_line })
                };
                assert_eq!(activity[0].action(), offer);
            }
        }
        assert_eq!(observed, expected);
    }

    #[test]
    fn a_run_is_announced_when_it_finishes_and_offers_the_dataset_it_made() {
        use rspice_app_state::state::{AnalysisResult, AnalysisType, SimulationRunLifecycle};
        use rspice_app_workbench::ui::widgets::{NotificationAction, ToastKind};

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        app.state
            .model
            .simulation
            .start_run()
            .add_analysis(AnalysisResult::new(1, AnalysisType::Transient, "tran"));
        app.state.model.simulation.retained.runs[0].lifecycle = SimulationRunLifecycle::Completed;
        app.state.model.simulation.retained.runs[0].success = true;

        announce_run_completion(&ctx, &mut app);
        assert!(
            app.state.workbench.toasts.queued().is_empty(),
            "a run that was already finished when first seen did not just complete"
        );

        app.state.model.simulation.retained.runs[0].lifecycle = SimulationRunLifecycle::Running;
        announce_run_completion(&ctx, &mut app);
        assert!(app.state.workbench.toasts.queued().is_empty());

        app.state.model.simulation.retained.runs[0].lifecycle = SimulationRunLifecycle::Completed;
        announce_run_completion(&ctx, &mut app);
        let activity = app.state.workbench.toasts.queued();
        assert_eq!(
            activity.len(),
            1,
            "the transition raises exactly one notice"
        );
        assert_eq!(activity[0].title(), "Run 1 complete");
        assert_eq!(
            activity[0].message(),
            "1 analysis saved \u{b7} 0 s",
            "one analysis is an analysis, not an \"analys\"; a run with no plan names none"
        );
        assert_eq!(activity[0].kind(), ToastKind::Success);
        assert_eq!(
            activity[0].action(),
            Some(NotificationAction::OpenRunInResults { run_sequence: 1 }),
            "and it offers the dataset the run produced"
        );

        announce_run_completion(&ctx, &mut app);
        assert_eq!(
            app.state.workbench.toasts.queued().len(),
            1,
            "a terminal run is not announced again on every later frame"
        );
    }

    /// A run that retained nothing is still reported, but never with a way
    /// into Results: an offer that arrived at an empty dataset would be worse
    /// than none. A failure's account of itself is in the Console, so that is
    /// the one place it offers to go.
    #[test]
    fn a_run_that_retained_nothing_never_offers_its_dataset() {
        use rspice_app_state::diagnostics::{LogAnchor, LogSeverity};
        use rspice_app_state::state::SimulationRunLifecycle;

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        app.state.model.simulation.start_run();
        app.state.model.simulation.retained.runs[0].lifecycle = SimulationRunLifecycle::Running;
        announce_run_completion(&ctx, &mut app);
        app.state.model.simulation.retained.runs[0].lifecycle = SimulationRunLifecycle::Failed;
        app.state.model.simulation.retained.runs[0].success = false;
        // Exactly what `finish_simulation_batch` leaves behind for a run that
        // sealed with nothing retained.
        let end_line = app.state.model.log_buffer.log_anchored(
            LogSeverity::Error,
            LogSource::Run,
            "Simulation completed with errors",
            Some(LogAnchor::ResultRun { run_sequence: 1 }),
        );

        announce_run_completion(&ctx, &mut app);

        let activity = app.state.workbench.toasts.queued();
        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].title(), "Run 1 failed");
        assert_eq!(
            activity[0].action(),
            Some(
                rspice_app_workbench::ui::widgets::NotificationAction::ShowInConsole {
                    log_id: end_line
                }
            ),
            "nothing was retained, so Results is not offered; the failure's account starts at \
             the run's line in the Console, so that line is"
        );
    }

    /// A receipt naming `plan_id`, as a run prepared from that plan carries.
    fn plan_receipt(
        plan_id: rspice_app_state::product::SimulationPlanId,
    ) -> rspice_app_state::state::PreparedRunReceipt {
        limited_receipt(plan_id, &[])
    }

    /// The receipt of a run of `plan_id` that asks for at least 10 of each
    /// of `measurements`.
    fn limited_receipt(
        plan_id: rspice_app_state::product::SimulationPlanId,
        measurements: &[&str],
    ) -> rspice_app_state::state::PreparedRunReceipt {
        use rspice_app_state::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
        use rspice_app_state::state::{PreparedRunTaskReceipt, PreparedSourceCheckReceipt};

        rspice_app_state::state::PreparedRunReceipt::new(
            rspice_app_state::state::PreparedRunReceiptInput {
                source_domain: rspice_app_state::state::AnalysisResultSourceDomain::SimulationPlan,
                simulation_plan_id: Some(plan_id),
                project_revision: ObjectRevision::INITIAL,
                prepared_snapshot_digest: ContentDigest::from_bytes([1; 32]),
                source_content_digest: ContentDigest::from_bytes([2; 32]),
                source_check_receipt: PreparedSourceCheckReceipt::SchematicDrc(
                    ContentDigest::from_bytes([3; 32]),
                ),
                project_model_sources: Vec::new(),
                specifications: measurements
                    .iter()
                    .map(|measurement| {
                        rspice_app_state::state::PreparedSpecification::new(
                            rspice_app_state::state::SpecEntry {
                                measurement: (*measurement).to_owned(),
                                expression: format!("param='{measurement}'"),
                                min: Some(10.0),
                                max: None,
                                unit: "dB".to_owned(),
                                scope: rspice_app_state::state::SpecPointScope::AllPoints,
                            },
                        )
                        .expect("a limit")
                    })
                    .collect(),
                specification_policy: rspice_app_state::state::PreparedSpecificationPolicy::default(
                ),
                tasks: vec![
                    PreparedRunTaskReceipt::new(
                        AnalysisInstanceId::new(),
                        ObjectRevision::INITIAL,
                        Vec::new(),
                        0,
                        ContentDigest::from_bytes([4; 32]),
                    )
                    .expect("task receipt"),
                ],
            },
        )
        .expect("plan receipt")
    }

    /// One line in a run's own log.
    fn run_log_line(
        severity: LogSeverity,
        message: &str,
    ) -> rspice_vocabulary::run_log::RunLogLine {
        rspice_vocabulary::run_log::RunLogLine {
            unix_ms: 0,
            severity,
            source: LogSource::Run,
            message: message.to_owned(),
        }
    }

    /// Every run seen running is announced when it ends, not just the
    /// newest. A campaign starts its next run in the update that finishes
    /// the last, so the newest run had always moved on by the time a frame
    /// looked, and only the final run of a sequence was ever announced.
    #[test]
    fn every_run_seen_running_is_announced_not_only_the_newest() {
        use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        app.state.model.simulation.start_run().lifecycle = Lifecycle::Running;
        announce_run_completion(&ctx, &mut app);

        // One update: the first run fails and the second starts.
        let first = app.state.model.simulation.retained.runs[0].id;
        app.state.model.simulation.retained.runs[0].lifecycle = Lifecycle::Failed;
        app.state.model.simulation.start_run().lifecycle = Lifecycle::Running;
        announce_run_completion(&ctx, &mut app);
        let titles = |app: &RSpiceApp| {
            app.state
                .workbench
                .toasts
                .queued()
                .iter()
                .map(|record| record.title().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(titles(&app), [format!("Run {first} failed")]);

        let second = app.state.model.simulation.retained.runs[0].id;
        app.state.model.simulation.retained.runs[0].lifecycle = Lifecycle::Completed;
        announce_run_completion(&ctx, &mut app);
        announce_run_completion(&ctx, &mut app);
        assert_eq!(
            titles(&app),
            [
                format!("Run {first} failed"),
                format!("Run {second} complete")
            ],
            "each run once, in the order they ended"
        );
    }

    /// The end of a test's run takes back what is still said of the earlier
    /// runs of that test, though it is not said itself where the reader has
    /// Results in front; another test's notice stays, and a run the reader
    /// stopped answers nothing.
    #[test]
    fn a_newer_run_of_a_test_takes_the_notices_of_its_earlier_runs_away() {
        use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        let mut test = |name: &str| {
            let setup = &mut app.state.model.sim_setup;
            setup.create_plan(name).expect("a plan to run")
        };
        let (gain, noise) = (test("Gain"), test("Noise"));
        let mut run = |plan, ending| {
            let simulation = &mut app.state.model.simulation;
            simulation
                .start_prepared_run(plan_receipt(plan))
                .expect("a prepared run")
                .lifecycle = Lifecycle::Running;
            announce_run_completion(&ctx, &mut app);
            app.state.model.simulation.retained.runs[0].lifecycle = ending;
            announce_run_completion(&ctx, &mut app);
            let raised = app.state.workbench.toasts.queued().iter();
            raised
                .map(|toast| toast.title().to_owned())
                .collect::<Vec<_>>()
        };

        run(gain, Lifecycle::Failed);
        assert_eq!(
            run(noise, Lifecycle::Failed),
            ["Run 1 failed", "Run 2 failed"]
        );
        assert_eq!(
            run(gain, Lifecycle::Aborted),
            ["Run 1 failed", "Run 2 failed"]
        );
        assert_eq!(
            run(gain, Lifecycle::Failed),
            ["Run 2 failed", "Run 4 failed"]
        );
        assert_eq!(
            run(gain, Lifecycle::Completed),
            ["Run 2 failed", "Run 5 complete"]
        );
        run(gain, Lifecycle::Failed);
        app.state.workbench.workspace = Workspace::Results;
        let simulation = &mut app.state.model.simulation;
        simulation
            .start_prepared_run(plan_receipt(gain))
            .expect("a prepared run")
            .lifecycle = Lifecycle::Running;
        announce_run_completion(&ctx, &mut app);
        app.state.model.simulation.retained.runs[0].lifecycle = Lifecycle::Completed;
        announce_run_completion(&ctx, &mut app);
        let raised = app.state.workbench.toasts.queued();
        assert_eq!(raised.len(), 1, "{raised:?}");
        assert_eq!(raised[0].title(), "Run 2 failed");
    }

    /// A run that opens and ends between two frames was never seen running
    /// by the frame, but it was seen by the controller that opened it.
    #[test]
    fn a_run_that_ends_before_any_frame_sees_it_is_still_announced() {
        use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        let run = app.state.model.simulation.start_run();
        run.lifecycle = Lifecycle::Completed;
        let run_id = run.run_id;
        app.state.runs.run_watch.run_started(run_id);

        announce_run_completion(&ctx, &mut app);

        let activity = app.state.workbench.toasts.queued();
        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].title(), "Run 1 complete");
    }

    /// A run a full results storage stopped kept what it wrote, so it
    /// completed, but it is not a clean completion: the notice is an error
    /// that says where it stopped and what it kept.
    #[test]
    fn a_run_a_full_results_storage_stopped_is_announced_as_stopped() {
        use rspice_app_state::state::{ResultsStorageStop, SimulationRunLifecycle as Lifecycle};
        use rspice_app_workbench::ui::widgets::ToastKind;

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        let run = app.state.model.simulation.start_run();
        run.stop_on_results_storage(ResultsStorageStop {
            analysis: "Transient".to_owned(),
            at: Some(2.31e-3),
            rows: 2_310_004,
            bytes: 1 << 30,
            free: Some(84 << 20),
            folder: "/Volumes/X/rspice-results/7-1-0".to_owned(),
            budget: None,
            refused: None,
        });
        run.lifecycle = Lifecycle::Completed;
        let run_id = run.run_id;
        app.state.runs.run_watch.run_started(run_id);

        announce_run_completion(&ctx, &mut app);

        let activity = app.state.workbench.toasts.queued();
        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].title(), "Run 1 stopped: results storage full");
        assert_eq!(activity[0].kind(), ToastKind::Error);
        assert_eq!(
            activity[0].message(),
            "Stopped at t = 2.31ms: the volume holding /Volumes/X/rspice-results/7-1-0 \
             filled; 2,310,004 points kept (1 GiB), 84 MiB free"
        );
    }

    /// A run the store had no room to begin keeps none of its results: the
    /// notice says they are not kept, not that the run stopped somewhere.
    #[test]
    fn a_run_the_full_store_kept_none_of_is_announced_as_not_kept() {
        use rspice_app_state::state::{ResultsStorageStop, SimulationRunLifecycle as Lifecycle};

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        let run = app.state.model.simulation.start_run();
        run.stop_on_results_storage(ResultsStorageStop {
            analysis: "Transient".to_owned(),
            at: None,
            rows: 0,
            bytes: 0,
            free: Some(84 << 20),
            folder: "/Volumes/X/rspice-results/7-1-0".to_owned(),
            budget: None,
            refused: None,
        });
        run.lifecycle = Lifecycle::Completed;
        let run_id = run.run_id;
        app.state.runs.run_watch.run_started(run_id);

        announce_run_completion(&ctx, &mut app);

        let activity = app.state.workbench.toasts.queued();
        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].title(), "Run 1 results not kept: storage full");
        assert_eq!(
            activity[0].message(),
            "Not kept: the volume holding /Volumes/X/rspice-results/7-1-0 filled; \
             0 points kept, 84 MiB free"
        );
    }

    /// A browser refuses a run's results a moment after the run ended: the
    /// notice that it is complete, its analyses saved, gives way to one that
    /// says they are not kept.
    #[test]
    fn a_run_whose_results_are_refused_after_it_ended_says_so_instead() {
        use rspice_app_state::state::{ResultsStorageStop, SimulationRunLifecycle as Lifecycle};

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        let run = app.state.model.simulation.start_run();
        run.facts = Some(rspice_results::run_facts::RunFacts {
            deck: "filter.cir".to_owned(),
            ..Default::default()
        });
        run.lifecycle = Lifecycle::Completed;
        let run_id = run.run_id;
        app.state.runs.run_watch.run_started(run_id);
        announce_run_completion(&ctx, &mut app);
        let titles = |app: &RSpiceApp| -> Vec<String> {
            (app.state.workbench.toasts.queued().iter())
                .map(|toast| toast.title().to_owned())
                .collect()
        };
        assert_eq!(titles(&app), ["Run 1 complete"]);

        let run = &mut app.state.model.simulation.retained.runs[0];
        run.stop_on_results_storage(ResultsStorageStop {
            analysis: "Transient".to_owned(),
            at: None,
            rows: 0,
            bytes: 0,
            free: None,
            folder: "this browser's storage for RSpice".to_owned(),
            budget: None,
            refused: None,
        });
        app.state.runs.run_watch.outcome_changed(run_id);
        announce_run_completion(&ctx, &mut app);
        assert_eq!(titles(&app), ["Run 1 results not kept: storage full"]);

        announce_run_completion(&ctx, &mut app);
        assert_eq!(titles(&app).len(), 1, "it is said once");

        // The browser refuses the results of a run that came with the project
        // too, as it is opened: that run did not just finish.
        let older = app.state.model.simulation.start_run();
        older.lifecycle = Lifecycle::Completed;
        let older = older.run_id;
        app.state.runs.run_watch.outcome_changed(older);
        announce_run_completion(&ctx, &mut app);
        assert_eq!(titles(&app), ["Run 1 results not kept: storage full"]);
    }

    /// A completion with warnings is not a clean one. Its count is the run
    /// log's, so the notice and the run's end line in the Console agree.
    #[test]
    fn a_run_that_completed_with_warnings_says_so() {
        use rspice_app_state::state::{
            AnalysisResult, AnalysisType, SimulationRunLifecycle as Lifecycle,
        };
        use rspice_app_workbench::ui::widgets::ToastKind;

        for (warnings, title) in [
            (1, "Run 1 complete with 1 warning"),
            (3, "Run 1 complete with 3 warnings"),
        ] {
            let ctx = Context::default();
            let mut app = RSpiceApp::test_instance();
            let run = app.state.model.simulation.start_run();
            run.add_analysis(AnalysisResult::new(1, AnalysisType::Transient, "tran"));
            run.lifecycle = Lifecycle::Running;
            announce_run_completion(&ctx, &mut app);
            let run = &mut app.state.model.simulation.retained.runs[0];
            for _ in 0..warnings {
                run.log
                    .push(run_log_line(LogSeverity::Warning, "gmin stepping was used"));
            }
            run.log
                .push(run_log_line(LogSeverity::Info, "Run 1 completed"));
            run.lifecycle = Lifecycle::Completed;

            announce_run_completion(&ctx, &mut app);

            let activity = app.state.workbench.toasts.queued();
            assert_eq!(activity.len(), 1);
            assert_eq!(activity[0].title(), title);
            assert_eq!(activity[0].kind(), ToastKind::Warn);
        }
    }

    /// The detail names the plan the run was prepared from, what it saved,
    /// and how long it took, in the run log's own format. A run that finished
    /// some analyses and failed others completed with errors, as its end
    /// line in the Console says, and still offers what it saved.
    #[test]
    fn a_partly_failed_run_names_its_plan_and_what_it_saved() {
        use rspice_app_state::state::{
            AnalysisResult, AnalysisType, SimulationRunLifecycle as Lifecycle,
        };
        use rspice_app_workbench::ui::widgets::{NotificationAction, ToastKind};

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        let plan_id = app
            .state
            .model
            .sim_setup
            .create_plan("Nightly AC")
            .expect("a plan to run");
        let run = app
            .state
            .model
            .simulation
            .start_prepared_run(plan_receipt(plan_id))
            .expect("a prepared run");
        run.add_analysis(AnalysisResult::new(1, AnalysisType::Ac, "ac"));
        run.add_analysis(AnalysisResult::failed(
            2,
            AnalysisType::Transient,
            "tran",
            "timestep too small",
        ));
        run.lifecycle = Lifecycle::Running;
        announce_run_completion(&ctx, &mut app);
        let run = &mut app.state.model.simulation.retained.runs[0];
        run.lifecycle = Lifecycle::Failed;
        run.elapsed_time = 12.4;

        announce_run_completion(&ctx, &mut app);

        let activity = app.state.workbench.toasts.queued();
        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].title(), "Run 1 completed with errors");
        assert_eq!(activity[0].kind(), ToastKind::Error);
        assert_eq!(
            activity[0].message(),
            "Nightly AC \u{b7} 2 analyses saved \u{b7} 12.40 s"
        );
        assert_eq!(
            activity[0].action(),
            Some(NotificationAction::OpenRunInResults { run_sequence: 1 })
        );
    }

    /// A run some of whose tasks ran again in it says what ran again and
    /// what that took, not the whole run's results; a run of some tasks
    /// alone is named by its own name rather than its test's.
    #[test]
    fn a_rerun_says_what_ran_again_and_a_named_run_is_named_by_its_name() {
        use rspice_app_state::state::{
            AnalysisResult, AnalysisType, SimulationRunLifecycle as Lifecycle,
        };

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        let plan_id = app
            .state
            .model
            .sim_setup
            .create_plan("Nightly AC")
            .expect("a plan to run");
        let run = app
            .state
            .model
            .simulation
            .start_prepared_run(plan_receipt(plan_id))
            .expect("a prepared run");
        for index in 1..=42 {
            run.add_analysis(AnalysisResult::new(index, AnalysisType::Ac, "ac"));
        }
        run.lifecycle = Lifecycle::Running;
        announce_run_completion(&ctx, &mut app);
        let run = &mut app.state.model.simulation.retained.runs[0];
        run.lifecycle = Lifecycle::Completed;
        run.elapsed_time = 1.55;
        run.reruns.push(rspice_results::run::RunRerun {
            started: 100.0,
            ended: 100.046,
            tasks: vec![rspice_app_state::product::AnalysisInstanceId::new()],
        });
        announce_run_completion(&ctx, &mut app);

        let activity = app.state.workbench.toasts.queued();
        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].title(), "Run 1 complete");
        assert_eq!(activity[0].message(), "1 point run again \u{b7} 0.046 s");

        let run = app
            .state
            .model
            .simulation
            .start_prepared_run(plan_receipt(plan_id))
            .expect("a prepared run");
        run.add_analysis(AnalysisResult::new(1, AnalysisType::Ac, "ac"));
        run.rename("Run 2 \u{b7} Rerun of Run 1: TT, 27 \u{b0}C, r = 1k");
        run.lifecycle = Lifecycle::Running;
        announce_run_completion(&ctx, &mut app);
        let run = &mut app.state.model.simulation.retained.runs[0];
        run.lifecycle = Lifecycle::Completed;
        run.elapsed_time = 0.068;
        announce_run_completion(&ctx, &mut app);

        let activity = app.state.workbench.toasts.queued();
        let named = activity
            .iter()
            .find(|toast| toast.title() == "Run 2 complete")
            .expect("the named run is announced");
        assert_eq!(
            named.message(),
            "Rerun of Run 1: TT, 27 \u{b0}C, r = 1k \u{b7} 1 analysis saved \u{b7} 0.068 s"
        );
    }

    /// A run that failed outright says why in the words its end line quotes:
    /// the first error it wrote about itself, not the end line.
    #[test]
    fn a_failed_run_quotes_its_first_failure() {
        use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        app.state.model.simulation.start_run().lifecycle = Lifecycle::Running;
        announce_run_completion(&ctx, &mut app);
        let run = &mut app.state.model.simulation.retained.runs[0];
        run.log.push(run_log_line(
            LogSeverity::Error,
            "Transient: timestep too small at 1.2 us",
        ));
        run.log
            .push(run_log_line(LogSeverity::Error, "A later error"));
        run.log.push(run_log_line(
            LogSeverity::Error,
            "Run 1 failed after 0.31 s: Transient: timestep too small at 1.2 us",
        ));
        run.lifecycle = Lifecycle::Failed;

        announce_run_completion(&ctx, &mut app);

        let activity = app.state.workbench.toasts.queued();
        assert_eq!(activity[0].title(), "Run 1 failed");
        assert_eq!(
            activity[0].message(),
            "Transient: timestep too small at 1.2 us"
        );

        // With nothing but its end line, a run's failure has no account of
        // its own, and the detail says what it left instead.
        let mut app = RSpiceApp::test_instance();
        app.state.model.simulation.start_run().lifecycle = Lifecycle::Running;
        announce_run_completion(&ctx, &mut app);
        let run = &mut app.state.model.simulation.retained.runs[0];
        run.log.push(run_log_line(
            LogSeverity::Error,
            "Run 1 failed after 0.31 s",
        ));
        run.lifecycle = Lifecycle::Failed;
        announce_run_completion(&ctx, &mut app);
        assert_eq!(
            app.state.workbench.toasts.queued()[0].message(),
            NOTHING_RETAINED
        );
    }

    /// The enabled tests are announced by what the reader has to act on: a
    /// test that failed, as it fails, and the tests' end. A test that
    /// finished cleanly is counted in the summary and raises nothing of its
    /// own, so the failure is not buried among a column of successes.
    #[test]
    fn two_enabled_tests_announce_the_failed_one_and_their_end() {
        use rspice_app_runs::simulation::controller::prepared_run::CampaignOutcome;
        use rspice_app_state::diagnostics::LogAnchor;
        use rspice_app_state::state::{
            SimulationCampaignMembership, SimulationRunLifecycle as Lifecycle,
        };
        use rspice_app_workbench::ui::widgets::{NotificationAction, ToastKind};

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        let campaign = rspice_app_state::product::SimulationCampaignId::new();
        let bias = app
            .state
            .model
            .sim_setup
            .create_plan("Bias")
            .expect("a plan");
        let sweep = app
            .state
            .model
            .sim_setup
            .create_plan("Sweep")
            .expect("a plan");
        let start_member = |simulation: &mut rspice_app_state::state::SimulationState,
                            plan: rspice_app_state::product::SimulationPlanId,
                            index: u32|
         -> u64 {
            let run = simulation
                .start_prepared_run(plan_receipt(plan))
                .expect("a member run");
            run.set_campaign_membership(
                SimulationCampaignMembership::new(campaign, index, 2).expect("a membership"),
            )
            .expect("the run joins the campaign");
            run.lifecycle = Lifecycle::Running;
            run.id
        };
        let first = start_member(&mut app.state.model.simulation, bias, 1);
        announce_run_completion(&ctx, &mut app);

        // One update: the first member fails and the second starts.
        let run = app
            .state
            .model
            .simulation
            .retained
            .run_by_sequence_mut(first)
            .expect("the first member");
        run.log.push(run_log_line(
            LogSeverity::Error,
            "Operating point: no convergence",
        ));
        run.lifecycle = Lifecycle::Failed;
        let end_line = app.state.model.log_buffer.log_anchored(
            LogSeverity::Error,
            LogSource::Run,
            "Run 1 failed after 0.20 s: Operating point: no convergence",
            Some(LogAnchor::ResultRun {
                run_sequence: first,
            }),
        );
        let second = start_member(&mut app.state.model.simulation, sweep, 2);
        announce_run_completion(&ctx, &mut app);

        let activity = app.state.workbench.toasts.queued();
        assert_eq!(activity.len(), 1, "the failed member, as it fails");
        assert_eq!(activity[0].title(), "Bias failed");
        assert_eq!(activity[0].kind(), ToastKind::Error);
        assert_eq!(
            activity[0].message(),
            format!("Run {first} failed \u{b7} Operating point: no convergence")
        );
        assert_eq!(
            activity[0].action(),
            Some(NotificationAction::ShowInConsole { log_id: end_line }),
            "the run's own offer"
        );

        // The second member finishes cleanly, which ends the campaign.
        app.state
            .model
            .simulation
            .retained
            .run_by_sequence_mut(second)
            .expect("the second member")
            .lifecycle = Lifecycle::Completed;
        let summary = app.state.model.log_buffer.log(
            LogSeverity::Error,
            LogSource::Run,
            "Enabled tests finished with errors: 1 completed, 1 failed",
        );
        app.state
            .runs
            .run_watch
            .campaign_outcome(CampaignOutcome::Finished {
                completed: 1,
                failed: 1,
                skipped: 0,
                unmet: Vec::new(),
                elapsed_seconds: 42.5,
                log_id: summary,
            });
        announce_run_completion(&ctx, &mut app);
        announce_run_completion(&ctx, &mut app);

        let activity = app.state.workbench.toasts.queued();
        assert_eq!(
            activity.len(),
            2,
            "the clean member raises nothing of its own: {:?}",
            activity
                .iter()
                .map(|record| record.title())
                .collect::<Vec<_>>()
        );
        assert_eq!(activity[1].title(), "Enabled tests finished");
        assert_eq!(activity[1].kind(), ToastKind::Error, "a test failed");
        assert_eq!(
            activity[1].message(),
            "1 completed, 1 failed \u{b7} 42.50 s"
        );
        assert_eq!(
            activity[1].action(),
            Some(NotificationAction::ShowInConsole { log_id: summary })
        );

        // Tests nothing failed in finished as a success.
        app.state
            .runs
            .run_watch
            .campaign_outcome(CampaignOutcome::Finished {
                completed: 2,
                failed: 0,
                skipped: 0,
                unmet: Vec::new(),
                elapsed_seconds: 40.0,
                log_id: summary,
            });
        announce_run_completion(&ctx, &mut app);
        assert_eq!(
            app.state
                .workbench
                .toasts
                .queued()
                .last()
                .map(|toast| toast.kind()),
            Some(ToastKind::Success)
        );

        // A test skipped is not a success, and the summary counts it.
        app.state
            .runs
            .run_watch
            .campaign_outcome(CampaignOutcome::Finished {
                completed: 2,
                failed: 0,
                skipped: 1,
                unmet: Vec::new(),
                elapsed_seconds: 40.0,
                log_id: summary,
            });
        announce_run_completion(&ctx, &mut app);
        let newest = app
            .state
            .workbench
            .toasts
            .queued()
            .last()
            .expect("a notice");
        assert_eq!(newest.kind(), ToastKind::Error);
        assert_eq!(
            newest.message(),
            "2 completed, 0 failed, 1 skipped \u{b7} 40.00 s"
        );
    }

    /// A run that simulated without an error and does not meet a limit of its
    /// test is not announced as a success, and its notice opens Verify on it,
    /// with its test open; the enabled tests say how many of them do not, and
    /// which, and lead to the first. The status bar says both as well.
    #[test]
    fn a_run_that_does_not_meet_its_limits_is_not_announced_as_a_success() {
        use rspice_app_runs::simulation::controller::UnmetTest;
        use rspice_app_runs::simulation::controller::prepared_run::CampaignOutcome;
        use rspice_app_state::state::{
            SimulationCampaignMembership, SimulationRunLifecycle as Lifecycle,
        };
        use rspice_app_state::workbench::workspace::Workspace;
        use rspice_app_workbench::ui::widgets::{NotificationAction, ToastKind};

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        let open = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("the open test")
            .id();
        let bias = app.state.model.add_test("Bias").expect("a second test");
        let start = |app: &mut RSpiceApp, plan, limits: &[&str]| {
            let run = app
                .state
                .model
                .simulation
                .start_prepared_run(limited_receipt(plan, limits))
                .expect("a run");
            run.lifecycle = Lifecycle::Running;
            run.id
        };
        let end = |app: &mut RSpiceApp, run: u64| {
            app.state
                .model
                .simulation
                .retained
                .run_by_sequence_mut(run)
                .expect("the run")
                .finish_lifecycle(Lifecycle::Completed)
                .expect("it ends");
        };
        let newest = |app: &RSpiceApp| {
            let queued = app.state.workbench.toasts.queued();
            let toast = queued.last().expect("a notice");
            (
                toast.kind(),
                toast.title().to_owned(),
                toast.message().to_owned(),
                toast.action(),
            )
        };

        // It has no result, so neither of its two limits is met.
        let run = start(&mut app, open, &["gain", "bandwidth"]);
        announce_run_completion(&ctx, &mut app);
        end(&mut app, run);
        announce_run_completion(&ctx, &mut app);
        let (kind, title, detail, action) = newest(&app);
        assert_eq!(kind, ToastKind::Error);
        assert_eq!(title, format!("Run {run}: both specifications fail"));
        assert_eq!(
            detail,
            "gain was not measured: nothing in the run answered it.\n\
             bandwidth was not measured: nothing in the run answered it."
        );
        assert_eq!(
            action,
            Some(NotificationAction::OpenRunInVerify { run_sequence: run })
        );

        // The notice opens Verify on the run and opens the run's test.
        assert_eq!(
            app.state
                .model
                .sim_setup
                .stable_analysis_plan()
                .unwrap()
                .id(),
            bias,
            "the test added last is open"
        );
        rspice_app_results::workbench::results::ResultsFeature::perform_notification_action(
            &mut crate::workbench::features::cx(&mut app),
            action.expect("the offer"),
        );
        app.after_contribution();
        assert_eq!(app.state.workbench.workspace, Workspace::Verify);
        assert_eq!(
            app.state.simulate.selected_specification.as_deref(),
            Some("gain"),
            "at the first specification that fails"
        );
        assert_eq!(
            app.state
                .model
                .sim_setup
                .stable_analysis_plan()
                .unwrap()
                .id(),
            open
        );
        assert_eq!(
            app.state.model.simulation.active_run().map(|run| run.id),
            Some(run)
        );

        // Two enabled tests, of which the first does not meet its limit.
        let campaign = rspice_app_state::product::SimulationCampaignId::new();
        let member = |app: &mut RSpiceApp, plan, limits: &[&str], index| {
            let run = start(app, plan, limits);
            app.state
                .model
                .simulation
                .retained
                .run_by_sequence_mut(run)
                .expect("the run")
                .set_campaign_membership(
                    SimulationCampaignMembership::new(campaign, index, 2).expect("a place"),
                )
                .expect("it joins the tests");
            announce_run_completion(&ctx, app);
            end(app, run);
            announce_run_completion(&ctx, app);
            run
        };
        let first = member(&mut app, open, &["gain"], 1);
        member(&mut app, bias, &[], 2);
        app.state
            .runs
            .run_watch
            .campaign_outcome(CampaignOutcome::Finished {
                completed: 2,
                failed: 0,
                skipped: 0,
                unmet: vec![UnmetTest {
                    test: "Default test".to_owned(),
                    run_sequence: first,
                    fails: true,
                    shortfalls: vec!["gain is 38 dB. It must be at least 40 dB.".to_owned()],
                }],
                elapsed_seconds: 40.0,
                log_id: 0,
            });
        announce_run_completion(&ctx, &mut app);
        assert_eq!(
            newest(&app),
            (
                ToastKind::Error,
                "1 of 2 tests does not meet its specifications".to_owned(),
                "Default test: gain is 38 dB. It must be at least 40 dB.".to_owned(),
                Some(NotificationAction::OpenRunInVerify {
                    run_sequence: first
                }),
            )
        );
        assert_eq!(
            crate::workbench::shell_host::last_run_words(&app),
            Some((
                first,
                "1 of 2 tests does not meet its specifications".to_owned()
            ))
        );

        // A test that was cut short of deciding a limit has not failed it.
        app.state
            .runs
            .run_watch
            .campaign_outcome(CampaignOutcome::Finished {
                completed: 2,
                failed: 0,
                skipped: 0,
                unmet: vec![UnmetTest {
                    test: "Default test".to_owned(),
                    run_sequence: first,
                    fails: false,
                    shortfalls: vec!["gain is not decided: the transient stopped.".to_owned()],
                }],
                elapsed_seconds: 40.0,
                log_id: 0,
            });
        announce_run_completion(&ctx, &mut app);
        let (kind, title, ..) = newest(&app);
        assert_eq!(
            (kind, title.as_str()),
            (ToastKind::Warn, "1 of 2 tests is not decided")
        );
    }

    /// A workflow dialog is drawn over whatever workspace the reader is on:
    /// Compare opens from the tests list, which the navigator draws beside
    /// other workspaces too. The only host that painted such a dialog once
    /// ran inside the Simulate surface, so off it the draft was set and
    /// nothing appeared.
    ///
    /// The assertion is the rendered tree rather than the draft: the draft was
    /// already correct when the defect shipped.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_workflow_dialog_paints_from_a_workspace_that_is_not_simulate() {
        let ctx = Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        app.state.workbench.workspace = Workspace::Design;
        let first = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .unwrap()
            .id();
        let second = app.state.model.add_test("ota_tran").unwrap();
        app.state.simulate.simulation_workflow = Some(
            rspice_app_simulate::workbench::state::SimulationWorkflowDialog::CompareTests(
                rspice_app_simulate::workbench::state::CompareTestsDraft { first, second },
            ),
        );
        assert_ne!(app.state.workbench.workspace, Workspace::Simulate);

        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1_440.0, 900.0),
                )),
                ..Default::default()
            },
            |ctx| {
                crate::workbench::features::render_dialog(
                    &mut app,
                    ctx,
                    rspice_app_workbench::workbench::framework::dialogs::DialogKey(
                        "cloud.account_organization",
                    ),
                );
                rspice_app_simulate::workbench::simulate::SimulateFeature::render_workflow_dialogs(
                    &mut crate::workbench::features::cx(&mut app),
                    ctx,
                );
                app.after_contribution();
            },
        );
        let nodes = output
            .platform_output
            .accesskit_update
            .expect("route overlay accessibility tree")
            .nodes;
        let hosts = nodes
            .iter()
            .filter(|(_, node)| node.label() == Some("Compare tests"))
            .count();
        assert_eq!(
            hosts,
            1,
            "Compare has {hosts} hosts off the Simulate surface; \
             labels: {:?}",
            nodes
                .iter()
                .filter_map(|(_, node)| node.label())
                .collect::<Vec<_>>()
        );
    }

    /// Every accessibility label the toast stack draws this frame.
    #[cfg(not(target_arch = "wasm32"))]
    fn toasts_on_screen(
        ctx: &Context,
        toasts: &mut rspice_app_workbench::ui::widgets::Toasts,
    ) -> Vec<String> {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1_440.0, 900.0),
                )),
                ..Default::default()
            },
            |ctx| {
                toasts.show(ctx, 24.0, false, |_| true);
            },
        );
        output
            .platform_output
            .accesskit_update
            .map(|update| {
                update
                    .nodes
                    .iter()
                    .filter_map(|(_, node)| node.label().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The Task attention setting decides which run and campaign outcomes
    /// raise a toast.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn background_attention_governs_run_toasts() {
        use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;

        for (attention, clean_toasts, failure_toasts) in [
            (BackgroundTaskAttention::BadgeAndNotify, true, true),
            (BackgroundTaskAttention::NotifyOnFailureOnly, false, true),
            (BackgroundTaskAttention::Silent, false, false),
        ] {
            let ctx = Context::default();
            rspice_app_workbench::ui::Theme::default().apply(&ctx);
            ctx.enable_accesskit();
            let mut app = RSpiceApp::test_instance();
            app.state
                .model
                .preferences
                .workspace_mut()
                .set_background_task_attention(attention);
            app.state.model.simulation.start_run().lifecycle = Lifecycle::Running;
            app.state.model.simulation.start_run().lifecycle = Lifecycle::Running;
            announce_run_completion(&ctx, &mut app);
            app.state.model.simulation.retained.runs[1].lifecycle = Lifecycle::Completed;
            app.state.model.simulation.retained.runs[0].lifecycle = Lifecycle::Failed;

            announce_run_completion(&ctx, &mut app);

            let on_screen = toasts_on_screen(&ctx, &mut app.state.workbench.toasts);
            let shows = |title: &str| on_screen.iter().any(|label| label.contains(title));
            assert_eq!(shows("Run 1 complete"), clean_toasts, "{attention:?}");
            assert_eq!(shows("Run 2 failed"), failure_toasts, "{attention:?}");
        }
    }

    /// An outcome asks for attention from outside the window only when it
    /// raised a toast, the main window is not the one in front, and the work
    /// took long enough that the reader may have turned away. A failure asks
    /// urgently; anything else asks plainly. The browser build never asks.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn only_long_work_that_ends_behind_the_readers_back_asks_for_attention() {
        use BackgroundTaskAttention::{BadgeAndNotify, NotifyOnFailureOnly, Silent};
        use egui::UserAttentionType::{Critical, Informational};
        use rspice_app_workbench::ui::widgets::ToastKind::{Error, Success, Warn};

        let cases = [
            (
                (Some(false), 30.0, Success, BadgeAndNotify),
                Some(Informational),
            ),
            (
                (Some(false), 30.0, Warn, BadgeAndNotify),
                Some(Informational),
            ),
            ((Some(false), 30.0, Error, BadgeAndNotify), Some(Critical)),
            ((Some(false), 5.0, Error, BadgeAndNotify), Some(Critical)),
            ((Some(false), 4.9, Error, BadgeAndNotify), None),
            ((Some(false), f64::NAN, Error, BadgeAndNotify), None),
            ((Some(true), 30.0, Error, BadgeAndNotify), None),
            // A host that cannot say is taken to have the reader's eye.
            ((None, 30.0, Error, BadgeAndNotify), None),
            ((Some(false), 30.0, Success, NotifyOnFailureOnly), None),
            (
                (Some(false), 30.0, Warn, NotifyOnFailureOnly),
                Some(Informational),
            ),
            (
                (Some(false), 30.0, Error, NotifyOnFailureOnly),
                Some(Critical),
            ),
            ((Some(false), 30.0, Success, Silent), None),
            ((Some(false), 30.0, Error, Silent), None),
        ];
        for ((focused, elapsed, kind, attention), expected) in cases {
            assert_eq!(
                attention_request(focused, elapsed, kind, attention),
                expected,
                "{focused:?} {elapsed} {kind:?} {attention:?}"
            );
        }
    }

    /// A long run that fails while the reader is in another window marks
    /// RSpice's main window for them, once, and never brings it forward.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_long_failure_behind_the_readers_back_marks_the_main_window() {
        use egui::{UserAttentionType, ViewportCommand, ViewportId, ViewportInfo};
        use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;

        // Nothing reaches the desktop the tests run on.
        struct Unshown;
        impl rspice_app_services::workbench::system_notification::Notifier for Unshown {
            fn post(&self, _title: &str, _body: &str) {}
        }
        let _host = rspice_app_services::workbench::system_notification::stand_in(Unshown);
        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        app.state.model.simulation.start_run().lifecycle = Lifecycle::Running;
        app.state.model.simulation.start_run().lifecycle = Lifecycle::Running;
        announce_run_completion(&ctx, &mut app);
        for run in &mut app.state.model.simulation.retained.runs {
            run.lifecycle = Lifecycle::Failed;
            run.elapsed_time = 90.0;
        }
        let mut input = egui::RawInput::default();
        input.viewports.insert(
            ViewportId::ROOT,
            ViewportInfo {
                focused: Some(false),
                ..Default::default()
            },
        );

        let output = ctx.run_headless(input, |ui| announce_run_completion(ui.ctx(), &mut app));

        let commands = output
            .viewport_output
            .get(&ViewportId::ROOT)
            .map(|viewport| viewport.commands.clone())
            .unwrap_or_default();
        let requests = commands
            .iter()
            .filter(|command| matches!(command, ViewportCommand::RequestUserAttention(_)))
            .collect::<Vec<_>>();
        assert_eq!(
            requests,
            [&ViewportCommand::RequestUserAttention(
                UserAttentionType::Critical
            )],
            "two failures, one request"
        );
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Focus)),
            "the window never takes focus: {commands:?}"
        );
    }

    /// A long run that ends while the reader is in another window is shown
    /// in the host's notification centre with the words its toast says,
    /// once per outcome, and only as the window's mark is: not while the
    /// window is in front, not for work too short to have been waited for,
    /// and only for the outcomes Task attention lets interrupt.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_long_run_ending_behind_the_readers_back_is_posted_to_the_host() {
        use BackgroundTaskAttention::{BadgeAndNotify, NotifyOnFailureOnly, Silent};
        use egui::{ViewportId, ViewportInfo};
        use rspice_app_services::workbench::system_notification::{Notifier, stand_in};
        use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;
        use std::cell::RefCell;
        use std::rc::Rc;

        struct Recorder(Rc<RefCell<Vec<(String, String)>>>);
        impl Notifier for Recorder {
            fn post(&self, title: &str, body: &str) {
                self.0
                    .borrow_mut()
                    .push((title.to_owned(), body.to_owned()));
            }
        }

        let completed = ("Run 2 complete".to_owned(), saved_detail(None, 0, 90.0));
        let failed = ("Run 1 failed".to_owned(), NOTHING_RETAINED.to_owned());
        let cases = [
            (
                Some(false),
                90.0,
                BadgeAndNotify,
                vec![failed.clone(), completed],
            ),
            (Some(true), 90.0, BadgeAndNotify, vec![]),
            (Some(false), 3.0, BadgeAndNotify, vec![]),
            (Some(false), 90.0, NotifyOnFailureOnly, vec![failed.clone()]),
            (Some(false), 90.0, Silent, vec![]),
        ];
        for (focused, elapsed, attention, expected) in cases {
            let posted = Rc::new(RefCell::new(Vec::new()));
            let _host = stand_in(Recorder(Rc::clone(&posted)));
            let ctx = Context::default();
            let mut app = RSpiceApp::test_instance();
            app.state
                .model
                .preferences
                .workspace_mut()
                .set_background_task_attention(attention);
            app.state.model.simulation.start_run().lifecycle = Lifecycle::Running;
            app.state.model.simulation.start_run().lifecycle = Lifecycle::Running;
            announce_run_completion(&ctx, &mut app);
            let runs = &mut app.state.model.simulation.retained.runs;
            runs[0].lifecycle = Lifecycle::Completed;
            runs[1].lifecycle = Lifecycle::Failed;
            for run in runs.iter_mut() {
                run.elapsed_time = elapsed;
            }
            let mut input = egui::RawInput::default();
            input.viewports.insert(
                ViewportId::ROOT,
                ViewportInfo {
                    focused,
                    ..Default::default()
                },
            );

            let _ = ctx.run_headless(input, |ui| announce_run_completion(ui.ctx(), &mut app));

            let mut posted = posted.borrow().clone();
            posted.sort();
            assert_eq!(posted, expected, "{focused:?} {elapsed} {attention:?}");
        }
    }

    /// A prompt is feedback on a gesture, not an event: it reaches neither the
    /// Console nor a toast.
    #[test]
    fn a_prompt_is_neither_logged_nor_notified() {
        let mut app = RSpiceApp::test_instance();
        let revision = app.state.model.log_buffer.revision();

        app.state.prompt("Nothing was deleted.");

        assert_eq!(app.state.model.log_buffer.revision(), revision);
        assert!(
            app.state
                .model
                .log_buffer
                .entries()
                .all(|entry| entry.message != "Nothing was deleted.")
        );
        assert!(app.state.workbench.toasts.queued().is_empty());
        assert_eq!(
            app.state
                .workbench
                .prompt
                .as_ref()
                .map(|prompt| prompt.text.as_str()),
            Some("Nothing was deleted.")
        );
    }
}
