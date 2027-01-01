//! RSpice Application Core
//!
//! The main eframe/egui application. Each frame:
//!
//! 1. [`RSpiceApp::prepare_frame`] applies the active theme (on change),
//!    resolves keyboard shortcuts, and pumps the simulation controller.
//! 2. [`crate::workbench::show`] renders the IDE chrome — menu bar, toolbar,
//!    workspace tabs, contextual side panels, the active center view,
//!    console, status bar, and toasts (see `crate::workbench` for the layout).
//! 3. [`RSpiceApp::render_frame_dialogs`] renders modal dialogs.
//!
//! # State Management
//!
//! Application state is managed in a centralized `AppState` struct:
//! - SchematicState: circuit topology, components, wires
//! - SimulationState: simulation results, waveforms, run history
//! - WorkbenchSession: canonical workspace navigation, responsive layout, theme
//!   and locale
//! - Feature slots: each feature's dialogs and document-engine interaction
//!   state
//!
//! This follows the commercial EDA pattern where state is:
//! 1. Centralized for consistency
//! 2. Observable for efficient updates
//! 3. Serializable for session recovery

use egui::Context;

use crate::workbench::app_state::AppState;
use rspice_app_services::workbench::slots::platform::open_project_title;
use rspice_app_workbench::workbench::framework::feature::{CodePort, ModelsPort};

const CONTEXT_LONG_PRESS_DURATION_SECONDS: f64 = 0.56;
const CONTEXT_LONG_PRESS_MOVE_TOLERANCE_POINTS: f32 = 9.0;

/// Small, exact frame boundary for mutable inputs that can change through
/// canvas, dock, or modal ownership in the same egui frame.
///
/// Individual workflows still invalidate at their commit boundary where
/// practical. This key catches an edit that did not, so that no finished
/// check outlives the drawing or the test it checked; a check under way
/// compares its own inputs when it ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FrameSimulationInput {
    topology_version: u64,
    analysis_plan: Option<(
        rspice_app_state::product::SimulationPlanId,
        rspice_app_state::product::ObjectRevision,
    )>,
}

impl FrameSimulationInput {
    pub(crate) fn capture(state: &AppState) -> Self {
        Self {
            topology_version: state.model.schematic.topology_version(),
            analysis_plan: state
                .model
                .sim_setup
                .analysis_plan
                .as_ref()
                .map(|plan| (plan.id(), plan.revision())),
        }
    }
}

#[cfg(target_arch = "wasm32")]
const BROWSER_UNLOAD_WARNING: &str = "RSpice has unsaved changes.";

#[cfg(target_arch = "wasm32")]
type BrowserUnloadListener = wasm_bindgen::closure::Closure<dyn FnMut(web_sys::BeforeUnloadEvent)>;

#[cfg(target_arch = "wasm32")]
thread_local! {
    static BROWSER_UNLOAD_DIRTY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BROWSER_UNLOAD_LISTENER: std::cell::RefCell<Option<BrowserUnloadListener>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) mod actions;
#[cfg(target_arch = "wasm32")]
mod browser_history;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod browser_touch;
pub(crate) mod cloud_version;
pub(crate) mod code_adapters;
pub(crate) mod dialogs;
pub(crate) mod project_transactions;

#[cfg(target_arch = "wasm32")]
use browser_history::{
    initialize_browser_surface_navigation, synchronize_browser_surface_navigation,
};

pub(crate) use dialogs::state::HelpCenterPage;

use rspice_app_design::workbench::app::actions::workspace::symbol_in_place::in_place_session;

// =============================================================================
// Main Application
// =============================================================================

/// RSpice Application
///
/// The main egui application providing commercial-grade CAD interface.
pub struct RSpiceApp {
    /// Application state
    pub(crate) state: AppState,
    /// First frame flag (for initialization)
    pub(crate) first_frame: bool,
    /// When the autosave timer was armed (first dirty frame) or last fired.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) autosave_last: Option<std::time::Instant>,
    /// Theme last applied to the egui context (re-applied when the user
    /// changes the workbench theme).
    pub(crate) applied_theme: Option<rspice_app_workbench::ui::Theme>,
    /// Window title last pushed to the OS (avoids a viewport command per frame).
    pub(crate) last_window_title: String,
    /// SVG symbol library for component rendering
    pub(crate) symbol_library: Option<rspice_app_design::schematic::symbols::SymbolLibrary>,
    /// Simulation controller for running analyses
    pub(crate) simulation_controller: rspice_app_runs::simulation::controller::SimulationController,
    /// What the source feature keeps between frames: the project its workspace
    /// answers for.
    pub(crate) code: rspice_app_code::workbench::documents::source_editing::SourceHandles,
    /// What the cloud feature runs: the account, and the live session.
    pub(crate) cloud: rspice_app_cloud::workbench::live_session::CloudHandles,
    /// A version of the cloud that takes the place of the open project.
    #[cfg(target_arch = "wasm32")]
    pub(crate) cloud_version: Option<crate::workbench::app::cloud_version::CloudVersion>,
    /// File workflow IO backend (native in production, injectable in tests).
    pub(crate) file_workflow_io: Box<dyn rspice_app_services::io::FileWorkflowIo>,
    /// Export workflow IO backend (native in production, injectable in tests).
    /// Asks the operating system for its contrast theme, once a frame.
    pub(crate) read_system_contrast:
        fn() -> Option<rspice_app_workbench::ui::palette::ContrastInks>,
    pub(crate) export_workflow_io:
        Box<dyn rspice_app_services::workbench::workflows::export_workflow::ExportWorkflowIo>,
}

fn configure_platform_input_contract(ctx: &Context) {
    ctx.options_mut(|options| {
        // The mockup registers this gesture document-wide: a 560 ms press
        // opens the contextual touch sheet unless movement exceeds 9 px.
        options.input_options.max_click_duration = CONTEXT_LONG_PRESS_DURATION_SECONDS;
        options.input_options.max_click_dist = CONTEXT_LONG_PRESS_MOVE_TOLERANCE_POINTS;

        // Ctrl+± / Ctrl+0 zoom the schematic rather than the application UI.
        options.zoom_with_keyboard = false;
    });
}

