//! Waveform instrument presentation over active-pane host operations.

use super::{ExportRequests, RESULT_BARS, export_menu, instrument_segment, instrument_separator};
use crate::session::ViewGesture;
use egui::Ui;
use rspice_ui_kit::{
    icons::Icon,
    plot::InteractionMode,
    theme::{self, FontWeight},
    tokens::{self, Tokens},
    widgets::{Button, IconButton},
};

/// Mutually exclusive primary pointer tool for instrument-style result plots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResultPlotTool {
    /// Normal result interaction: cursors/markers plus wheel zoom and panning.
    #[default]
    Cursor,
    /// Primary drag draws a zoom rectangle.
    BoxZoom,
    /// Primary drag pans the plot viewport.
    Pan,
    /// Primary click or drag places the active pane's horizontal cursor.
    HorizontalCursor,
}

impl ResultPlotTool {
    pub const fn interaction_mode(self) -> InteractionMode {
        match self {
            Self::Cursor => InteractionMode::All,
            Self::BoxZoom => InteractionMode::Zoom,
            Self::Pan => InteractionMode::Pan,
            Self::HorizontalCursor => InteractionMode::Select,
        }
    }
}

/// Current local controls; queried again after each host request.
#[derive(Debug, Clone, Copy)]
pub struct InstrumentControls {
    pub plot_tool: ResultPlotTool,
    pub cursor_armed: bool,
    pub show_spec_limits: bool,
    pub show_family_envelope: bool,
    pub show_minor_grid: bool,
}

/// Availability resolved against the active retained pane before drawing.
pub struct InstrumentAvailability {
    pub limits_available: bool,
    pub envelope_available: bool,
    pub marker_available: bool,
}

/// What the bar's strip tools read for the active strip: whether one is
/// active for them to act on, its X scale, whether a strip is maximized and
/// whether the sheet stands more than one.
#[derive(Debug, Clone, Default)]
pub struct StripTools {
    /// Whether a strip is active for the tools to act on.
    pub active: bool,
    /// Whether the active strip's X axis is logarithmic.
    pub log_x: bool,
    /// Why the active strip's X axis cannot be logarithmic, when it cannot.
    pub log_x_refusal: Option<String>,
    /// Whether a strip stands maximized.
    pub maximized: bool,
    /// Whether the sheet stands more than one strip, so that one could
    /// stand alone.
    pub several_strips: bool,
}

/// A request applied by the host to its current active pane and local tools.
pub enum InstrumentAction {
    Cursor,
    Tool(ResultPlotTool),
    /// Zoom in, Zoom out or Fit, on the active strip.
    View(ViewGesture),
    ToggleLimits,
    ToggleEnvelope,
    ToggleGrid,
    DropMarker,
    RestoreStrips,
    /// Open the expression editor on the active strip.
    AddExpression,
    /// Turn the active strip's X axis between linear and logarithmic.
    ToggleLogX,
    /// Maximize the active strip, or restore every strip.
    ToggleMaximize,
}

/// Immediate host operations preserve control order within a frame.
pub trait WaveInstrumentHost {
    fn controls(&self) -> InstrumentControls;
    fn request(&mut self, action: InstrumentAction);
    fn export(&mut self, requests: ExportRequests);
    /// Why the sheet has no values for Export's Copy values, if so.
    fn copy_refusal(&self) -> Option<String> {
        None
    }
    fn inline_cursor_readout(&mut self) -> Option<String>;
    fn hidden_strip_count(&self) -> usize;
    /// Draws the sheet's own controls ahead of the tools; `true` when it drew any.
    fn sheet_controls(&mut self, _ui: &mut Ui) -> bool {
        false
    }
    /// The name of the strip the bar's zoom and fit act on, which their
    /// tooltips give: with several strips on the sheet, that is where the
    /// reader learns which one they will move.
    fn active_strip(&self) -> Option<String>;
    /// What the bar's strip tools (+ Trace, log X and maximize) read,
    /// on a sheet of strips; `None` where the sheet draws none.
    fn strip_tools(&self) -> Option<StripTools> {
        None
    }
    /// The width the active strip's own field takes on the bar: the span of
    /// the sweep a strip drawn against a signal draws, and the toggle that
    /// has it follow its analysis' strip. `None` while the active strip has
    /// none.
    fn strip_field_width(&self) -> Option<f32> {
        None
    }
    /// Draw the active strip's own field, left to right at the bar's
    /// control height.
    fn strip_field(&mut self, _ui: &mut Ui) {}
}

