//! Active-pane authority and application effects for the Results instrument.

use super::{ResultPlotTool, ResultsParts, Tokens, Ui, hidden_wave_strip_count, waves};
use rspice_results_ui::chrome::{
    ExportRequests,
    instrument::{
        self, InstrumentAction, InstrumentAvailability, InstrumentControls, StripTools,
        WaveInstrumentHost,
    },
};

pub(super) fn show(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let t = Tokens::get(ui.ctx());
    waves::reconcile_active_pane(state, &t);
    let limits_available = waves::spec_limits_available(state, &t);
    let envelope_available = waves::family_envelope_available(state, &t);
    let marker_available = waves::marker_at_cursor_a_available(state, &t);
    if !limits_available {
        state.results.session.show_spec_limits = false;
    }
    if !envelope_available {
        state.results.session.show_family_envelope = false;
    }
    let surface = waves::StripSurface::Sheet;
    let active_strip = waves::active_strip_name(state, &t, surface);
    // A sheet of strips carries the active strip's own tools on its bar.
    let wave_stack = super::viewer_uses_wave_stack(state.results.session.viewer);
    let strip_tools = wave_stack.then(|| waves::active_strip_tools(state, &t, surface));
    let strip_field = wave_stack
        .then(|| waves::active_strip_field_width(state, ui, &t))
        .flatten();

    instrument::show(
        ui,
        InstrumentAvailability {
            limits_available,
            envelope_available,
            marker_available,
        },
        &mut Host {
            state,
            tokens: &t,
            ctx: ui.ctx().clone(),
            active_strip,
            strip_tools,
            strip_field,
            surface,
        },
    );
}

/// The Plot page's tools on its band: the cursor tools, box zoom and pan,
/// and the strip's + Trace and log X, the Results instrument's own, acting
/// on the strip the page draws of `shown`, the analysis it shows, whatever
/// the Results sheet hides or maximizes.
pub(super) fn show_plot_tools(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    shown: Option<super::AnalysisPresentationKey>,
) {
    with_plot_page_host(ui, state, shown, |ui, host| {
        instrument::show_plot_tools(ui, host);
    });
}

/// The Plot page's Zoom in, Zoom out and Fit, at its band's right end,
/// acting on the strip the page draws of `shown`.
pub(super) fn show_plot_view_tools(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    shown: Option<super::AnalysisPresentationKey>,
) {
    with_plot_page_host(ui, state, shown, |ui, host| {
        instrument::show_plot_view_tools(ui, host);
    });
}

/// `draw` with the host of the strip the Plot page draws of `shown`.
fn with_plot_page_host(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    shown: Option<super::AnalysisPresentationKey>,
    draw: impl FnOnce(&mut Ui, &mut Host<'_, '_>),
) {
    let t = Tokens::get(ui.ctx());
    let surface = waves::StripSurface::Fitted(waves::reconcile_plot_page_pane(state, &t, shown));
    let active_strip = waves::active_strip_name(state, &t, surface);
    let strip_tools = Some(waves::active_strip_tools(state, &t, surface));
    let ctx = ui.ctx().clone();
    draw(
        ui,
        &mut Host {
            state,
            tokens: &t,
            ctx,
            active_strip,
            strip_tools,
            strip_field: None,
            surface,
        },
    );
}

/// The rule between two groups of a bar's controls.
pub(super) fn separator(ui: &mut Ui) {
    rspice_results_ui::chrome::instrument_separator(ui);
}

struct Host<'a, 'p> {
    state: &'a mut ResultsParts<'p>,
    tokens: &'a Tokens,
    ctx: egui::Context,
    active_strip: Option<String>,
    strip_tools: Option<StripTools>,
    /// The width of the active strip's own field, when it has one.
    strip_field: Option<f32>,
    /// What draws the strips the tools act on: the Results sheet, or the
    /// dock's Plot page.
    surface: waves::StripSurface,
}

impl WaveInstrumentHost for Host<'_, '_> {
    fn controls(&self) -> InstrumentControls {
        let results = &self.state.results;
        InstrumentControls {
            plot_tool: results.session.plot_tool,
            cursor_armed: results.session.cursor_tool.is_armed(),
            show_spec_limits: results.session.show_spec_limits,
            show_family_envelope: results.session.show_family_envelope,
            show_minor_grid: results.session.show_minor_grid,
        }
    }

    fn request(&mut self, action: InstrumentAction) {
        match action {
            InstrumentAction::Cursor => {
                let cursor_active = self.state.results.session.plot_tool == ResultPlotTool::Cursor
                    && self.state.results.session.cursor_tool.is_armed();
                if cursor_active {
                    self.state.results.session.toggle_cursor_tool();
                } else {
                    self.state.results.session.plot_tool = ResultPlotTool::Cursor;
                    if !self.state.results.session.cursor_tool.is_armed() {
                        self.state.results.session.toggle_cursor_tool();
                    }
                }
            }
            InstrumentAction::Tool(ResultPlotTool::HorizontalCursor) => {
                self.state.results.session.toggle_horizontal_cursor_tool()
            }
            InstrumentAction::Tool(tool) => self.state.results.session.plot_tool = tool,
            InstrumentAction::View(gesture) => match gesture.zoom_factor() {
                Some(factor) => {
                    waves::zoom_active_pane(self.state, self.tokens, factor, self.surface);
                }
                None => waves::fit_active_pane(self.state, self.tokens, self.surface),
            },
            InstrumentAction::ToggleLimits => {
                self.state.results.session.show_spec_limits =
                    !self.state.results.session.show_spec_limits
            }
            InstrumentAction::ToggleEnvelope => {
                self.state.results.session.show_family_envelope =
                    !self.state.results.session.show_family_envelope
            }
            InstrumentAction::ToggleGrid => {
                self.state.results.session.show_minor_grid =
                    !self.state.results.session.show_minor_grid
            }
            InstrumentAction::DropMarker => waves::drop_marker_at_cursor_a(self.state, self.tokens),
            InstrumentAction::RestoreStrips => self.state.results.session.hidden_strips.clear(),
            InstrumentAction::AddExpression => waves::act_on_active_strip(
                self.state,
                self.tokens,
                waves::StripTool::AddExpression,
                self.surface,
            ),
            InstrumentAction::ToggleLogX => waves::act_on_active_strip(
                self.state,
                self.tokens,
                waves::StripTool::LogX,
                self.surface,
            ),
            InstrumentAction::ToggleMaximize => waves::act_on_active_strip(
                self.state,
                self.tokens,
                waves::StripTool::Maximize,
                self.surface,
            ),
        }
    }

    fn export(&mut self, requests: ExportRequests) {
        super::bars::raise_exports(&self.ctx, self.state, requests);
    }
    fn copy_refusal(&self) -> Option<String> {
        super::bars::copy_refusal(self.state.results_reads())
    }

    fn inline_cursor_readout(&mut self) -> Option<String> {
        waves::inline_cursor_readout(self.state, self.tokens)
    }
    fn sheet_controls(&mut self, ui: &mut Ui) -> bool {
        super::s_parameters::plot_menu(ui, self.state)
    }

    fn hidden_strip_count(&self) -> usize {
        hidden_wave_strip_count(self.state.results_reads())
    }
    fn active_strip(&self) -> Option<String> {
        self.active_strip.clone()
    }
    fn strip_tools(&self) -> Option<StripTools> {
        self.strip_tools.clone()
    }
    fn strip_field_width(&self) -> Option<f32> {
        self.strip_field
    }
    fn strip_field(&mut self, ui: &mut Ui) {
        waves::active_strip_field(ui, self.state, self.tokens);
    }
}