impl RSpiceApp {
    /// The parts of the application the source editing operations read
    /// and change, lent for the one call.
    #[cfg(test)]
    pub(crate) fn source_editing_parts(
        &mut self,
    ) -> rspice_app_code::workbench::documents::source_editing::SourceEditingParts<'_> {
        rspice_app_code::workbench::documents::source_editing::SourceEditingParts {
            code: &mut self.state.code.source_editing,
            netlist: &mut self.state.code.netlist,
            model: &mut self.state.model,
            wb: &mut self.state.workbench,
            platform: &self.state.platform,
            runs: &mut self.state.runs,
            run_controller: &mut self.simulation_controller,
            export_io: self.export_workflow_io.as_ref(),
        }
    }

    /// Drop every authorization and presentation artifact derived from a
    /// mutable simulation input. Call this at the same commit boundary as
    /// plan, PVT, solver-option, model, variable, output, or topology edits.
    pub(crate) fn invalidate_simulation_preflight(&mut self) {
        rspice_app_runs::workbench::preflight::invalidate(
            &mut self.state.runs.preflight,
            &mut self.simulation_controller,
        );
    }

    fn invalidate_simulation_preflight_after_frame_edit(&mut self, before: &FrameSimulationInput) {
        if FrameSimulationInput::capture(&self.state) != *before {
            rspice_app_runs::workbench::preflight::settle_after_edit(
                &mut self.state,
                &mut self.simulation_controller,
            );
        }
    }

    /// The frame boundary, once every window has drawn: an edit the frame
    /// made drops preflight authority, the schematic selection cross-probes
    /// into the results and the generated netlist, the authoring recovery
    /// point is captured, and a project the frame replaced starts the code
    /// workspace over.
    pub(crate) fn end_frame(&mut self, simulation_input_before_frame: &FrameSimulationInput) {
        self.invalidate_simulation_preflight_after_frame_edit(simulation_input_before_frame);
        let state = &mut self.state;
        if let Some(projection) =
            rspice_app_design::workbench::cross_probe::synchronize_schematic_cross_probe(
                &state.model,
                &mut state.design.schematic_cross_probe,
                state.code.shown_netlist_document_key(),
            )
        {
            state
                .results
                .results
                .project_cross_probe_trace(projection.released_trace, projection.trace);
            state
                .code
                .netlist
                .project_cross_probe_line(projection.released_line, projection.line);
        }
        // A project replacement can commit from a dialog after prepare_frame.
        // Reset at the same frame boundary so the old project's state cannot
        // survive.
        self.reset_code_after_project_change();
    }

    /// A new session's application, with the PVT axes run-set tests edit
    /// declared and switched off. (A new plan declares no axes.)
    #[cfg(test)]
    pub(crate) fn test_instance() -> Self {
        let mut state = AppState::default();
        state.model.sim_setup.run_set =
            rspice_simulation_contract::run_set::RunSetState::pvt_fixture_off();
        // The axes are where the session starts, not an edit to it: New
        // project, Close project and Exit still have nothing of it to save.
        rspice_app_services::workbench::lifecycle::project_lifecycle::mark_pristine(&mut state);
        let project_id = state.model.workspace.content.project.id();
        Self {
            state,
            first_frame: false,
            #[cfg(not(target_arch = "wasm32"))]
            autosave_last: None,
            applied_theme: None,
            last_window_title: String::new(),
            symbol_library: None,
            simulation_controller:
                rspice_app_runs::simulation::controller::SimulationController::new(),
            code: rspice_app_code::workbench::documents::source_editing::SourceHandles {
                project_id,
            },
            cloud: rspice_app_cloud::workbench::live_session::CloudHandles {
                account:
                    rspice_app_cloud::services::cloud_account::CloudAccountService::unconfigured(),
                live: rspice_app_cloud::workbench::live_session::Live::default(),
                publishing: rspice_app_cloud::workbench::publish::Publishing::default(),
                saves: rspice_app_cloud::workbench::saves::Saves::default(),
            },
            #[cfg(target_arch = "wasm32")]
            cloud_version: None,
            file_workflow_io: Box::new(rspice_app_services::io::NativeFileWorkflowIo),
            read_system_contrast: crate::workbench::system_contrast::read,
            export_workflow_io: Box::new(
                rspice_app_services::workbench::workflows::export_workflow::NativeExportWorkflowIo,
            ),
        }
    }

    /// Create a new application instance
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // Only the shell's build script stamps the build; the layers below
        // read it from what the shell installs here, before anything runs.
        rspice_app_services::build_identity::BuildIdentity::install(
            rspice_app_services::build_identity::BuildIdentity {
                hash: env!("RSPICE_BUILD_HASH"),
                target: env!("RSPICE_BUILD_TARGET"),
                arch: env!("RSPICE_BUILD_ARCH"),
            },
        );
        // Stored results are read off the frame; each read that arrives asks
        // for the frame that draws it.
        let repaint = cc.egui_ctx.clone();
        rspice_app_state::state::run_reader::install_run_reader(move || repaint.request_repaint());
        // Nor does the frame wait for a deck's file: a deck opened is read on
        // a thread of its own, and the read's end asks for the frame that
        // opens it.
        let repaint = cc.egui_ctx.clone();
        rspice_app_code::workbench::documents::deck_files::read_decks_away_from_frame(move || {
            repaint.request_repaint();
        });
        // Nor is a deck's run prepared in the frame that takes the Run press:
        // a worker prepares it, and its end asks for the frame that runs it.
        let repaint = cc.egui_ctx.clone();
        rspice_app_runs::simulation::controller::prepare_deck_runs_away_from_frame(move || {
            repaint.request_repaint();
        });
        // Nor does the frame wait for the first check of a kept results store: its runs read
        // as being checked meanwhile, and the check's end asks for the frame that reads them.
        rspice_results::store_reader::never_wait_for_checks_here();
        let repaint = cc.egui_ctx.clone();
        rspice_results::store_reader::set_check_waker(move || repaint.request_repaint());
        // Load the persisted session, with the preferences file read over it.
        let mut state = AppState::restore_with_preferences_file(cc.storage);

        let console_open = state
            .model
            .preferences
            .workspace()
            .console_on_launch()
            .is_open();
        state.workbench.apply_console_launch_behavior(console_open);
        // The retained snapshots above cover the workspaces this reader has
        // visited. Every other one opens from the preset, so the workbench
        // needs it before the first navigation resolves a layout.
        let workspace_preset = state.model.preferences.workspace().preset();
        state.workbench.set_workspace_preset(workspace_preset);
        state
            .results
            .start_waveform_viewer_session(&state.model.preferences);
        state.workbench.window_session.normalize_after_restore();

        state
            .shortcut_library_parts()
            .initialize_shortcut_library_persistence(&cc.egui_ctx);
        state.take_shortcut_resolver_reset();
        state
            .workbench
            .set_number_locale(rspice_app_state::quantity::platform_number_locale());

        // Apply the design-system theme (canvas painters read the active
        // palette directly).
        state.workbench.theme.apply(&cc.egui_ctx);
        #[cfg(not(target_arch = "wasm32"))]
        rspice_ui_kit::fonts::system::attach(&cc.egui_ctx);
        dialogs::help::report_problem::record_graphics_adapter(cc.wgpu_render_state.as_ref());

        configure_platform_input_contract(&cc.egui_ctx);
        #[cfg(all(target_arch = "wasm32", feature = "browser-qualification"))]
        cc.egui_ctx.add_plugin(
            rspice_app_services::workbench::browser::qualification::ControlObserver::default(),
        );
        #[cfg(target_arch = "wasm32")]
        rspice_ui_kit::input::paste::read_with(&cc.egui_ctx, |answer| {
            rspice_app_services::workbench::browser::clipboard::read_text(answer);
        });
        #[cfg(target_arch = "wasm32")]
        {
            cc.egui_ctx.add_plugin(
                rspice_app_workbench::workbench::browser::accessible_mirror::AccessibleMirror::default(),
            );
            rspice_app_workbench::workbench::text_editor::virtual_text_editor::speak_caret_lines(
                &cc.egui_ctx,
            );
        }
        cc.egui_ctx.set_zoom_factor(1.0);

        state.restore_active_schematic_from_workspace();
        let saves = rspice_app_cloud::workbench::saves::Saves::default();
        state.platform.results_elsewhere = saves.results_elsewhere();
        state.open_session_project();
        #[cfg(target_arch = "wasm32")]
        let shared_page = rspice_app_cloud::workbench::publish::take_link_from_address();
        #[cfg(target_arch = "wasm32")]
        initialize_browser_surface_navigation(&mut state, &cc.egui_ctx);

        let publishing =
            rspice_app_cloud::workbench::publish::Publishing::new(Some(cc.egui_ctx.clone()));
        #[cfg(target_arch = "wasm32")]
        if let Some(link) = shared_page {
            publishing.web.links().put(link);
        }

        // Load symbol library
        let symbol_library =
            match rspice_app_design::schematic::symbols::SymbolLibrary::load_embedded() {
                Ok(lib) => {
                    log::info!(
                        "Loaded {} default SVG component mappings from {} embedded SVG assets",
                        lib.component_count(),
                        lib.asset_count()
                    );
                    Some(lib)
                }
                Err(e) => {
                    state.record(
                        rspice_app_state::diagnostics::LogSeverity::Error,
                        rspice_app_state::diagnostics::LogSource::Studio,
                        format!(
                            "The built-in symbol library could not be loaded; schematic components \
                         show as unresolved: {e}"
                        ),
                    );
                    None
                }
            };

        // Log startup
        log::info!("RSpice egui application initialized");

        let simulation_controller =
            rspice_app_runs::simulation::controller::SimulationController::new();
        #[cfg(target_arch = "wasm32")]
        let simulation_controller = {
            let mut controller = simulation_controller;
            let ctx = cc.egui_ctx.clone();
            controller.set_engine_wakeup(std::sync::Arc::new(move || ctx.request_repaint()));
            controller
        };
        let project_id = state.model.workspace.content.project.id();
        Self {
            state,
            first_frame: true,
            #[cfg(not(target_arch = "wasm32"))]
            autosave_last: None,
            applied_theme: None,
            last_window_title: String::new(),
            symbol_library,
            simulation_controller,
            code: rspice_app_code::workbench::documents::source_editing::SourceHandles {
                project_id,
            },
            cloud: rspice_app_cloud::workbench::live_session::CloudHandles {
                account: rspice_app_cloud::services::cloud_account::CloudAccountService::new(Some(
                    cc.egui_ctx.clone(),
                )),
                live: rspice_app_cloud::workbench::live_session::Live::default(),
                publishing,
                saves,
            },
            #[cfg(target_arch = "wasm32")]
            cloud_version: None,
            file_workflow_io: Box::new(rspice_app_services::io::NativeFileWorkflowIo),
            read_system_contrast: crate::workbench::system_contrast::read,
            export_workflow_io: Box::new(
                rspice_app_services::workbench::workflows::export_workflow::NativeExportWorkflowIo,
            ),
        }
    }

    pub(crate) fn prepare_frame(&mut self, ctx: &Context) {
        rspice_app_cloud::workbench::cloud::CloudFeature::begin_followed(ctx, &self.cloud.live);
        self.state.drain_notices(ctx);
        // A result document changed last frame takes the time it changed,
        // which Open result document dates and orders it by. The time sits
        // beside the documents and changes nothing derived from them.
        let content = &mut self.state.model.workspace.content;
        if !content.visualization_documents_unstamped.is_empty()
            && let Ok(now) = rspice_app_state::time_compat::checked_unix_time_ms()
        {
            content
                .unstamped_mut()
                .stamp_visualization_document_changes(now);
        }
        self.state.reconcile_schematic_drag(ctx, false);
        let initializing_frame = self.first_frame;
        if initializing_frame {
            // The shell's menus name their commands by key; the registry
            // answers every one before the first menu is drawn.
            debug_assert_eq!(
                rspice_app_workbench::workbench::framework::host::Host::validate_commands(self),
                Ok(())
            );
        }
        let desired_zoom = self.state.model.preferences.interface_scale();
        if (ctx.zoom_factor() - desired_zoom).abs() > f32::EPSILON {
            ctx.set_zoom_factor(desired_zoom);
        }
        if let Some(step) =
            rspice_app_workbench::workbench::text_editor::editor_font::take_zoom_request(ctx)
        {
            self.state.model.preferences.step_editor_font_size(step);
        }
        rspice_app_workbench::workbench::text_editor::editor_font::publish(
            ctx,
            self.state.model.preferences.editor_font_size(),
        );
        rspice_app_workbench::workbench::text_editor::editor_font::publish_wrap(
            ctx,
            self.state
                .model
                .preferences
                .toggle(rspice_app_state::workbench::preferences::TogglePreference::EditorWordWrap),
        );
        // (Re)apply the theme when it changes — this maps the design tokens
        // onto the egui style and republishes the active palette.
        let system_contrast = (self.read_system_contrast)();
        rspice_app_workbench::ui::Theme::report_system_contrast(ctx, system_contrast);
        let system_mode_changed = system_contrast.is_none()
            && self.state.workbench.theme.mode == rspice_app_workbench::ui::Mode::System
            && rspice_app_workbench::ui::tokens::Tokens::get(ctx).mode
                != self.state.workbench.theme.mode.effective(ctx);
        if self.first_frame
            || self.applied_theme != Some(self.state.workbench.theme)
            || system_mode_changed
        {
            self.state.workbench.theme.apply(ctx);
            self.applied_theme = Some(self.state.workbench.theme);
            self.first_frame = false;
        }
        // The first egui pass establishes font metrics and persistent panel
        // rectangles. Request the settled pass explicitly; otherwise a WASM
        // deep link can remain provisional until the first user input,
        // leaving painter-owned title text absent while icons are visible.
        if initializing_frame {
            ctx.request_repaint();
        }

        self.poll_code(ctx);
        // Coming back to the window reads the library folders again, beside
        // its frames: another writer may have saved a cellview, or taken a
        // lock, while the reader was away.
        #[cfg(not(target_arch = "wasm32"))]
        if ctx.input(|input| {
            input
                .raw
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::WindowFocused(true)))
        }) {
            self.state.model.start_checking_library_files();
            self.state.model.start_looking_at_table_files();
        }
        if self.state.model.follow_library_files_check() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        // The cellview in front shows who else is editing it before an edit
        // is made, and the first edit here takes its lock.
        self.state.model.watch_library_edits();
        // So is a look at the linked model files, until it is done.
        if self.state.model.follow_model_files_look() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        // And at the table files the design reads.
        if self.state.model.follow_table_files_look() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }

        #[cfg(target_arch = "wasm32")]
        synchronize_browser_surface_navigation(&mut self.state);
        #[cfg(target_arch = "wasm32")]
        {
            self.state
                .shortcut_library_parts()
                .poll_shortcut_library_persistence();
            self.state.take_shortcut_resolver_reset();
            self.take_bound_keys_from_the_browser(ctx);
        }
        self.handle_shortcuts(ctx);
        #[cfg(target_arch = "wasm32")]
        rspice_app_services::workbench::browser::file_import::register_text_import_repaint_context(
            ctx,
        );
        #[cfg(target_arch = "wasm32")]
        rspice_app_services::workbench::lifecycle::project_lifecycle::poll_browser_binding_restore(
            &mut self.state,
        );
        #[cfg(target_arch = "wasm32")]
        if let Some(open) = self.poll_browser_project_import()
            && self.state.open_browser_project(open)
        {
            self.restore_workspace_after_project_load();
        }
        #[cfg(target_arch = "wasm32")]
        self.state.poll_deck_import();
        // A deck file opened from disk is followed until its read lands.
        #[cfg(not(target_arch = "wasm32"))]
        self.state.poll_deck_open();
        // So is the open deck, edited back to its saved text.
        #[cfg(not(target_arch = "wasm32"))]
        self.state.poll_saved_deck_text(ctx);
        #[cfg(target_arch = "wasm32")]
        if let Some(event) = self.state.poll_browser_project_save() {
            self.handle_save_continuation_event(event);
        }
        // The open project's tab lock follows whatever this frame opened,
        // saved or closed.
        #[cfg(target_arch = "wasm32")]
        rspice_app_services::workbench::lifecycle::project_lifecycle::follow_browser_open_lock(
            &mut self.state,
        );
        // So does its results store.
        #[cfg(target_arch = "wasm32")]
        follow_browser_results_store(&mut self.state, ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.state.poll_deck_save_as();
        #[cfg(not(target_arch = "wasm32"))]
        self.state.poll_deck_reread();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(event) = self.state.poll_external_save() {
            self.handle_save_continuation_event(event);
        }
        if self.state.models.workspace.is_saving() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        // What a run compiled becomes its cell's interface, which a dialog
        // over the design may be showing.
        if !self.state.application_modal_open() {
            self.state.model.take_in_run_compiles();
        }
        self.state
            .model
            .settle_histories(&mut self.state.design.symbol.history);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(event) = self.state.poll_results_save(ctx) {
            self.handle_save_continuation_event(event);
        }
        // A run's results, and the plots that view them, are written to the
        // project file once they settle, with no Save.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let pointer_held = ctx.input(|input| input.pointer.any_down());
            rspice_app_services::workbench::lifecycle::project_lifecycle::write_results_when_settled(
                &mut self.state,
                ctx,
                pointer_held,
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.state.poll_segment_checks(ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.state.poll_project_pack(ctx);
        self.project_autosave(ctx);
        // Closing the window while a save copies its results asks, as File > Exit does.
        #[cfg(not(target_arch = "wasm32"))]
        if self.state.results_copy_running()
            && ctx.input(|input| input.viewport().close_requested())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.state.call_close_off();
            self.state.shell.quit_while_saving = true;
        } else if !self.state.shell.exit_answered
            && ctx.input(|input| input.viewport().close_requested())
        {
            // The title bar's close is File > Exit, raised through the one
            // dispatcher, so it asks about unsaved work as the menu row does;
            // the close that exit sends once answered goes through.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.execute_command_key(
                crate::workbench::commands::vocabulary::ShellCommand::Exit.key(),
            );
        } else if should_persist_application_state(&self.state)
            && ctx.input(|input| input.viewport().close_requested())
            && self.state.hold_close_for_session_results()
        {
            // Closing waits, off the frame, while the session's results go into its folder.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        self.close_once_session_results_are_kept(ctx);
        #[cfg(target_arch = "wasm32")]
        if let Some(opened) =
            rspice_app_project::workbench::workflows::file_workflow::poll_browser_schematic_import(
                &mut self.state.model,
            )
            && self.state.open_browser_schematic(opened)
        {
            self.state
                .results
                .analysis
                .clear_transient_specialized_viewer_data();
        }
        #[cfg(target_arch = "wasm32")]
        rspice_app_results::workbench::workflows::result_import_workflow::poll_browser_result_dataset_import(
            &mut self.state.results_parts(),
        );
        self.simulation_controller
            .update(&mut self.state, self.export_workflow_io.as_ref());
        self.exit_once_the_run_has_stopped(ctx);
        // A finished run, a selected run or a limit edited by any route is
        // judged here, once, before anything reads the yield.
        let model = &mut self.state.model;
        model
            .simulation
            .refresh_yield_evidence(&model.sim_setup, &model.workspace.content);
        model
            .simulation
            .refresh_verification(&model.sim_setup, &model.workspace.content);
        // And each kept run against the test and the design as they stand,
        // before anything reads whether it is out of date.
        model.refresh_kept_setups();
        #[cfg(target_arch = "wasm32")]
        {
            let messages = self.state.workbench.messages();
            ctx.with_plugin::<rspice_app_workbench::workbench::browser::accessible_mirror::AccessibleMirror, _>(
                |mirror| mirror.set_messages(messages),
            );
        }
        #[cfg(target_arch = "wasm32")]
        rspice_app_services::workbench::browser::accessibility::publish_workspace_context(
            self.state.workbench.workspace.label(),
            &self
                .state
                .model
                .workspace
                .content
                .active_view
                .display_path(),
            self.state.model.simulation.execution.has_active_execution(),
        );
        if self.state.model.simulation.execution.has_active_execution()
            || self.state.runs.preflight.checking.is_some()
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        // One read of the answer held for the working state serves the
        // drawing's unsaved mark and the window title.
        let (project_has_unsaved_changes, front_differs_from_saved) =
            rspice_app_services::workbench::lifecycle::project_lifecycle::unsaved_work(&self.state);
        // A run waiting for Run anyway, the deck's or the plan's, says whether
        // Run anyway leaves unsaved work that a run out of memory loses with
        // the application: there is some, and no autosave keeps it.
        let held = self.state.runs.memory_warning().is_some()
            || self.state.runs.preflight.held_for_memory.is_some();
        self.state.runs.held_run_unkept = held
            && {
                let deck_unsaved = self
                    .state
                    .code
                    .netlist
                    .decks
                    .iter()
                    .any(|deck| self.state.code.netlist.decks.unsaved(deck.id).is_some());
                (project_has_unsaved_changes || deck_unsaved)
                && !rspice_app_services::workbench::app_state::session::autosave::keeps_unsaved_work(
                    &self.state,
                )
            };
        // The drawing's mark reads where the project does, from where the
        // drawing stands in its history against the saved project: an undo
        // back to the save clears it. Before a first save, the editor's own
        // mark stands.
        if let Some(dirty) = front_differs_from_saved {
            self.state.model.mark_active_drawing(dirty);
        }
        // The tab's mark is no working content: writing it leaves the
        // project's stamp, and the dirty answer held for it, as it was.
        let editor_dirty = self.state.model.schematic.session.is_dirty;
        if matches!(
            self.state.model.workspace.content.active_view_type(),
            Some(
                rspice_app_state::state::ViewType::Schematic
                    | rspice_app_state::state::ViewType::Testbench
            )
        ) && self
            .state
            .model
            .workspace
            .content
            .active_dirty()
            .is_some_and(|marked| marked != editor_dirty)
        {
            self.state
                .model
                .workspace
                .content
                .unstamped_mut()
                .set_active_dirty(editor_dirty);
        }
        self.sync_window_title(
            ctx,
            project_has_unsaved_changes
                || self.state.external_work()
                || self
                    .state
                    .project
                    .configuration
                    .is_dirty(&self.state.model.workspace.content.configuration_sets),
        );
        self.handle_image_export();
        self.run_requested_sweep();
    }

    /// Keep the OS window title (or browser tab title) in sync with the
    /// active document: `cell — project* — RSpice`, or `cell in place on
    /// X1 — project* — RSpice` while a symbol is edited in place, and plain
    /// `RSpice` with no project open. The `*` is the project's, as the title
    /// the window paints marks it: it follows the project's name, since the
    /// document in front may be saved while another is not.
    ///
    /// `project_has_unsaved_changes` is the answer held for the working
    /// state, made again whenever its stamp moves. The browser's
    /// before-unload guard arms from it too: the browser asks while the tab
    /// closes, when nothing can be captured, so the last frame's answer is
    /// the one there is.
    fn sync_window_title(&mut self, ctx: &Context, project_has_unsaved_changes: bool) {
        let authoring_has_unsaved_changes =
            ModelsPort::has_unsaved_authoring_changes(&*self.state.models);
        let should_warn_before_unload = should_warn_before_browser_unload(
            project_has_unsaved_changes,
            authoring_has_unsaved_changes,
            self.state.model.safe_mode.hosts_project() || self.state.model.live.hosting,
        );
        // Leaving while results are still being written to the browser's storage, or while a
        // page is being published, asks too.
        #[cfg(target_arch = "wasm32")]
        update_browser_before_unload_guard(
            should_warn_before_unload
                || !rspice_app_state::state::run_store::browser::settled()
                || self.cloud.publishing.is_under_way(),
        );
        #[cfg(not(target_arch = "wasm32"))]
        let _ = should_warn_before_unload;

        let dirty = if project_has_unsaved_changes || authoring_has_unsaved_changes {
            "*"
        } else {
            ""
        };
        let title = if self.state.platform.project_lifecycle.is_open() {
            let cell = rspice_app_design::workbench::chrome::title_bar::design::window_title_cell(
                &self.state.model,
            );
            // A symbol edited in place is named with the instance it stands at.
            let document = in_place_session(&self.state.design.symbol.in_place, &self.state.model)
                .map_or_else(
                    || cell.clone(),
                    |session| format!("{cell} in place on {}", session.instance_name),
                );
            let project = open_project_title(&self.state.model, &self.state.platform);
            format!("{document} — {project}{dirty} — RSpice")
        } else if let Some(file) = self
            .state
            .model
            .schematic
            .session
            .current_file
            .as_deref()
            .and_then(std::path::Path::file_name)
        {
            format!("{}{dirty} — RSpice", file.to_string_lossy())
        } else {
            "RSpice".to_owned()
        };
        if self.last_window_title != title {
            #[cfg(not(target_arch = "wasm32"))]
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            #[cfg(target_arch = "wasm32")]
            {
                let _ = ctx;
                if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
                    doc.set_title(&title);
                }
            }
            self.last_window_title = title;
        }
    }

    pub(crate) fn render_frame_chrome(&mut self, ui: &mut egui::Ui) {
        crate::workbench::show(ui, self);
    }

    pub(crate) fn capture_application_window_projection(
        &mut self,
        window: rspice_app_workbench::workbench::lifecycle::window_session::ApplicationWindowId,
    ) {
        let workspace = self.state.workbench.workspace;
        let route = self.state.workbench.current_route();
        let layout = self.state.workbench.current_workspace_layout();
        let full_screen = self.state.workbench.full_screen;
        let drawer = self.state.workbench.drawer;
        let console_maximized = self.state.workbench.console_maximized;
        let active_document =
            rspice_app_workbench::workbench::chrome::document_bar::active_document_id(&self.state);
        let results = self
            .state
            .results
            .results
            .window_view(&self.state.model.simulation);
        if let Some(window_state) = self.state.workbench.window_session.state_mut(window) {
            window_state.results = results.keeping_the_run_of(&window_state.results);
            window_state.workspace = workspace;
            window_state.route = route;
            window_state.layout = layout;
            window_state.active_document = active_document;
            window_state.full_screen = full_screen;
            window_state.drawer = drawer;
            window_state.console_maximized = console_maximized;
        }
    }

    pub(crate) fn project_application_window(
        &mut self,
        window: rspice_app_workbench::workbench::lifecycle::window_session::ApplicationWindowId,
        fallback_layout: rspice_app_workbench::workbench::state::workbench_session::WorkspaceLayoutState,
    ) -> bool {
        let Some(window_state) = self.state.workbench.window_session.state(window).cloned() else {
            return false;
        };
        if self
            .state
            .workbench
            .window_session
            .set_current(window)
            .is_err()
        {
            return false;
        }
        let layout = if window_state.synchronize_chrome_with_primary {
            fallback_layout
        } else {
            window_state.layout
        };
        self.state.workbench.project_application_window(
            window_state.workspace,
            window_state.route,
            layout,
        );
        self.state.workbench.full_screen = window_state.full_screen;
        if let Some(document) = window_state.active_document {
            // This is a temporary rendering projection, not user navigation.
            // The gesture remains owned by its original window and document.
            let drag = self.state.design.set_gesture_aside();
            let _ = rspice_app_workbench::workbench::chrome::document_bar::activate_document_by_id(
                &mut self.state,
                &document,
            );
            self.state.design.resume_gesture(drag);
        }
        self.state
            .results
            .results
            .show_window_view(&mut self.state.model.simulation, &window_state.results);
        self.state.workbench.drawer = window_state.drawer;
        self.state.workbench.console_maximized = window_state.console_maximized;
        true
    }

    /// Look at the monitors the host has while a window beside the main one
    /// is open: they say where such a window opens and whether it is off
    /// screen.
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    fn look_at_screens(&mut self, ctx: &Context, frame: &eframe::Frame) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let workbench = &mut self.state.workbench;
            let beside = workbench.window_session.windows().count() > 1;
            let Some(window) = frame
                .winit_window()
                .filter(|_| beside || workbench.plot_window_open())
            else {
                return;
            };
            let zoom = f64::from(ctx.zoom_factor());
            let monitors = window
                .available_monitors()
                .map(|monitor| {
                    let points = |pixels: f64| (pixels / (monitor.scale_factor() * zoom)) as f32;
                    let (corner, size) = (monitor.position(), monitor.size());
                    egui::Rect::from_min_size(
                        egui::pos2(points(corner.x.into()), points(corner.y.into())),
                        egui::vec2(points(size.width.into()), points(size.height.into())),
                    )
                })
                .collect();
            workbench.window_session.set_screens(
                rspice_app_workbench::workbench::lifecycle::window_session::Screens {
                    monitors,
                    main: ctx.input(|input| input.viewport().outer_rect),
                },
            );
        }
    }

    pub(crate) fn render_secondary_application_windows(&mut self, ctx: &Context) {
        let primary = self.state.workbench.window_session.primary();
        self.capture_application_window_projection(primary);
        let secondary = self.state.workbench.window_session.secondary_window_ids();
        if secondary.is_empty() {
            if let Some(prompt) = self.state.model.sync_active_schematic_for_frame() {
                self.state.workbench.prompt(prompt);
            }
            return;
        }
        let primary_state = self
            .state
            .workbench
            .window_session
            .state(primary)
            .cloned()
            .unwrap_or_default();
        let mut close_windows = Vec::new();

        for (cascade_index, window) in secondary.into_iter().enumerate() {
            self.state.sync_active_schematic_to_workspace();
            if !self.project_application_window(window, primary_state.layout) {
                continue;
            }
            let id = window.viewport_id();
            let opening = ctx.input(|input| !input.raw.viewports.contains_key(&id));
            let session = &mut self.state.workbench.window_session;
            let Some(title) = session.state(window).map(|state| state.title.clone()) else {
                continue;
            };
            let Some(placement) = session.place_window(window, opening, cascade_index) else {
                continue;
            };
            let builder = placement.apply(
                ctx,
                id,
                egui::ViewportBuilder::default()
                    .with_title(title)
                    .with_clamp_size_to_monitor_size(true),
            );

            let (viewport_class, viewport_info) =
                ctx.show_viewport_immediate(id, builder, |ui, class| {
                    if class == egui::ViewportClass::EmbeddedWindow {
                        crate::workbench::show_embedded_secondary(ui, self);
                    } else {
                        crate::workbench::show_secondary(ui, self);
                    }
                    let viewport_info = ui.ctx().input(|input| input.viewport().clone());
                    (class, viewport_info)
                });

            self.state.sync_active_schematic_to_workspace();
            self.capture_application_window_projection(window);
            if viewport_class != egui::ViewportClass::EmbeddedWindow
                && let Some(window_state) = self.state.workbench.window_session.state_mut(window)
            {
                window_state.bounds.record(&viewport_info);
            }
            if viewport_class != egui::ViewportClass::EmbeddedWindow
                && viewport_info.close_requested()
            {
                close_windows.push(window);
            }
            let _ = self.project_application_window(primary, primary_state.layout);
        }

        for window in close_windows {
            self.state.cancel_schematic_drag_in_window(window);
            let _ = self.state.workbench.window_session.close_window(window);
        }
    }

    pub(crate) fn render_frame_dialogs(&mut self, ctx: &Context) {
        rspice_app_workbench::workbench::framework::dialogs::render(
            self,
            ctx,
            crate::workbench::frame::dialog_order::DIALOG_ORDER,
        );
    }

    /// Keep canonical overlay/manager routes synchronized with their
    /// transient egui owners. Commands open the route and dialog together;
    /// this also covers direct deep links, Back/Forward, and restored
    /// sessions without leaving a route that paints only its old workspace.
    pub(in crate::workbench) fn synchronize_route_owned_dialogs(&mut self) {
        let surface = self.state.workbench.current_route().surface_id();

        if surface
            == rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId::CommandPalette
        {
            if !self.state.workbench.command_palette.open {
                self.state.workbench.command_palette.open_routed();
            }
        } else if self.state.workbench.command_palette.route_owned {
            self.state.workbench.command_palette.close();
        }

        if surface
            == rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId::HelpCenter
        {
            if !self.state.shell.help_center.open {
                self.state
                    .shell
                    .help_center
                    .open_routed(crate::workbench::app::HelpCenterPage::LegalPrivacy);
            }
        } else if self.state.shell.help_center.route_owned {
            self.state.shell.help_center.close();
        }
    }
}

