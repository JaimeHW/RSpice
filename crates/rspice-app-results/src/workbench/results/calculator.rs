//! The waveform calculator as a modeless floating tool.
//!
//! A calculator over simulation results is something you keep open *while*
//! reading the plot: you place a cursor, read a value, refine the
//! expression. A modal dialog forbids exactly that, so the calculator is a
//! floating tool that never blocks the workspace beneath it.

mod composer;
mod panel;

use egui::{Context, Ui};

use crate::ui::icons::Icon;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::IconButton;
use crate::workbench::app_state::session::calculator::CalculatorPanel;
use crate::workbench::documents::result_document::ResultsParts;
use crate::workbench::framework::feature::Cx;
use crate::workbench::results::ResultsFeature;
use crate::workbench::state::WorkbenchSession;

const TITLE: &str = "Waveform calculator";
/// The kit dialog's header, body and footer measures, so the tool reads as
/// one of the dialogs while staying modeless.
const HEADER_HEIGHT: f32 = 48.0;
const EDGE: i8 = 12;
const FOOTER_VERTICAL: i8 = 10;
/// Inset from the workspace's lower-right corner on first open.
const TOOL_MARGIN: f32 = 12.0;
/// The window's body: the catalogue beside the form or the result.
const WINDOW_BODY: f32 = 860.0;
const WINDOW_CATALOGUE: f32 = 360.0;
const WINDOW_PANES: f32 = 320.0;

/// Show the calculator when it is open. Modeless: the workspace behind it
/// stays live, so cursors can be placed and traces read while an expression
/// is being composed.
///
/// It wears the kit dialog's chrome (title left, close target right, a
/// footer holding the verbs) and opens in the lower right of the workspace,
/// held between the toolbar and the status bar. It was an egui window with
/// egui's centred title, 372 pt wide for a 244 pt signal rail, so the
/// function list drew over itself, and it was placed by a height it did not
/// have, so its footer ran off the bottom of a 1440 x 900 window.
pub(super) fn show(cx: &mut Cx<'_, ResultsFeature>, ctx: &Context) {
    if !cx.state.waveform_calculator_dialog {
        return;
    }
    let t = Tokens::get(ctx);
    let workspace = workspace_rect(ctx, cx.wb, cx.platform.project_lifecycle.is_open());
    let body_width = WINDOW_BODY;
    let id = egui::Id::new("workbench.calculator-tool");
    // Esc closes the tool while the reader is in it, as it closes a dialog.
    // Read before the frame's widgets run: the expression field gives up
    // focus to the same key.
    let escaped = ctx.input(|input| input.key_pressed(egui::Key::Escape))
        && ctx
            .memory(|memory| memory.focused())
            .and_then(|focused| ctx.read_response(focused))
            .is_some_and(|focused| focused.layer_id == egui::LayerId::new(egui::Order::Middle, id));

    let mut closed = false;
    egui::Window::new(TITLE)
        .id(id)
        .title_bar(false)
        .pivot(egui::Align2::RIGHT_BOTTOM)
        .default_pos(workspace.right_bottom() - egui::vec2(TOOL_MARGIN, TOOL_MARGIN))
        .constrain_to(workspace)
        .resizable(false)
        .collapsible(false)
        .frame(
            egui::Frame::new()
                .fill(t.color.bg_panel)
                .stroke(egui::Stroke::new(1.0, t.color.border_strong))
                .corner_radius(t.radius_lg)
                .inner_margin(egui::Margin::ZERO)
                .shadow(t.shadow()),
        )
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            closed = header(ui, &t);
            body(ui, cx, body_width);
        });
    if closed || escaped {
        cx.state.waveform_calculator_dialog = false;
    }
}

/// The part of the window the workspace owns: under the title bar and the
/// toolbar, over the status bar. The tool never covers the menus.
fn workspace_rect(ctx: &Context, wb: &WorkbenchSession, project_open: bool) -> egui::Rect {
    let screen = ctx.content_rect();
    // The bar heights read here depend on the viewport and the pointer, not
    // on the strips or docks the remaining arguments describe.
    let layout = crate::workbench::layout::LayoutSpec::resolve_for_shell(
        screen.width(),
        screen.height(),
        wb.coarse_pointer,
        true,
        false,
        project_open,
        crate::workbench::layout::SurfaceDocks::BOTH,
        wb,
    );
    egui::Rect::from_min_max(
        egui::pos2(
            screen.left(),
            screen.top() + layout.title_bar_height + layout.toolbar_height,
        ),
        egui::pos2(screen.right(), screen.bottom() - layout.status_bar_height),
    )
}

