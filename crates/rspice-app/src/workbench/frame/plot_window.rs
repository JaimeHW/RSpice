//! The plot's own window: the dock's Plot page popped out beside the main
//! window, for a second monitor, as ViVA's graph window and ADS's Data
//! Display stand beside the schematic.
//!
//! It holds the plot alone. It is not an application window: it takes no
//! documents, is not one of Window's windows and draws none of the
//! workbench's chrome. It opens without taking the keyboard from the page,
//! and stays beside every page, Results included, until the reader closes
//! it or docks the plot. The keys typed into it act on the plot, as on a
//! sheet in Results, and Run and the application's other keys act from it
//! as from the main window; the drawing's own keys act only from there.

use egui::{Context, ViewportBuilder, ViewportCommand, WindowLevel};
use rspice_app_results::workbench::documents::result_document::note_plot_window_focus;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::ui::tokens::Tokens;
use rspice_app_workbench::workbench::docks::console::CONSOLE_BODY_PADDING_TOP;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_app_workbench::workbench::state::workbench_session::PlotWindow;
use rspice_results_ui::session::WindowResultsView;

use crate::workbench::RSpiceApp;

impl RSpiceApp {
    /// Draw the plot's own window while the plot stands in it, the reader
    /// has not closed it and the project holds a result to plot, in front
    /// of whatever page the main window shows. A frame that does not draw
    /// it closes it; the next one that does opens it where it last stood.
    pub(crate) fn render_plot_window(&mut self, ctx: &Context) {
        let shown = self.state.workbench.plot_window_open()
            && self.state.platform.project_lifecycle.is_open()
            && self
                .state
                .model
                .simulation
                .retained
                .has_retained_result_dataset();
        if !shown {
            self.state.workbench.plot_window_results = None;
            return;
        }
        let id = PlotWindow::viewport_id();
        let (opening, main) = ctx.input(|input| {
            (
                !input.raw.viewports.contains_key(&id),
                input.viewport().outer_rect,
            )
        });
        let placement = self.state.workbench.plot_window.placement(opening, main);
        let cell = rspice_app_design::workbench::chrome::title_bar::design::window_title_cell(
            &self.state.model,
        );
        let mut builder = ViewportBuilder::default()
            .with_title(format!("Plot \u{b7} {cell}"))
            .with_min_inner_size(placement.min_inner_size)
            .with_active(false);
        if let Some(position) = placement.position {
            builder = builder.with_position(position);
        }
        if let Some(size) = placement.inner_size {
            builder = builder.with_inner_size(size);
        }
        // A probe brings a minimized window back and lifts it in front of
        // the main window for one frame, as Virtuoso's Direct Plot raises its
        // waveform window; a run updates it where it stands. Neither gives it
        // the keyboard.
        let restore = std::mem::take(&mut self.state.workbench.plot_window_restore);
        let lifted = std::mem::replace(&mut self.state.workbench.plot_window_raised, restore);
        let run_plan = self.command_availability(ids::RUN_SIMULATION);
        let results_sheet = self.enter_plot_window_view();
        self.state.workbench.drawing_plot_window = true;
        let info = ctx.show_viewport_immediate(id, builder, |ui, class| {
            let info = ui
                .ctx()
                .input(|input| input.raw.viewports.get(&id).cloned());
            if restore
                && info
                    .as_ref()
                    .is_some_and(|info| info.minimized == Some(true))
            {
                ui.ctx()
                    .send_viewport_cmd_to(id, ViewportCommand::Minimized(false));
            }
            if restore {
                ui.ctx().send_viewport_cmd_to(
                    id,
                    ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop),
                );
            } else if lifted {
                ui.ctx()
                    .send_viewport_cmd_to(id, ViewportCommand::WindowLevel(WindowLevel::Normal));
            }
            // A native window has keys of its own, read before the plot
            // draws as the main window reads its keys before its page.
            if class != egui::ViewportClass::EmbeddedWindow {
                let focused = ui.ctx().memory(|memory| memory.focused().is_some());
                let main = note_plot_window_focus(&mut self.state.results.results, focused);
                self.dispatch_shortcut_keys(ui.ctx());
                note_plot_window_focus(&mut self.state.results.results, main);
            }
            plot(ui, self, run_plan);
            info
        });
        self.state.workbench.drawing_plot_window = false;
        self.leave_plot_window_view(results_sheet);
        if restore {
            ctx.request_repaint();
        }
        let Some(info) = info else {
            return;
        };
        let workbench = &mut self.state.workbench;
        if workbench.plot_in_window() {
            workbench.plot_window.observe(&info);
        }
        // Closing the window puts the plot away, as collapsing the dock does:
        // the next run says so in the status bar and offers Show plot, which
        // opens the window again where it stood.
        if info.close_requested() {
            workbench.close_plot_window();
        }
    }

    /// Put the plot window's own place in Results on screen for it while
    /// Results draws its sheet in the main window from the same result
    /// state, and return Results' place to put back once the window is
    /// drawn. The window plots the run Results shows, so a run that lands
    /// meanwhile lands in both. Beside any other page the window and the
    /// main window read one place, the window's.
    fn enter_plot_window_view(&mut self) -> Option<(WindowResultsView, PaneContext)> {
        let simulation = &mut self.state.model.simulation;
        let results = &mut self.state.results.results;
        let kept = self.state.workbench.plot_window_results.take();
        let beside_results = self.state.workbench.workspace == Workspace::Results;
        let sheet = results.window_view(simulation);
        let pane = results.session.persistent_pane_context;
        if kept.is_none() && !beside_results {
            return None;
        }
        // The window keeps its place in the run, never the run: that is the
        // one Results shows, which a run made since may have taken.
        let mut view = kept.unwrap_or_else(|| sheet.clone());
        if view.run != sheet.run {
            view.run = sheet.run;
            view.analysis = sheet.analysis;
        }
        view.quick_view_run = sheet.quick_view_run;
        results.show_window_view(simulation, &view);
        if !beside_results {
            return None;
        }
        Some((sheet, pane))
    }

    /// Keep the plot window's place in Results and put back the place
    /// [`Self::enter_plot_window_view`] returned, when it returned one.
    fn leave_plot_window_view(&mut self, sheet: Option<(WindowResultsView, PaneContext)>) {
        let Some((sheet, pane)) = sheet else {
            return;
        };
        let simulation = &mut self.state.model.simulation;
        let results = &mut self.state.results.results;
        self.state.workbench.plot_window_results = Some(results.window_view(simulation));
        results.show_window_view(simulation, &sheet);
        results.session.persistent_pane_context = pane;
    }
}