pub fn show(ui: &mut Ui, availability: InstrumentAvailability, host: &mut impl WaveInstrumentHost) {
    let t = Tokens::get(ui.ctx());
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let requests = export_menu(ui, || host.copy_refusal());
        host.export(requests);
        // Zoom in, Zoom out and Fit stand beside the export, where every
        // plot sheet's bar has them, and never fold.
        instrument_separator(ui);
        if let Some(gesture) = view_tools(ui, &strip_phrase(&*host), None) {
            host.request(InstrumentAction::View(gesture));
        }
        ui.add_space(VIEW_GROUP_AIR);
        // The collapsed readout's numbers ride the bar's right edge, where
        // the strip that owns them would otherwise be.
        if let Some(readout) = host.inline_cursor_readout() {
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(readout)
                    .font(theme::mono(tokens::FS_0, FontWeight::Regular))
                    .color(t.color.text_dim),
            )
            .on_hover_text("Cursor readout · expand the strip for per-trace values");
        }
        let remaining = ui.available_size();
        ui.allocate_ui_with_layout(
            remaining,
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = CONTROL_GAP;
                // The sheet's own controls lead the bar and never fold; the
                // instrument controls fold into the room they leave.
                let left = ui.cursor().left();
                if host.sheet_controls(ui) {
                    instrument_separator(ui);
                }
                let room = remaining.x - (ui.cursor().left() - left);
                let controls = bar_controls(&availability, host);
                // The active strip's own field comes last, after the
                // window controls, so nothing moves when it comes. Where
                // the bar has no room for it, it waits behind "More" with
                // the controls that fold. It keeps a rule's width of air
                // before the bar's right-hand actions, so it never reads as
                // one of them.
                let field = host.strip_field_width();
                let field_on_bar = field.is_some_and(|width| {
                    needed_widths(ui, &controls, None).iter().sum::<f32>()
                        + SEPARATOR_WIDTH
                        + width
                        + SEPARATOR_WIDTH
                        <= room
                });
                let field_folded = field.is_some() && !field_on_bar;
                let (shown, folded) = fold(ui, &controls, room, field_folded, None);
                let mut group = None;
                for control in &controls[..shown] {
                    if group.is_some_and(|group| group != control.group) {
                        instrument_separator(ui);
                    }
                    group = Some(control.group);
                    if control.show_on_bar(ui).clicked()
                        && let Some(action) = control.action()
                    {
                        host.request(action);
                    }
                }
                if field_on_bar {
                    instrument_separator(ui);
                    host.strip_field(ui);
                }
                if folded {
                    more_menu(ui, host, &controls[shown..], None, field_folded);
                }
            },
        );
    });
}