/// The kit dialog's header: the title on the body's left edge, the close
/// target on its right edge, a hairline under both. Returns whether the
/// close target was clicked.
fn header(ui: &mut Ui, t: &Tokens) -> bool {
    let mut closed = false;
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(EDGE, 0))
        .show(ui, |ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), HEADER_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_height(HEADER_HEIGHT);
                    ui.label(
                        egui::RichText::new(TITLE)
                            .font(theme::sans(tokens::FS_3, FontWeight::SemiBold))
                            .color(t.color.text),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        closed = IconButton::new(Icon::Close)
                            .size(28.0, 27.0)
                            .tooltip("Close (Esc)")
                            .show(ui)
                            .clicked();
                    });
                },
            );
        });
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.cursor().top(),
        egui::Stroke::new(1.0, t.color.border),
    );
    closed
}

fn body(ui: &mut Ui, cx: &mut Cx<'_, ResultsFeature>, body_width: f32) {
    let t = Tokens::get(ui.ctx());
    let cursors = cx.state.results.session.cursors;

    egui::Frame::new()
        .inner_margin(egui::Margin::same(EDGE))
        .show(ui, |ui| {
            ui.set_width(body_width);
            let (panel, simulation) = (&mut cx.state.calculator_panel, &cx.model.simulation);
            panel.expression_line(ui, body_width, simulation, cursors);
        });
    rule(ui, &t);
    // The catalogue beside the open form, else the value per member over
    // the history.
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        let (panel, simulation) = (&mut cx.state.calculator_panel, &cx.model.simulation);
        column(ui, egui::vec2(WINDOW_CATALOGUE, WINDOW_PANES), |ui| {
            ui.add_space(8.0);
            panel.catalogue(ui, WINDOW_PANES - 44.0);
        });
        separator(ui, WINDOW_PANES, &t);
        column(
            ui,
            egui::vec2(
                body_width + 2.0 * f32::from(EDGE) - WINDOW_CATALOGUE - 1.0,
                WINDOW_PANES,
            ),
            |ui| {
                ui.set_min_height(WINDOW_PANES);
                // The history table stands flush under the rule; the form
                // and the fact band over the values keep a gap there.
                if panel.form.is_some() || panel.members.is_some() {
                    ui.add_space(8.0);
                }
                if !panel.form(ui, simulation) && !panel.member_table(ui, simulation) {
                    panel.history_list(ui, WINDOW_PANES);
                }
            },
        );
    });

    // The footer names the run the expression evaluates against, so a
    // number can never be read against the wrong one.
    let hint = cx.state.calculator_panel.against(&cx.model.simulation);
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.cursor().top(),
        egui::Stroke::new(1.0, t.color.border),
    );
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(EDGE, FOOTER_VERTICAL))
        .show(ui, |ui| {
            ui.set_width(body_width);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    egui::RichText::new(hint)
                        .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                        .color(t.color.text_dim),
                );
                let (panel, simulation) = (&mut cx.state.calculator_panel, &cx.model.simulation);
                let asks = panel.verbs(ui, simulation, cursors);
                if asks.plot {
                    // The panel stands beside the parts it plots into.
                    let mut panel = std::mem::take(&mut cx.state.calculator_panel);
                    plot_expression(&mut panel, &mut super::results_parts(cx));
                    cx.state.calculator_panel = panel;
                }
            });
        });
}

/// A column `size` big whose parts stand top to bottom.
fn column(ui: &mut Ui, size: egui::Vec2, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_min_size(size);
        add(ui);
    });
}

/// A hairline across the window.
fn rule(ui: &mut Ui, t: &Tokens) {
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.cursor().top(),
        egui::Stroke::new(1.0, t.color.border),
    );
}