impl eframe::App for RSpiceApp {
    /// The browser reports each finger twice; egui is told of one pointer,
    /// driven by the first finger, as on the desktop. Then, on every
    /// platform, a second finger landing ends any tap or press-and-hold the
    /// first was making, so a pinch opens no surface's menu.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        #[cfg(target_arch = "wasm32")]
        browser_touch::rewrite(ctx, &mut raw_input.events);
        rspice_ui_kit::input::pinch::guard(ctx, &mut raw_input.events);
    }

    /// Called on each frame
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.state.assert_project_open_fact();
        let ctx = ui.ctx().clone();
        let simulation_input_before_frame = FrameSimulationInput::capture(&self.state);
        rspice_app_workbench::ui::viewport::capture_root_viewport(&ctx, ui.max_rect());
        #[cfg(target_arch = "wasm32")]
        {
            if let Some(enabled) =
                rspice_app_services::workbench::browser::accessibility::spoken_feedback_override()
            {
                self.state.settings.browser_spoken_feedback = enabled;
            }
            ctx.options_mut(|options| {
                options.screen_reader = self.state.settings.browser_spoken_feedback;
            });
        }
        self.prepare_frame(&ctx);
        #[cfg(not(target_arch = "wasm32"))]
        rspice_ui_kit::fonts::system::set_han_preference(
            &ctx,
            self.state.model.preferences.han_preference(),
        );
        self.poll_cloud_account(&ctx);
        self.poll_publishing(&ctx);
        self.meet_live_session(&ctx);
        rspice_app_workbench::workbench::framework::requests::drain(
            self,
            |app| &mut app.state.workbench.outbox,
            |app, rspice_app_workbench::workbench::framework::requests::ClipboardText(text)| {
                app.state.workbench.clipboard.put(&ctx, text);
            },
        );
        rspice_app_workbench::workbench::framework::requests::drain(
            self,
            |app| &mut app.state.workbench.outbox,
            |_, rspice_app_workbench::workbench::framework::requests::ReadClipboard| {
                rspice_app_workbench::workbench::framework::system_clipboard::ask(&ctx);
            },
        );
        rspice_app_workbench::workbench::framework::requests::drain(
            self,
            |app| &mut app.state.workbench.outbox,
            |_, picture: rspice_app_workbench::workbench::framework::requests::ClipboardImage| {
                rspice_app_workbench::workbench::framework::system_clipboard::put_picture(
                    &ctx, picture,
                );
            },
        );
        rspice_app_workbench::workbench::framework::requests::drain(
            self,
            |app| &mut app.state.workbench.outbox,
            |_, rspice_app_workbench::workbench::framework::requests::OpenWebPage(url)| {
                ctx.open_url(egui::OpenUrl::new_tab(url));
            },
        );
        #[cfg(not(target_arch = "wasm32"))]
        rspice_app_services::workbench::app_state::session::autosave::autosave_tick(
            &mut self.state.platform,
            &mut self.state.model,
            &mut self.autosave_last,
            &ctx,
        );
        self.render_frame_chrome(ui);
        self.look_at_screens(&ctx, frame);
        self.render_secondary_application_windows(&ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.render_plot_window(&ctx);
        self.refresh_live_checks(&ctx);
        // Whatever raised a request for straight after its call had it
        // answered as that call returned, so the dialog walk starts with
        // none waiting, and a feature's dialog step answers only what it
        // raised itself.
        debug_assert!(
            !self.state.workbench.outbox.waits_at(
                rspice_app_workbench::workbench::framework::requests::Drain::AfterContribution
            ),
            "a request raised before the dialog walk was left unanswered"
        );
        self.render_frame_dialogs(&ctx);
        self.state
            .preferences_file_parts()
            .persist_preferences_file(&ctx);
        // An open editor keeps the profile its draft was begun from, and
        // takes up what another window saved when it saves its own.
        if !self.state.settings.shortcut_editor.open
            && ctx.input(|input| input.events.contains(&egui::Event::WindowFocused(true)))
        {
            self.state
                .shortcut_library_parts()
                .take_up_other_windows_shortcuts();
        }
        self.end_frame(&simulation_input_before_frame);
        self.state.workbench.open_field.end_frame(&ctx);
        // A notice a dialog reported after the toasts is raised next frame,
        // and what waits for the field being typed in goes on in the next.
        if !self.state.model.notices.is_empty() || self.state.workbench.open_field.is_waited_for() {
            ctx.request_repaint();
        }
    }

    /// Called by eframe when the application is shutting down.
    fn on_exit(&mut self) {
        // The others in a live session hear of it before the window is gone.
        #[cfg(not(target_arch = "wasm32"))]
        self.cloud.live.finish_now();
        // Unsaved work a closed window leaves becomes an autosave the next
        // start offers; work File > Exit saved or gave up leaves none.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let answered = std::mem::take(&mut self.state.shell.exit_answered);
            if answered {
                self.state.code.deck_drafts.discard_owned();
            }
            rspice_app_services::workbench::app_state::session::autosave::at_exit(
                &mut self.state,
                answered,
            );
            let platform = &mut self.state.platform;
            if let Some(window) = platform.open_window.take() {
                window.close(std::mem::take(&mut platform.not_kept));
            }
        }
        log::info!("eframe on_exit — application shutting down");
        #[cfg(target_arch = "wasm32")]
        if let Err(error) =
            rspice_app_workbench::workbench::browser::navigation::uninstall_popstate_listener()
        {
            log::warn!("Failed to remove browser route listener: {error}");
        }
    }

    /// Save state on exit
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        // Preferences belong to the device: saved even when a mirror skips the rest.
        self.state.preferences_file_parts().flush_preferences_file();
        // A live mirror is streamed session data, not device-owned recovery
        // state. Never let eframe autosave, browser local storage, or the
        // global Verilog-A library silently retain it. The previously stored
        // local session stays intact; after the live session ends, normal
        // persistence resumes only if policy allowed the mirror to remain.
        if !should_persist_application_state(&self.state) {
            log::debug!("save: skipped while a live-session mirror is active");
            return;
        }
        log::debug!("save: sync schematic");
        self.state.sync_active_schematic_to_workspace();
        log::debug!("save: serialize app state");
        if rspice_app_services::workbench::lifecycle::durable_records::browser_records().is_some() {
            self.state.keep_browser_session(storage);
        } else {
            self.keep_session(storage);
        }
        log::debug!("save: done");
    }

    /// The session is kept when the application closes, or in the browser when
    /// its page is left (eframe saves when the page loses focus), never
    /// between frames while it runs: writing it out encodes the whole session.
    /// The open project's unsaved work is kept by its autosave checkpoint,
    /// written off the frame at the interval Preferences set.
    fn auto_save_interval(&self) -> std::time::Duration {
        std::time::Duration::MAX
    }
}