/// The plot tools a page beside a document offers on its toolbar band, at
/// the band's control height: the A/B and horizontal cursors, box zoom and
/// pan, and, where the host has a strip, its + Trace and log X, all acting
/// on the active strip. They are the bar's own controls, in its order and
/// with its actions: the cursor tools its segments, lit by the neutral
/// fill, the glyphs its flat tools and + Trace and log X its buttons, at
/// the band's height, so the band reads as the bar does. Zoom in, Zoom out
/// and Fit stand at the band's right end, see [`show_plot_view_tools`]; the
/// display toggles, the exports and maximize stay on the Results sheet.
pub fn show_plot_tools(ui: &mut Ui, host: &mut impl WaveInstrumentHost) {
    let availability = InstrumentAvailability {
        limits_available: false,
        envelope_available: false,
        marker_available: false,
    };
    // The bar's own controls, in its order: the display toggles, the
    // exports and maximize stay in Results, and the dock maximizes itself.
    let controls: Vec<BarControl> = bar_controls(&availability, &*host)
        .into_iter()
        .filter(|control| matches!(control.group, CURSOR_GROUP | GESTURE_GROUP | STRIP_GROUP))
        .collect();
    let height = Some(ui.spacing().interact_size.y);
    ui.spacing_mut().item_spacing.x = CONTROL_GAP;
    // Where the band has no room for them all, the rest fold behind "More",
    // as the bar's do.
    let (shown, folded) = fold(ui, &controls, ui.available_width(), false, height);
    let mut group = None;
    for control in &controls[..shown] {
        if group.is_some_and(|group| group != control.group) {
            instrument_separator(ui);
        }
        group = Some(control.group);
        if control.show(ui, height).clicked()
            && let Some(action) = control.action()
        {
            host.request(action);
        }
    }
    if folded {
        more_menu(ui, host, &controls[shown..], height, false);
    }
}

/// Zoom in, Zoom out and Fit on a page's toolbar band, at the band's
/// control height, acting on the active strip: the bar's view group, which
/// stands at the band's right end as it stands at the bar's.
pub fn show_plot_view_tools(ui: &mut Ui, host: &mut impl WaveInstrumentHost) {
    let height = Some(ui.spacing().interact_size.y);
    if let Some(gesture) = view_tools(ui, &strip_phrase(&*host), height) {
        host.request(InstrumentAction::View(gesture));
    }
}

/// "More" and its menu: the `folded` controls, by group, and the active
/// strip's own field when it `field_waits` there too; `compact` tall on a
/// band whose controls stand at another height than the bar's.
fn more_menu(
    ui: &mut Ui,
    host: &mut impl WaveInstrumentHost,
    folded: &[BarControl],
    compact: Option<f32>,
    field_waits: bool,
) {
    instrument_separator(ui);
    let more = Button::new(MORE).menu();
    let more = if compact.is_some() {
        more.compact()
    } else {
        more
    }
    .show(ui)
    .on_hover_text("The instrument controls the bar has no room for");
    rspice_ui_kit::widgets::menu_popup(&more).show(|ui| {
        let mut group = None;
        for control in folded {
            if group.is_some_and(|group| group != control.group) {
                ui.separator();
            }
            group = Some(control.group);
            if control.show_in_menu(ui).clicked()
                && let Some(action) = control.action()
            {
                host.request(action);
                ui.close();
            }
        }
        if field_waits {
            if !folded.is_empty() {
                ui.separator();
            }
            ui.horizontal(|ui| host.strip_field(ui));
        }
    });
}

/// The groups of the bar's controls: the cursor tools, box zoom and pan,
/// zoom and fit, and the strip's own tools.
const CURSOR_GROUP: u8 = 0;
const GESTURE_GROUP: u8 = 1;
const ZOOM_GROUP: u8 = 2;
/// The active strip's tools, + Trace and log X, after the display
/// toggles; then maximize, with the restore of closed strips beside it.
const STRIP_GROUP: u8 = 5;
const WINDOW_GROUP: u8 = 6;
/// What the bar's X scale toggle is called in its menu row and to
/// assistive technology.
const LOG_X_NAME: &str = "Logarithmic X axis";

/// The gap between two controls of the bar.
const CONTROL_GAP: f32 = 4.0;
/// The air the bar keeps before its view group, so the controls that stand
/// from its left never run up against it on a narrow bar.
pub(super) const VIEW_GROUP_AIR: f32 = 8.0;
/// The width a separator takes, its gap included.
const SEPARATOR_WIDTH: f32 = 7.0 + CONTROL_GAP;
/// The control the bar folds the controls it has no room for behind.
const MORE: &str = "More";