/// A hairline down between two panes, `height` tall.
fn separator(ui: &mut Ui, height: f32, t: &Tokens) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(1.0, height), egui::Sense::hover());
    ui.painter().vline(
        rect.center().x,
        rect.y_range(),
        egui::Stroke::new(1.0, t.color.border),
    );
}

/// The calculator as the Results dock's page: the expression and the verbs
/// on the page's bar, then the catalogue, the open form or the history, and
/// the value per member, side by side the page's height.
pub fn dock_page(ui: &mut Ui, panel: &mut CalculatorPanel, state: &mut ResultsParts<'_>) {
    use rspice_app_workbench::workbench::docks::console;
    let t = Tokens::get(ui.ctx());
    let cursors = state.results.session.cursors;
    let mut asks = composer::Asks::default();
    console::toolbar(ui, |ui| {
        ui.horizontal(|ui| {
            let simulation = &state.model.simulation;
            let verbs = 440.0;
            let width = (ui.available_width() - verbs).max(320.0);
            panel.expression_line(ui, width, simulation, cursors);
            asks = panel.verbs(ui, simulation, cursors);
        });
    });
    if asks.plot {
        plot_expression(panel, state);
    }
    let simulation = &state.model.simulation;
    let height = ui.available_height();
    let page = ui.available_width();
    let catalogue = (page * 0.28).clamp(260.0, 400.0);
    let form = (page * 0.36).clamp(340.0, 520.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        column(ui, egui::vec2(catalogue, height), |ui| {
            ui.add_space(8.0);
            panel.catalogue(ui, height - 44.0);
        });
        separator(ui, height, &t);
        column(ui, egui::vec2(form, height), |ui| {
            ui.add_space(8.0);
            if !panel.form(ui, simulation) {
                panel.signals(ui, simulation);
            }
        });
        separator(ui, height, &t);
        ui.vertical(|ui| {
            ui.set_min_height(height);
            ui.add_space(8.0);
            egui::Frame::NONE
                .inner_margin(egui::Margin::symmetric(10, 0))
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(panel.against(simulation)).color(t.color.text_dim),
                        )
                        .wrap(),
                    );
                });
            ui.add_space(6.0);
            if !panel.member_table(ui, simulation) {
                panel.history_list(ui, height - 48.0);
            }
        });
    });
}

/// Hand the expression to the waves strips as an expression trace on the
/// active analysis and show it.
///
/// The tool stays open: plotting is a step in composing an expression, not
/// the end of the task.
pub fn plot_expression(panel: &mut CalculatorPanel, state: &mut ResultsParts<'_>) {
    let expression = panel.expression.trim().to_owned();
    if expression.is_empty() {
        return;
    }
    let Some(analysis_index) = state.model.simulation.view.active_analysis_idx else {
        state
            .workbench
            .prompt("Pick an analysis in the data browser to plot an expression.");
        return;
    };
    let Some(run) = state.model.simulation.active_run() else {
        return;
    };
    let Some(analysis) = run.analyses.get(analysis_index) else {
        return;
    };
    let analysis_key = crate::workbench::documents::result_document::AnalysisPresentationKey::new(
        run.dataset_id,
        analysis,
    );
    let cursors = state.results.session.cursors;
    panel.evaluate(&state.model.simulation, cursors);
    if let Some(Err(error)) = panel.outcome.as_ref() {
        let error = format!("Expression was not plotted: {error}");
        state.workbench.prompt(error);
        return;
    }
    let added = crate::workbench::documents::result_document::keep_plotted_expression(
        state,
        analysis_key,
        expression.clone(),
    );
    let added = match added {
        Ok(added) => added,
        Err(error) => {
            state.workbench.prompt(error);
            return;
        }
    };
    let (results, wb) = (&mut *state.results, &mut *state.workbench);
    results.session.viewer = crate::workbench::documents::result_document::ResultViewer::Waves;
    wb.activate(crate::workbench::state::Workspace::Results);
    // The strips are in front of the reader now; the status bar confirms it.
    wb.prompt(if added {
        format!("Plotted {expression}")
    } else {
        format!("{expression} is already plotted")
    });
}