impl RSpiceApp {
    /// Write the session to its own file beside the preferences, whole or not
    /// at all, or to `storage` where there is no settings folder.
    fn keep_session(&mut self, storage: &mut dyn eframe::Storage) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(window) = &self.state.platform.open_window {
            let file = window.session_file();
            self.state.keep_session(true, |text| {
                rspice_app_services::io::durable_file::atomic_write_bytes(&file, text.as_bytes())
            });
            return;
        }
        self.state.store_session(storage);
    }

    /// The computer shuts down or its user logs off, which may end RSpice
    /// without another frame: write the unsaved work as an autosave, and the
    /// layout, before this returns. The next start opens the project from its
    /// file, which has its runs, so none are copied here. A field takes its
    /// text only as its page draws, so when one is being typed in, all this is
    /// done again once it has let go. Returns why RSpice would ask before it
    /// closes, for the system to show.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn keep_for_session_end(&mut self) -> Option<String> {
        use rspice_app_services::io::durable_file::atomic_write_bytes;

        let field = &mut self.state.workbench.open_field;
        let typing = field.holds_text() && field.let_go();
        self.state.shell.keep_typed_text = typing;
        self.take_fields();
        self.state.preferences_file_parts().flush_preferences_file();
        self.state.sync_active_schematic_to_workspace();
        rspice_app_services::workbench::app_state::session::autosave::at_session_end(
            &mut self.state,
        );
        if let Some(window) = self.state.platform.open_window.clone() {
            if should_persist_application_state(&self.state) {
                self.state.keep_session(false, |text| {
                    atomic_write_bytes(&window.session_file(), text.as_bytes())
                });
            }
            window.session_ends();
        }
        // RSpice may go on, and its close keeps all this again.
        self.state.platform.not_kept.clear();
        let unsaved = self.state.leaving_loses_work()
            || rspice_app_workbench::workbench::framework::feature::ModelsPort::has_unsaved_authoring_changes(
                &*self.state.models,
            );
        let simulation = &self.state.model.simulation;
        if unsaved {
            Some("RSpice has unsaved changes.".to_owned())
        } else if simulation.execution.has_active_execution() {
            Some("RSpice is running a simulation.".to_owned())
        } else {
            typing.then(|| "Text is still being typed in RSpice.".to_owned())
        }
    }

    /// Write the work again for a shutdown that came while text was being
    /// typed, now that its field has let go.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn keep_typed_text(&mut self) {
        if self.state.shell.keep_typed_text && !self.state.workbench.open_field.let_go() {
            self.keep_for_session_end();
        }
    }

    /// The open project's autosave, written off the frame at the autosave
    /// interval, the recovered work an open or a start looked for, and what
    /// the browser's last session write kept.
    fn project_autosave(&mut self, ctx: &Context) {
        use rspice_app_services::workbench::app_state::session::{autosave, browser_session};
        // The model being edited with changes not saved is autosaved with the
        // project, as the editor left it this frame.
        self.state
            .models
            .keep_unsaved_model_edit(&mut self.state.model);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let state = &mut self.state;
            use rspice_app_workbench::workbench::localization::MessageId;
            let messages = state.workbench.messages();
            for refused in state.code.deck_drafts.poll_recovery(
                &mut state.model,
                &mut state.code.netlist,
                &mut state.code.netlist_open_documents,
                &mut state.runs,
                messages,
            ) {
                state.report_failure(
                    messages.text(MessageId::NetlistEditsNotRestoredTitle),
                    refused,
                );
            }
            let minutes = state.platform.autosave_minutes;
            for refused in state.code.deck_drafts.tick(
                &state.model,
                &state.code.netlist,
                std::time::Duration::from_secs(u64::from(minutes) * 60),
                std::time::Instant::now(),
                ctx,
                messages,
            ) {
                state.report_failure(messages.text(MessageId::NetlistEditsNotKeptTitle), refused);
            }
        }
        autosave::project_autosave_tick(&mut self.state, ctx);
        autosave::take_recovered_work(&mut self.state.model, &mut self.state.platform);
        crate::workbench::app_state::services_access::settle_restart_offer(&mut self.state);
        browser_session::settle_finished(&mut self.state.model, &mut self.state.platform);
        browser_session::keep_runs(&self.state.model, &mut self.state.platform, Some(ctx));
        browser_session::ask_to_keep_storage(&mut self.state.platform, ctx);
        #[cfg(not(target_arch = "wasm32"))]
        {
            autosave::take_unopened_project(&mut self.state.platform);
            autosave::take_left_project(&mut self.state.platform);
            if self.state.platform.left_projects.busy() {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(checkpoint) = self
            .state
            .platform
            .recovery_catalog
            .save_as_new_project
            .take()
        {
            self.save_checkpoint_as_new_project(&checkpoint);
        }
        if self.state.platform.project_autosave.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    /// The dialog that offers the newest intact checkpoint of a project
    /// that would not open, and the copy of it the reader asks for.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn render_unopened_project_dialog(&mut self, ctx: &egui::Context) {
        if let Some(Some(checkpoint)) =
            rspice_app_services::workbench::app_state::session::autosave::unopened_project_dialog(
                &mut self.state.platform,
                ctx,
            )
        {
            self.save_checkpoint_as_new_project(&checkpoint);
        }
    }

    /// Save a project checkpoint as a project of its own, where the reader
    /// picks, and open it: the file it was taken from is left as it is. The
    /// open asks about unsaved work first, as any open does.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn save_checkpoint_as_new_project(
        &mut self,
        checkpoint: &rspice_app_services::workbench::lifecycle::project_checkpoint::ProjectCheckpointSummary,
    ) {
        use rspice_app_services::services::recent_files::{RecentFile, RecentKind};
        use rspice_app_services::workbench::lifecycle::project_checkpoint;

        const NOT_SAVED: &str = "Not saved as a new project";
        let name = project_checkpoint::recovery_copy_file_name(checkpoint);
        let picked = self.export_workflow_io.show_save_dialog(
            rspice_app_services::workbench::workflows::export_workflow::SaveDialogConfig {
                title: "Save Checkpoint as New Project",
                default_name: &name,
                filter_name: "RSpice Project",
                filter_extensions: &["rspiceproj"],
            },
        );
        let path = match picked {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(error) => {
                self.state.report_failure(NOT_SAVED, error);
                return;
            }
        };
        if let Err(error) = project_checkpoint::publish_recovery_copy(checkpoint, &path) {
            // The page the reader is on says it, and the Console keeps it. A
            // notice over the page would only repeat it.
            let said = format!("{NOT_SAVED}: {error}.");
            self.state.record(
                rspice_app_state::diagnostics::LogSeverity::Error,
                rspice_app_state::diagnostics::LogSource::Studio,
                said.clone(),
            );
            self.state.platform.recovery_catalog.warning(said);
            return;
        }
        self.state.record(
            rspice_app_state::diagnostics::LogSeverity::Info,
            rspice_app_state::diagnostics::LogSource::Studio,
            format!(
                "Saved checkpoint \u{201c}{}\u{201d} as a new project: {}.",
                checkpoint.title(),
                path.display()
            ),
        );
        self.state.project.project_launcher_open = false;
        self.open_recent_file(RecentFile {
            kind: RecentKind::Project,
            path,
            opened_at_unix_ms: 0,
            pinned: false,
            missing: false,
            project_name: String::new(),
        });
    }

    pub(crate) fn process_exit_request(&mut self, ctx: &Context) {
        self.quit_once_sent();
        if !self.state.shell.exit_requested {
            return;
        }
        if self.cloud.publishing.is_under_way() {
            self.state.shell.exit_requested = false;
            self.state.shell.quit_while_publishing = true;
            return;
        }
        if self.quitting_waits_for_sending(ctx) {
            return;
        }
        // File > Exit asked about the unsaved work before it got here. The
        // latest runs are no unsaved work: they are written to the project
        // file now, as they would have been once the frame settled.
        // Runs the file could not take stay in the session, and the next start
        // puts them with the file's.
        #[cfg(not(target_arch = "wasm32"))]
        let _ = rspice_app_services::workbench::lifecycle::project_lifecycle::keep_results_before_leaving(
            &mut self.state,
        );

        log::info!("application exit requested — closing viewport");
        self.state.shell.exit_answered = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        self.state.shell.exit_requested = false;
    }
}