/// What one control of the bar is.
#[derive(Debug, Clone, PartialEq)]
enum ControlKind {
    /// A cursor tool, one segment of the bar's tool group: lit by a neutral
    /// fill, as a segmented control's segment is.
    Segment(String),
    /// A lettered toggle: the kit's bordered button, lit while it is on.
    Toggle(String),
    /// A lettered action: the kit's bordered button.
    Action(String),
    /// A glyph, drawn flat as a toolbar's tools are.
    Glyph(Icon),
    /// A glyph that latches a state of the sheet's windows, maximize: lit by
    /// the neutral fill and the full ink, as no accent is drawn for it.
    Latch(Icon),
}

/// One control of the bar, which it draws in its row while there is room
/// and in its "More" menu once there is not.
struct BarControl {
    /// The controls of one group stand together between separators.
    group: u8,
    kind: ControlKind,
    /// What the control's menu row reads, and its tooltip on the bar.
    name: String,
    tooltip: String,
    /// What a lettered control is called to assistive technology, where its
    /// letters alone ("log X") would not say it.
    accessible: Option<&'static str>,
    /// Why the control cannot act, which it says on hover while it is off.
    unavailable: String,
    on: bool,
    enabled: bool,
    action: fn() -> Option<InstrumentAction>,
}

impl BarControl {
    fn new(
        group: u8,
        kind: ControlKind,
        name: &str,
        tooltip: &str,
        on: bool,
        enabled: bool,
        action: fn() -> Option<InstrumentAction>,
    ) -> Self {
        Self {
            group,
            kind,
            name: name.to_owned(),
            tooltip: tooltip.to_owned(),
            accessible: None,
            unavailable: String::new(),
            on,
            enabled,
            action,
        }
    }

    fn action(&self) -> Option<InstrumentAction> {
        (self.action)()
    }

    /// The control, saying `reason` on hover while it cannot act.
    fn unavailable(mut self, reason: String) -> Self {
        self.unavailable = reason;
        self
    }

    /// `response`, saying why the control cannot act while it is off.
    fn explained(&self, response: egui::Response) -> egui::Response {
        if self.unavailable.is_empty() {
            response
        } else {
            response.on_disabled_hover_text(&self.unavailable)
        }
    }

    /// What the control says on hover while it is off: why it cannot act,
    /// or else what it does.
    fn disabled_hover(&self) -> &str {
        if self.unavailable.is_empty() {
            &self.tooltip
        } else {
            &self.unavailable
        }
    }

    /// The width the control takes in the bar, or on a band where it stands
    /// `compact` tall, its gap included.
    fn width(&self, ui: &Ui, compact: Option<f32>) -> f32 {
        let side = compact.unwrap_or(RESULT_BARS.instrument_control);
        let own = match &self.kind {
            ControlKind::Glyph(_) | ControlKind::Latch(_) => side,
            ControlKind::Toggle(label) | ControlKind::Action(label) => {
                let button = Button::new(label);
                if compact.is_some() {
                    button.compact()
                } else {
                    button
                }
                .measured_width(ui)
            }
            ControlKind::Segment(label) => {
                let galley = ui.painter().layout_no_wrap(
                    label.clone(),
                    super::segment_font(),
                    egui::Color32::WHITE,
                );
                (galley.size().x + 12.0).max(26.0)
            }
        };
        own + CONTROL_GAP
    }

    fn show_on_bar(&self, ui: &mut Ui) -> egui::Response {
        self.show(ui, None)
    }