/// The pane of a saved result document Results reads through, which the
/// plot, a quick view of the run, lets go of as it draws.
type PaneContext = Option<rspice_results_ui::session::PersistentPaneContext>;

/// The window's one page: the Plot page, on the dock's well, inset at its
/// top as the dock insets it under its strip.
fn plot(
    ui: &mut egui::Ui,
    app: &mut RSpiceApp,
    run_plan: rspice_app_workbench::workbench::framework::command_registry::CommandAvailability,
) {
    let t = Tokens::get(ui.ctx());
    let window = ui.max_rect();
    ui.painter().rect_filled(window, 0.0, t.color.bg_inset);
    ui.spacing_mut().item_spacing.y = 0.0;
    let content = egui::Rect::from_min_max(
        egui::pos2(window.left(), window.top() + CONSOLE_BODY_PADDING_TOP),
        window.right_bottom(),
    );
    let page = ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(content)
            .layout(egui::Layout::top_down(egui::Align::Min)),
        |ui| {
            rspice_app_results::workbench::documents::result_document::show_plot_page(
                ui,
                &mut app.state.results_parts().with_run_plan(run_plan),
            );
        },
    );
    ui.ctx().accesskit_node_builder(page.response.id, |node| {
        node.set_role(egui::accesskit::Role::TabPanel);
        node.set_label("Plot");
        node.set_bounds(egui::accesskit::Rect {
            x0: content.min.x.into(),
            y0: content.min.y.into(),
            x1: content.max.x.into(),
            y1: content.max.y.into(),
        });
    });
}