fn should_warn_before_browser_unload(
    schematic_dirty: bool,
    workspace_dirty: bool,
    in_live_session: bool,
) -> bool {
    schematic_dirty || workspace_dirty || in_live_session
}

/// The project of a live session's host is not kept with this window's own.
fn should_persist_application_state(state: &AppState) -> bool {
    !state.model.safe_mode.hosts_project()
}

/// Keep the open project's results store with it, and say that a full store stopped a run: one
/// line in the log and one finding, as a run whose volume filled says, and its outcome announced
/// again where the run had ended. An older run says it where it is listed, and a save names it.
#[cfg(target_arch = "wasm32")]
fn follow_browser_results_store(state: &mut AppState, ctx: &Context) {
    use rspice_app_state::diagnostics::{LogSeverity, LogSource};
    use rspice_app_state::state::run_store::browser;
    use rspice_app_state::workbench::app_state::diagnostic_store::run_notices::storage_stop_message;
    let project = state
        .platform
        .project_lifecycle
        .is_open()
        .then(|| state.model.workspace.content.project.id().to_string());
    rspice_app_services::workbench::lifecycle::project_lifecycle::sweep_browser_results_stores(
        project.clone(),
    );
    for (run_sequence, stop) in browser::follow(&mut state.model.simulation, project, ctx) {
        let run = state
            .model
            .simulation
            .retained
            .run_by_sequence(run_sequence);
        if let Some(run_id) = run.map(|run| run.run_id) {
            state.runs.run_watch.outcome_changed(run_id);
        }
        if !state.model.run_outcome_stands(run_sequence) {
            continue;
        }
        let line = format!("{}: {}", stop.analysis, storage_stop_message(&stop));
        state.record(LogSeverity::Error, LogSource::Run, line);
        let facts = state.slot_facts();
        state
            .model
            .publish_results_storage_stop(&stop, run_sequence, facts);
    }
}