    /// Draw the control on the bar, or `compact` tall on a band whose
    /// controls stand at another height, as the dock's Plot page band's
    /// stand at the compact height: the same control, at that height.
    fn show(&self, ui: &mut Ui, compact: Option<f32>) -> egui::Response {
        fn sized(button: Button<'_>, compact: Option<f32>) -> Button<'_> {
            if compact.is_some() {
                button.compact()
            } else {
                button
            }
        }
        let side = compact.unwrap_or(RESULT_BARS.instrument_control);
        match &self.kind {
            ControlKind::Toggle(label) => {
                let button = sized(
                    Button::new(label).selected(self.on).enabled(self.enabled),
                    compact,
                );
                match self.accessible {
                    Some(name) => button.accessible_label(name),
                    None => button,
                }
                .show(ui)
                .on_hover_text(&self.tooltip)
                .on_disabled_hover_text(self.disabled_hover())
            }
            ControlKind::Action(label) => sized(Button::new(label).enabled(self.enabled), compact)
                .show(ui)
                .on_hover_text(&self.tooltip)
                .on_disabled_hover_text(self.disabled_hover()),
            ControlKind::Segment(label) => self.explained(
                ui.add_enabled_ui(self.enabled, |ui| {
                    instrument_segment(ui, label, self.on, &self.tooltip, side)
                })
                .inner,
            ),
            ControlKind::Glyph(icon) => self.explained(
                ui.add_enabled_ui(self.enabled, |ui| {
                    IconButton::new(*icon)
                        .side(side)
                        .on(self.on)
                        .tooltip(&self.tooltip)
                        .show(ui)
                })
                .inner,
            ),
            ControlKind::Latch(icon) => self.explained(
                ui.add_enabled_ui(self.enabled, |ui| {
                    IconButton::new(*icon)
                        .side(side)
                        .on(self.on)
                        .plain()
                        .tooltip(&self.tooltip)
                        .show(ui)
                })
                .inner,
            ),
        }
    }

    fn show_in_menu(&self, ui: &mut Ui) -> egui::Response {
        let response = ui
            .add_enabled(
                self.enabled,
                egui::Button::selectable(self.on, self.name.as_str()),
            )
            .on_hover_text(&self.tooltip);
        self.explained(response)
    }
}

/// The bar's controls that stand from its left and fold behind "More" when
/// it runs short, in order, as the controls and availability read now. Zoom
/// in, Zoom out and Fit are not among them: they stand by the export.
fn bar_controls(
    availability: &InstrumentAvailability,
    host: &impl WaveInstrumentHost,
) -> Vec<BarControl> {
    let controls = host.controls();
    let strip = strip_phrase(host);
    let control = BarControl::new;
    let mut bar = vec![
        control(
            0,
            ControlKind::Segment("Cursors".to_owned()),
            "Cursors",
            "Cursors A and B: click a pane to place them and read every curve at two X values and between them",
            controls.plot_tool == ResultPlotTool::Cursor && controls.cursor_armed,
            true,
            || Some(InstrumentAction::Cursor),
        ),
        control(
            0,
            ControlKind::Segment("Y cursors".to_owned()),
            "Y cursors",
            "Horizontal cursors: click or drag in the active pane to read Y values; click again to remove them",
            controls.plot_tool == ResultPlotTool::HorizontalCursor,
            true,
            || Some(InstrumentAction::Tool(ResultPlotTool::HorizontalCursor)),
        ),
        // Box zoom and pan are gestures, so they carry glyphs; the lettered
        // controls on this bar are the named modes beside them.
        control(
            1,
            ControlKind::Glyph(Icon::BoxZoom),
            "Box zoom",
            "Box zoom - drag a region",
            controls.plot_tool == ResultPlotTool::BoxZoom,
            true,
            || Some(InstrumentAction::Tool(ResultPlotTool::BoxZoom)),
        ),
        control(
            1,
            ControlKind::Glyph(Icon::Pan),
            "Pan",
            "Pan viewport - drag the plot",
            controls.plot_tool == ResultPlotTool::Pan,
            true,
            || Some(InstrumentAction::Tool(ResultPlotTool::Pan)),
        ),
        control(
            3,
            ControlKind::Toggle("Limits".to_owned()),
            "Limits",
            "Show exact compatible project specification limits",
            controls.show_spec_limits,
            availability.limits_available,
            || Some(InstrumentAction::ToggleLimits),
        )
        .unavailable(format!(
            "No project specification limit applies to the signals and units of {strip}"
        )),
        control(
            3,
            ControlKind::Toggle("Envelope".to_owned()),
            "Envelope",
            "Show min/max envelope from retained family samples",
            controls.show_family_envelope,
            availability.envelope_available,
            || Some(InstrumentAction::ToggleEnvelope),
        )
        .unavailable(format!(
            "{} draws no stepped or Monte Carlo family to bound",
            capitalized(&strip)
        )),
        control(
            3,
            ControlKind::Toggle("Grid".to_owned()),
            "Grid",
            "Show minor waveform grid",
            controls.show_minor_grid,
            true,
            || Some(InstrumentAction::ToggleGrid),
        ),
        control(
            3,
            ControlKind::Action("Marker".to_owned()),
            "Drop marker",
            "Drop a marker at cursor A on the selected or nearest visible trace (Shift+M)",
            false,
            availability.marker_available,
            || Some(InstrumentAction::DropMarker),
        )
        .unavailable("Place cursor A on a trace to drop a marker there".to_owned()),
    ];
    // The active strip's own tools: what its row carried before the bar
    // took them. They act on the active strip, as zoom and fit do.
    if let Some(tools) = host.strip_tools() {
        bar.push(control(
            STRIP_GROUP,
            ControlKind::Action(crate::strip::EXPRESSION_ACTION_LABEL.to_owned()),
            crate::strip::EXPRESSION_ACTION_LABEL,
            crate::strip::EXPRESSION_ACTION_TIP,
            false,
            tools.active,
            || Some(InstrumentAction::AddExpression),
        ));
        let log_x_tip = match &tools.log_x_refusal {
            Some(reason) => format!("Logarithmic X is unavailable: {reason}"),
            None => format!("Draw {strip}'s X axis in decades"),
        };
        bar.push(BarControl {
            accessible: Some(LOG_X_NAME),
            ..control(
                STRIP_GROUP,
                ControlKind::Toggle(crate::strip::X_SCALE_LABEL.to_owned()),
                LOG_X_NAME,
                &log_x_tip,
                tools.log_x,
                tools.active && tools.log_x_refusal.is_none(),
                || Some(InstrumentAction::ToggleLogX),
            )
        });
        // Maximize stands one strip alone: a sheet of one strip has nothing
        // for it to do until a strip stands maximized, when it restores the
        // rest.
        if tools.maximized || tools.several_strips {
            let (glyph, name) = if tools.maximized {
                (Icon::Restore, "Restore strips")
            } else {
                (Icon::Maximize, "Maximize strip")
            };
            bar.push(control(
                WINDOW_GROUP,
                ControlKind::Latch(glyph),
                name,
                name,
                tools.maximized,
                tools.active || tools.maximized,
                || Some(InstrumentAction::ToggleMaximize),
            ));
        }
    }
    let hidden = host.hidden_strip_count();
    if hidden > 0 {
        let label = format!("{hidden} hidden");
        bar.push(control(
            WINDOW_GROUP,
            ControlKind::Action(label.clone()),
            &label,
            "Restore closed waveform strips",
            true,
            true,
            || Some(InstrumentAction::RestoreStrips),
        ));
    }
    bar
}

/// The bar's view group, acting on `target` ("the active strip", "the
/// plot"): Zoom in, Zoom out and Fit, a glyph each. Every Results bar that
/// carries them draws these, so they read alike wherever they stand.
fn view_controls(target: &str) -> [BarControl; 3] {
    [
        BarControl::new(
            ZOOM_GROUP,
            ControlKind::Glyph(Icon::ZoomIn),
            "Zoom in",
            &format!("Zoom {target} in 2x"),
            false,
            true,
            || Some(InstrumentAction::View(ViewGesture::ZoomIn)),
        ),
        BarControl::new(
            ZOOM_GROUP,
            ControlKind::Glyph(Icon::ZoomOut),
            "Zoom out",
            &format!("Zoom {target} out 2x"),
            false,
            true,
            || Some(InstrumentAction::View(ViewGesture::ZoomOut)),
        ),
        BarControl::new(
            ZOOM_GROUP,
            ControlKind::Glyph(Icon::ZoomFit),
            "Fit",
            &format!("Fit {target}"),
            false,
            true,
            || Some(InstrumentAction::View(ViewGesture::Fit)),
        ),
    ]
}

/// The view group on a plot sheet's bar: Zoom in, Zoom out and Fit acting
/// on the sheet's plot, left to right at the bar's control height, as the
/// waveform bar draws them. Returns the gesture pressed.
pub fn plot_view_tools(ui: &mut Ui) -> Option<ViewGesture> {
    view_tools(ui, "the plot", None)
}

/// The view group acting on `target`, left to right, at the bar's control
/// height or `compact` tall on a band. Returns the gesture pressed.
fn view_tools(ui: &mut Ui, target: &str, compact: Option<f32>) -> Option<ViewGesture> {
    let controls = view_controls(target);
    let width = needed_widths(ui, &controls, compact).iter().sum::<f32>() - CONTROL_GAP;
    let height = ui.available_height();
    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = CONTROL_GAP;
            let mut pressed = None;
            for control in &controls {
                if control.show(ui, compact).clicked()
                    && let Some(InstrumentAction::View(gesture)) = control.action()
                {
                    pressed = Some(gesture);
                }
            }
            pressed
        },
    )
    .inner
}