#[cfg(target_arch = "wasm32")]
fn update_browser_before_unload_guard(has_unsaved_changes: bool) {
    use wasm_bindgen::JsCast as _;

    BROWSER_UNLOAD_DIRTY.with(|dirty| dirty.set(has_unsaved_changes));
    BROWSER_UNLOAD_LISTENER.with(|listener| {
        if listener.borrow().is_some() {
            return;
        }

        let Some(window) = web_sys::window() else {
            return;
        };
        let callback = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::BeforeUnloadEvent)>::new(
            |event: web_sys::BeforeUnloadEvent| {
                let dirty = BROWSER_UNLOAD_DIRTY.with(|state| state.get());
                if dirty {
                    event.prevent_default();
                    event.set_return_value(BROWSER_UNLOAD_WARNING);
                }
            },
        );
        if window
            .add_event_listener_with_callback("beforeunload", callback.as_ref().unchecked_ref())
            .is_ok()
        {
            *listener.borrow_mut() = Some(callback);
        }
    });
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
pub(crate) mod veriloga_design_tests;

#[cfg(test)]
mod accessible_mirror_tests;
#[cfg(test)]
mod pane_focus_tests;

#[cfg(test)]
pub(crate) mod veriloga_interface_tests;

#[cfg(test)]
mod part_sweep_flow_tests;
#[cfg(test)]
pub(crate) mod run_flow_tests;
#[cfg(test)]
pub(crate) mod veriloga_flow_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_app_state::state::write_policy::OpenedReadOnly;
    use rspice_app_state::state::{
        CellViewRef, ComponentType, ConfigurationBlackBoxPolicy, ConfigurationModelProfile,
        ConfigurationSetCatalog, ConfigurationSetDefinition, Point, SchematicState,
        UnresolvedBindingPolicy,
    };
    use rspice_design::drc::{DrcLocation, DrcResult, DrcSeverity, DrcViolation, DrcViolationType};
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// A frame in which the window's title-bar close was pressed, and the
    /// commands it sent the window.
    fn close_frame(ctx: &Context, app: &mut RSpiceApp) -> Vec<egui::ViewportCommand> {
        let input = egui::RawInput {
            viewports: std::iter::once((
                egui::ViewportId::ROOT,
                egui::ViewportInfo {
                    events: vec![egui::ViewportEvent::Close],
                    ..Default::default()
                },
            ))
            .collect(),
            ..Default::default()
        };
        let mut output = ctx.run_headless(input, |ui| app.prepare_frame(ui.ctx()));
        output
            .viewport_output
            .remove(&egui::ViewportId::ROOT)
            .map(|viewport| viewport.commands)
            .unwrap_or_default()
    }

    /// The title bar's close asks about unsaved work as File > Exit does and
    /// keeps the window open meanwhile. Once the exit is answered, the close
    /// it sends goes through without asking again.
    #[test]
    fn the_title_bar_close_asks_what_file_exit_asks() {
        use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationAction;

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        app.state.model.schematic.add_component(
            rspice_app_state::state::ComponentType::Resistor,
            rspice_app_state::state::Point::origin(),
        );
        assert!(
            rspice_app_services::workbench::lifecycle::project_lifecycle::has_unsaved_changes_fresh(
                &app.state
            ),
            "the fixture holds unsaved work"
        );

        let commands = close_frame(&ctx, &mut app);
        assert!(commands.contains(&egui::ViewportCommand::CancelClose));
        assert_eq!(
            app.state.workbench.confirmation_dialog.pending_action,
            Some(ConfirmationAction::Exit)
        );
        assert!(!app.state.shell.exit_requested, "nothing closes unasked");

        // The reader answered; the exit closes the window.
        app.state.workbench.confirmation_dialog.pending_action = None;
        app.state.shell.exit_requested = true;
        app.process_exit_request(&ctx);
        assert!(app.state.shell.exit_answered);
        close_frame(&ctx, &mut app);
        assert_eq!(
            app.state.workbench.confirmation_dialog.pending_action, None,
            "the exit's own close does not ask again"
        );
    }

    #[test]
    fn window_rendering_preserves_primary_drawers_and_console_expansion() {
        use rspice_app_design::workbench::design::commands::DesignCommand;
        use rspice_app_workbench::workbench::state::workbench_session::Drawer;

        let ctx = Context::default();
        let mut app = RSpiceApp::test_instance();
        app.execute_command_key(DesignCommand::PlaceInstance.key());
        assert_eq!(app.state.workbench.drawer, Some(Drawer::Navigator));
        app.state.workbench.console_maximized = true;

        for _ in 0..3 {
            app.render_secondary_application_windows(&ctx);
            assert_eq!(app.state.workbench.drawer, Some(Drawer::Navigator));
            assert!(app.state.workbench.console_maximized);
        }
    }

    #[test]
    fn window_projection_retains_independent_transient_panels_without_persisting_them() {
        use rspice_app_state::workbench::workspace::Workspace;
        use rspice_app_workbench::workbench::state::workbench_session::Drawer;

        let mut app = RSpiceApp::test_instance();
        let primary = app.state.workbench.window_session.primary();
        let layout = app.state.workbench.current_workspace_layout();
        let secondary = app.state.workbench.window_session.create_window(
            "Secondary design",
            Workspace::Design,
            layout,
            true,
        );
        app.state
            .workbench
            .window_session
            .state_mut(secondary)
            .unwrap()
            .synchronize_chrome_with_primary = true;
        app.state.workbench.drawer = Some(Drawer::Navigator);
        app.state.workbench.console_maximized = true;
        app.capture_application_window_projection(primary);

        assert!(app.project_application_window(secondary, layout));
        assert_eq!(app.state.workbench.drawer, None);
        assert!(!app.state.workbench.console_maximized);
        app.state.workbench.drawer = Some(Drawer::Inspector);
        app.capture_application_window_projection(secondary);

        for _ in 0..3 {
            assert!(app.project_application_window(primary, layout));
            assert_eq!(app.state.workbench.drawer, Some(Drawer::Navigator));
            assert!(app.state.workbench.console_maximized);
            assert!(app.project_application_window(secondary, layout));
            assert_eq!(app.state.workbench.drawer, Some(Drawer::Inspector));
            assert!(!app.state.workbench.console_maximized);
        }

        let window = app.state.workbench.window_session.state(primary).unwrap();
        let saved = serde_json::to_value(window).unwrap();
        assert!(saved.get("drawer").is_none());
        assert!(saved.get("console_maximized").is_none());
        let restored: rspice_app_workbench::workbench::lifecycle::window_session::ApplicationWindowState =
            serde_json::from_value(saved).unwrap();
        assert_eq!(restored.drawer, None);
        assert!(!restored.console_maximized);
        assert_eq!(restored.layout, window.layout);
    }

    #[test]
    fn portrait_toolbar_shelf_search_and_canvas_placement_work_across_frames() {
        use crate::workbench::commands::vocabulary::ShellCommand;
        use rspice_app_state::state::Tool;
        use rspice_app_workbench::workbench::state::workbench_session::Drawer;

        struct Fixture {
            ctx: Context,
            app: RSpiceApp,
        }
        impl Fixture {
            fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
                let Self { ctx, app } = self;
                ctx.run_headless(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(820.0, 1180.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        app.handle_shortcuts(ui.ctx());
                        app.render_frame_chrome(ui);
                        app.render_secondary_application_windows(ui.ctx());
                        app.render_frame_dialogs(ui.ctx());
                    },
                )
            }
        }
        fn target(output: &egui::FullOutput, label: &str) -> egui::Pos2 {
            let nodes = &output
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes;
            let bounds = nodes
                .iter()
                .find_map(|(_, node)| {
                    node.label()
                        .is_some_and(|name| name.starts_with(label))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| {
                    panic!(
                        "missing {label}: {:?}",
                        nodes
                            .iter()
                            .filter_map(|(_, node)| node.label())
                            .collect::<Vec<_>>()
                    )
                });
            egui::pos2(
                ((bounds.x0 + bounds.x1) * 0.5) as f32,
                ((bounds.y0 + bounds.y1) * 0.5) as f32,
            )
        }
        fn click(at: egui::Pos2) -> Vec<egui::Event> {
            vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        }

        for via_keyboard in [true, false] {
            let ctx = Context::default();
            rspice_app_workbench::ui::Theme::default().apply(&ctx);
            ctx.enable_accesskit();
            let mut fixture = Fixture {
                ctx,
                app: RSpiceApp::test_instance(),
            };
            fixture.frame(Vec::new());
            let output = fixture.frame(Vec::new());
            if via_keyboard {
                rspice_schematic_editor::view::canvas::request_focus(&fixture.ctx);
                let press = egui::Event::Key {
                    key: egui::Key::I,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::SHIFT,
                };
                let text = egui::Event::Text("I".to_owned());
                // Match the input adapter used by this build; browser ordering
                // is also exercised directly by the input-boundary tests.
                fixture.frame(if cfg!(target_arch = "wasm32") {
                    vec![text, press]
                } else {
                    vec![press, text]
                });
                fixture.frame(vec![egui::Event::Key {
                    key: egui::Key::I,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::SHIFT,
                }]);
            } else {
                fixture.frame(click(target(&output, "Place instance")));
            }
            fixture.frame(Vec::new());
            assert_eq!(fixture.app.state.workbench.drawer, Some(Drawer::Navigator));
            assert!(
                fixture.app.state.design.placement_query.is_empty(),
                "the opening shortcut must not become search text: {:?}",
                fixture.app.state.design.placement_query
            );
            let output = fixture.frame(vec![egui::Event::Text("resistor".to_owned())]);
            assert_eq!(fixture.app.state.design.placement_query, "resistor");
            fixture.frame(click(target(&output, "Resistor")));
            assert_eq!(fixture.app.state.workbench.drawer, None);
            assert_eq!(
                fixture.app.state.model.schematic.session.editor.tool,
                Tool::Place(ComponentType::Resistor)
            );
            fixture.frame(Vec::new());
            let output = fixture.frame(Vec::new());
            let tree = output.platform_output.accesskit_update.as_ref().unwrap();
            assert!(
            tree.nodes
                .iter()
                .any(|(id, node)| *id == tree.focus && node.label() == Some("Schematic canvas")),
            "the canvas receives keyboard focus after selection; focused node: {:?}",
            tree.nodes
                .iter()
                .find(|(id, _)| *id == tree.focus)
                .map(|(_, node)| (node.label(), node.role()))
        );
            assert!(
                fixture
                    .app
                    .state
                    .model
                    .schematic
                    .document()
                    .components
                    .is_empty()
            );
            fixture.frame(click(target(&output, "Schematic canvas")));
            assert_eq!(
                fixture
                    .app
                    .state
                    .model
                    .schematic
                    .document()
                    .components
                    .len(),
                1
            );

            // A new modal task supersedes a still-pending placement focus request.
            rspice_schematic_editor::view::canvas::request_focus(&fixture.ctx);
            fixture
                .app
                .execute_command_key(ShellCommand::CommandPalette.key());
            fixture.frame(Vec::new());
            fixture.frame(Vec::new());
            fixture.frame(vec![egui::Event::Text("help".to_owned())]);
            assert_eq!(fixture.app.state.workbench.command_palette.query, "help");
            assert_eq!(
                fixture
                    .app
                    .state
                    .model
                    .schematic
                    .document()
                    .components
                    .len(),
                1
            );
        }
    }

    /// The application root moves by value through the same debug fixture
    /// chains as the state it embeds, on the same 2 MiB Windows test-thread
    /// stacks, so its own inline members (controllers, runtimes) carry the
    /// same discipline: growth lands behind a `Box`. The state's side of the
    /// budget, with its per-field weight table, lives beside the `AppState`
    /// declaration.
    #[test]
    fn application_root_stays_inside_its_inline_stack_budget() {
        const APP_INLINE_BUDGET: usize = 40 * 1024;
        let app = std::mem::size_of::<RSpiceApp>();
        assert!(
            app <= APP_INLINE_BUDGET,
            "RSpiceApp is {app} bytes inline (budget {APP_INLINE_BUDGET}); test fixtures move \
             it by value through helper chains, so box the member that grew"
        );
    }

    fn runnable_state() -> AppState {
        let mut state = AppState::default();
        // These readiness tests isolate schematic/DRC policy. Project-owned
        // behavioral sources have their own compile-before-run contract.
        state.model.workspace.content.project_sources = Default::default();
        state
            .model
            .schematic
            .add_component(ComponentType::Resistor, Point::new(0, 0));
        assert!(
            state
                .model
                .sim_setup
                .stable_analysis_plan()
                .is_ok_and(|plan| plan.instances().iter().any(|instance| instance.enabled())),
            "default plan should contain a runnable analysis instance"
        );
        state
    }

    fn schematic_readiness(state: &AppState) -> Option<String> {
        rspice_app_runs::workbench::app_state::run_preflight::run_preflight_block_reason(
            &state.model.settings_in_force(),
            &state.model.workspace,
            &state.model.schematic,
            &state.model.model_library_manager,
            &state.model.nominal_sections(),
            state.current_blocking_drc_result(),
        )
    }

    fn drc_result(violation_type: DrcViolationType, severity: Option<DrcSeverity>) -> DrcResult {
        let mut result = DrcResult::new();
        let mut violation = DrcViolation::new(
            1,
            violation_type,
            violation_type.description(),
            DrcLocation::Global,
        );
        if let Some(severity) = severity {
            violation.severity = severity;
        }
        result.add_violation(violation);
        result.completed = true;
        result
    }

    fn publish_drc_result(state: &mut AppState, result: DrcResult) {
        state
            .publish_active_design_check_result(result)
            .expect("test DRC receipt must publish");
    }

    fn configure_alternate_simulation_root(
        state: &mut AppState,
        root: CellViewRef,
        schematic: SchematicState,
    ) {
        state
            .model
            .workspace
            .insert_schematic_editor(root.key(), schematic);
        let mut catalog = ConfigurationSetCatalog::default();
        catalog
            .create(ConfigurationSetDefinition {
                name: "Configured run root".to_owned(),
                root,
                dut_path: "/".to_owned(),
                executable_view_policy: vec!["schematic".to_owned()],
                stop_views: Vec::new(),
                unresolved_policy: UnresolvedBindingPolicy::BlockNetlist,
                black_box_policy: ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
                overrides: Vec::new(),
                cell_bindings: Vec::new(),
                model_profile: ConfigurationModelProfile::ProjectRunSetSections,
                owner: "Local project".to_owned(),
            })
            .expect("valid alternate configuration");
        state
            .model
            .workspace
            .content
            .replace_configuration_sets(catalog)
            .expect("materialized alternate root publishes");
    }

    #[test]
    fn frame_topology_edits_drop_preflight_authority_at_one_central_boundary() {
        let mut app = RSpiceApp::test_instance();
        app.state.runs.preflight.report =
            Some(rspice_app_state::state::PreflightReport::retained_for_test(
                app.state.model.workspace.content.project.revision().get(),
            ));
        let before = FrameSimulationInput::capture(&app.state);

        app.state.model.schematic.bump_topology_version();
        app.invalidate_simulation_preflight_after_frame_edit(&before);

        assert!(app.state.runs.preflight.report.is_none());
    }

    #[test]
    fn run_readiness_blocks_current_drc_errors_for_generated_schematic_runs() {
        let mut state = runnable_state();
        publish_drc_result(
            &mut state,
            drc_result(DrcViolationType::MissingGround, None),
        );

        assert!(
            state.simulation_run_block_reason().is_some(),
            "current error-level DRC results must block schematic simulation"
        );
    }

    #[test]
    fn legacy_drc_projection_is_never_execution_authority() {
        let mut state = runnable_state();
        state.model.design_checks.drc_results =
            Some(drc_result(DrcViolationType::MissingGround, None));
        state.model.design_checks.drc_checked_version = state.model.schematic.topology_version();

        assert!(
            schematic_readiness(&state).is_none(),
            "a presentation-only result without an exact cell/view receipt must not block"
        );
    }

    #[test]
    fn run_readiness_allows_stale_or_warning_only_drc_results() {
        let mut state = runnable_state();
        publish_drc_result(
            &mut state,
            drc_result(DrcViolationType::MissingGround, None),
        );
        state
            .model
            .schematic
            .add_component(ComponentType::Resistor, Point::new(20, 20));
        assert!(
            schematic_readiness(&state).is_none(),
            "stale DRC results should not block after schematic edits"
        );

        publish_drc_result(
            &mut state,
            drc_result(DrcViolationType::UnconnectedPin, Some(DrcSeverity::Warning)),
        );
        assert!(
            schematic_readiness(&state).is_none(),
            "warning-only DRC results should not block simulation"
        );
    }

    #[test]
    fn run_readiness_uses_the_configured_root_not_the_active_editor() {
        let mut state = runnable_state();
        // The editor's check is published while its design projects, as a
        // check that ran was; the root is configured elsewhere after it.
        publish_drc_result(
            &mut state,
            drc_result(DrcViolationType::MissingGround, None),
        );
        let root = CellViewRef::new("user", "configured", "schematic");
        let mut configured = SchematicState::default();
        configured.add_component(ComponentType::Resistor, Point::new(40, 20));
        configure_alternate_simulation_root(&mut state, root, configured);

        assert!(
            schematic_readiness(&state).is_none(),
            "an unrelated active-editor DRC receipt must not block the configured root"
        );
    }

    #[test]
    fn run_readiness_rejects_an_empty_configured_root_even_when_the_editor_is_populated() {
        let mut state = runnable_state();
        let root = CellViewRef::new("user", "configured", "schematic");
        configure_alternate_simulation_root(&mut state, root, SchematicState::default());

        let reason = state
            .simulation_run_preflight_block_reason()
            .expect("empty configured root must block");
        assert_eq!(
            reason,
            "'configured' has no parts yet; place one before running."
        );
    }

    #[test]
    fn unreferenced_veriloga_source_never_blocks_schematic_run_readiness() {
        let mut state = runnable_state();
        state
            .model
            .workspace
            .content
            .project_sources
            .insert_bundle(
                rspice_app_state::state::ProjectSourceBundle::try_new(
                    rspice_app_state::state::ProjectSourceOwner::cell_view(CellViewRef::new(
                        "behavioral",
                        "unreferenced",
                        "veriloga",
                    )),
                    "unreferenced.va",
                    "module unreferenced; endmodule\n",
                    [],
                    [],
                )
                .expect("valid unreferenced source"),
            )
            .expect("unique cell-view source");
        assert!(!state.model.workspace.content.project_sources.is_empty());

        assert!(
            schematic_readiness(&state).is_none(),
            "only an executable deck that references project Verilog-A may require its runtime"
        );
    }

    #[test]
    fn run_readiness_refuses_a_file_with_sections_and_none_chosen() {
        let mut state = runnable_state();
        assert_eq!(
            state.simulation_run_preflight_block_reason(),
            None,
            "a typical plan runs on the built-in models"
        );
        assert!(state.simulation_run_block_reason().is_none());

        let file = state
            .model
            .model_library_manager
            .load_library_bytes(
                "corners.lib",
                b".lib typical\n.model dx d(is=1e-14)\n.endl typical\n".to_vec(),
                None,
            )
            .expect("the corner file loads");
        state
            .model
            .sim_setup
            .model_file_choices
            .push(rspice_app_state::state::model_library::ModelFileChoice::unchosen(&file));

        let reason = state
            .simulation_run_preflight_block_reason()
            .expect("the file's section is not chosen");
        assert!(
            reason.contains(&format!("Choose a section for {file}")),
            "{reason}"
        );
        assert!(state.simulation_run_block_reason().is_some());
    }

    #[test]
    fn browser_unload_warning_tracks_schematic_or_workspace_dirty_state() {
        assert!(!should_warn_before_browser_unload(false, false, false));
        assert!(should_warn_before_browser_unload(true, false, false));
        assert!(should_warn_before_browser_unload(false, true, false));
        assert!(should_warn_before_browser_unload(true, true, false));
        assert!(should_warn_before_browser_unload(false, false, true));
    }

    /// eframe saves the session between frames at the interval the
    /// application asks for, on the desktop and in the browser alike. No
    /// interval is asked for, whatever the autosave interval: no frame
    /// encodes the session, which is kept when the application closes or its
    /// page is left.
    #[test]
    fn no_frame_is_followed_by_a_session_save() {
        for minutes in [0, 2, 5, 10] {
            let mut app = RSpiceApp::test_instance();
            app.state.platform.autosave_minutes = minutes;
            assert_eq!(
                eframe::App::auto_save_interval(&app),
                std::time::Duration::MAX
            );
        }
    }

    #[test]
    fn a_guest_never_keeps_the_hosts_project_with_the_session() {
        let mut state = AppState::default();
        assert!(should_persist_application_state(&state));

        for may_keep_copy in [true, false] {
            state
                .model
                .set_opened_read_only(Some(OpenedReadOnly::LiveSession {
                    host: "Ada".to_owned(),
                    may_keep_copy,
                }));
            assert!(!should_persist_application_state(&state));
        }
    }

    #[test]
    fn application_modal_gate_covers_every_app_level_modal_owner() {
        let mut state = AppState::default();
        assert!(!state.application_modal_open());

        state.settings.preferences_open = true;
        assert!(state.application_modal_open());
        state.settings.preferences_open = false;

        state.model.sim_setup.session.palette_open = true;
        assert!(state.application_modal_open());
        state.model.sim_setup.session.palette_open = false;

        state.design.tabbed_property_dialog.open = true;
        assert!(state.application_modal_open());
        state.design.tabbed_property_dialog.open = false;

        state.workbench.workspace = rspice_app_state::workbench::workspace::Workspace::Netlist;
        state.code.netlist.comparison_dialog.open = true;
        assert!(state.application_modal_open());
        state.code.netlist.comparison_dialog.open = false;

        state.code.netlist.export_dialog.open = true;
        assert!(state.application_modal_open());
        state.code.netlist.export_dialog.open = false;

        state.project.project_launcher_open = true;
        assert!(state.application_modal_open());
    }

    #[test]
    fn direct_command_palette_and_help_routes_restore_their_dialog_owners() {
        use rspice_app_workbench::workbench::routing::{
            navigation::RouteTransitionSource, surface_catalog::SurfaceId,
            surface_route::SurfaceRoute,
        };

        let mut app = RSpiceApp::test_instance();
        app.state.workbench.replace_route(
            SurfaceRoute::surface(SurfaceId::CommandPalette),
            RouteTransitionSource::Restore,
        );
        app.synchronize_route_owned_dialogs();
        assert!(app.state.workbench.command_palette.open);
        assert!(app.state.workbench.command_palette.route_owned);

        app.state.workbench.replace_route(
            SurfaceRoute::surface(SurfaceId::HelpCenter),
            RouteTransitionSource::BrowserPop,
        );
        app.synchronize_route_owned_dialogs();
        assert!(!app.state.workbench.command_palette.open);
        assert!(app.state.shell.help_center.open);
        assert!(app.state.shell.help_center.route_owned);
        assert_eq!(
            app.state.shell.help_center.page,
            crate::workbench::app::HelpCenterPage::LegalPrivacy,
            "the help-center route opens on the legal notices, its one page"
        );

        app.state.workbench.replace_route(
            SurfaceRoute::surface(SurfaceId::Design),
            RouteTransitionSource::BrowserPop,
        );
        app.synchronize_route_owned_dialogs();
        assert!(!app.state.shell.help_center.open);
    }

    #[test]
    fn route_owned_transient_close_returns_to_source_or_safe_workspace() {
        use rspice_app_workbench::workbench::routing::{
            navigation::RouteTransitionSource, surface_catalog::SurfaceId,
            surface_route::SurfaceRoute,
        };

        let source = SurfaceRoute::surface(SurfaceId::Design);
        let palette = SurfaceRoute::surface(SurfaceId::CommandPalette);
        let mut state = AppState::default();
        state
            .workbench
            .navigate(palette, RouteTransitionSource::User);
        state.close_route_owned_transient(SurfaceId::CommandPalette);
        assert_eq!(state.workbench.current_route(), source);

        let mut direct = AppState::default();
        direct.workbench.replace_route(
            SurfaceRoute::surface(SurfaceId::HelpCenter),
            RouteTransitionSource::Restore,
        );
        direct.close_route_owned_transient(SurfaceId::HelpCenter);
        assert_eq!(direct.workbench.current_route(), source);
    }

    #[test]
    fn application_state_round_trips_through_eframe_storage() {
        #[derive(Default)]
        struct MemoryStorage(std::collections::HashMap<String, String>);

        impl eframe::Storage for MemoryStorage {
            fn get_string(&self, key: &str) -> Option<String> {
                self.0.get(key).cloned()
            }

            fn set_string(&mut self, key: &str, value: String) {
                self.0.insert(key.to_owned(), value);
            }

            fn remove_string(&mut self, key: &str) {
                self.0.remove(key);
            }

            fn flush(&mut self) {}
        }

        let mut expected = AppState::default();
        let mut storage = MemoryStorage::default();
        expected.store_session(&mut storage);
        let restored = AppState::restore_eframe_session(&storage)
            .expect("RSpice must be able to restore a session it just saved");

        assert_eq!(
            restored.model.workspace.content.project.id(),
            expected.model.workspace.content.project.id()
        );
        assert_eq!(
            restored.model.schematic.document().components,
            expected.model.schematic.document().components
        );
        assert_eq!(
            restored.model.schematic.document().wires,
            expected.model.schematic.document().wires
        );
        assert_eq!(restored.model.log_buffer.entries().count(), 0);

        // A session that will not decode starts a new one, and says so in
        // words: the decoder's position and expectation stay out of it.
        eframe::Storage::set_string(&mut storage, eframe::APP_KEY, "(not a session".to_owned());
        let replaced = AppState::restore_eframe_session(&storage).expect("a stored session");
        let entries: Vec<_> = replaced.model.log_buffer.entries().collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].severity,
            rspice_app_state::diagnostics::LogSeverity::Warning
        );
        assert_eq!(
            entries[0].message,
            "The previous session could not be restored, so a new one was started. \
             Saved projects are unchanged."
        );
    }
}