/// What the bar's tooltips call the strip its tools act on: "the V(out)
/// strip", or "the active strip" while the host names none.
fn strip_phrase(host: &impl WaveInstrumentHost) -> String {
    host.active_strip().map_or_else(
        || "the active strip".to_owned(),
        |name| format!("the {name} strip"),
    )
}

/// `text` with its first letter a capital, as a sentence opens.
pub(crate) fn capitalized(text: &str) -> String {
    let mut letters = text.chars();
    letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

/// The width each of `controls` takes in the bar, or `compact` tall on a
/// band, its gap and the separator before it included.
fn needed_widths(ui: &Ui, controls: &[BarControl], compact: Option<f32>) -> Vec<f32> {
    controls
        .iter()
        .enumerate()
        .map(|(index, control)| {
            let separated = index > 0 && controls[index - 1].group != control.group;
            control.width(ui, compact) + if separated { SEPARATOR_WIDTH } else { 0.0 }
        })
        .collect()
}

/// How many of `controls` the bar draws in `width`, and whether the rest
/// fold behind "More": the controls in order while they fit, with room
/// kept for "More" whenever any is left out, or whenever something else
/// waits behind it already (`more_anyway`).
fn fold(
    ui: &Ui,
    controls: &[BarControl],
    width: f32,
    more_anyway: bool,
    compact: Option<f32>,
) -> (usize, bool) {
    let widths = needed_widths(ui, controls, compact);
    if !more_anyway && widths.iter().sum::<f32>() <= width {
        return (controls.len(), false);
    }
    let more = Button::new(MORE).menu();
    let more = if compact.is_some() {
        more.compact()
    } else {
        more
    }
    .measured_width(ui)
        + CONTROL_GAP
        + SEPARATOR_WIDTH;
    let mut used = 0.0;
    let mut shown = 0;
    for (index, needed) in widths.iter().enumerate() {
        if used + needed + more > width {
            break;
        }
        used += needed;
        shown = index + 1;
    }
    (shown, true)
}
