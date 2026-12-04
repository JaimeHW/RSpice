//! Theme selection and egui style mapping.
//!
//! [`Theme`] is the persisted visual contract (Instrument × mode × density). Its
//! [`Theme::apply`] resolves the choice to a [`Tokens`] set, maps the tokens
//! onto egui's [`egui::Style`] so every stock widget inherits the design
//! system, and installs the tokens for custom widgets to read.

use egui::{
    Color32, Context, CornerRadius, FontFamily, FontId, Stroke, TextStyle,
    style::{ScrollFadeStyle, ScrollStyle, Selection, TextCursorStyle, WidgetVisuals, Widgets},
};
use serde::{Deserialize, Serialize};

use super::fonts;
use super::palette::{ContrastInks, INSTRUMENT_DARK, INSTRUMENT_LIGHT, Palette, high_contrast};
use super::tokens::{self, Density, Direction, Metrics, Mode, Tokens};

/// Paint the design-system keyboard focus indicator for a custom widget, while
/// [`focus_is_visible`] says its focus shows: focus the keyboard moved there
/// is ringed, and focus a pointer press gave is not. Stock egui widgets draw
/// their own focus state; painter-backed controls must call this after their
/// normal content so focus is never hidden by fill, and on every frame they
/// are drawn, focused or not.
pub fn paint_focus_ring(ui: &egui::Ui, response: &egui::Response, rect: egui::Rect) {
    if !focus_is_visible(ui.ctx(), response) || !ui.is_rect_visible(rect) {
        return;
    }
    paint_focus_frame(ui, ui.painter(), rect);
}

/// The keyboard focus ring inside `rect`, through `painter`: for a control
/// that decides itself when its focus shows, as a table's cell cursor does.
pub fn paint_focus_frame(ui: &egui::Ui, painter: &egui::Painter, rect: egui::Rect) {
    let tokens = Tokens::get(ui.ctx());
    let ring = rect.shrink(1.0);
    #[cfg(any(test, feature = "test-support"))]
    crate::probe::probe(ui, "focus.ring", ring);
    painter.rect_stroke(
        ring,
        tokens.radius,
        focus_ring_stroke(&tokens),
        egui::StrokeKind::Inside,
    );
}

/// What a keyboard focus ring is drawn with: two points of a light neutral
/// grey, the first step of the grey ramp above `border_strong` that stands
/// 3:1 off every ground the palette paints, as a browser's `:focus-visible`
/// outline stands off the page. Never the accent, which marks selection and
/// the primary action.
#[must_use]
pub fn focus_ring_stroke(tokens: &Tokens) -> Stroke {
    Stroke::new(2.0, tokens.color.text_faint)
}

/// Whether a widget's keyboard focus should show, decided the way a browser
/// decides `:focus-visible`: focus the keyboard moved there shows, and focus a
/// pointer press gave does not. The keys that move focus are Tab, F6 and the
/// arrows that move a table's cell cursor ([`note_keyboard_focus`]); a press
/// anywhere hides the ring again until one of them is pressed.
///
/// Call it every frame the widget is drawn, not only while it is focused, so it
/// sees the input that moved focus.
pub fn focus_is_visible(ctx: &Context, response: &egui::Response) -> bool {
    // First, so the input of this frame is read whether or not the widget
    // holds focus.
    let keyboard = keyboard_moved_focus_last(ctx);
    keyboard && response.has_focus()
}

/// The keyboard moved focus within a control that reads its own keys: the
/// arrows moving a table's cell cursor. Focus shows from here until a pointer
/// press.
pub fn note_keyboard_focus(ctx: &Context) {
    // The frame's own input is read first, so a press earlier in it does not
    // take back what the arrows did.
    let _ = keyboard_moved_focus_last(ctx);
    let frame = ctx.cumulative_frame_nr();
    let modality = Modality {
        frame,
        keyboard: true,
    };
    ctx.data_mut(|data| data.insert_temp(modality_id(), Some(modality)));
}

/// Which input last moved focus, as read on `frame`.
#[derive(Clone, Copy, Default)]
struct Modality {
    frame: u64,
    keyboard: bool,
}

fn modality_id() -> egui::Id {
    egui::Id::new("rspice.focus-modality")
}

/// Whether the last input that moved focus was the keyboard, Tab or F6, or
/// arrows a control noted, rather than a pointer press. Reads each frame's
/// input once, on the first call of the frame.
#[must_use]
pub fn keyboard_moved_focus_last(ctx: &Context) -> bool {
    let id = modality_id();
    let frame = ctx.cumulative_frame_nr();
    let mut modality = ctx
        .data(|data| data.get_temp::<Option<Modality>>(id))
        .flatten();
    if modality.is_none_or(|modality| modality.frame != frame) {
        let mut keyboard = modality.is_some_and(|modality| modality.keyboard);
        ctx.input(|input| {
            for event in &input.events {
                match event {
                    egui::Event::Key {
                        key: egui::Key::Tab | egui::Key::F6,
                        pressed: true,
                        ..
                    } => keyboard = true,
                    egui::Event::PointerButton { pressed: true, .. }
                    | egui::Event::Touch {
                        phase: egui::TouchPhase::Start,
                        ..
                    } => keyboard = false,
                    _ => {}
                }
            }
        });
        modality = Some(Modality { frame, keyboard });
        ctx.data_mut(|data| data.insert_temp(id, modality));
    }
    modality.is_some_and(|modality| modality.keyboard)
}

/// The kit's work around each pass to show keyboard focus as it means to.
/// Before the pass it reads which input moved focus, before any control takes
/// the keys; after it, a text field open for typing is given back the border
/// it has when idle, where egui draws the field's frame in the selection
/// colour. The caret marks where typing goes.
struct FocusPlugin;

impl egui::Plugin for FocusPlugin {
    fn debug_name(&self) -> &'static str {
        "RSpice keyboard focus"
    }

    fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
        let _ = keyboard_moved_focus_last(ui.ctx());
    }

    fn on_end_pass(&mut self, ui: &mut egui::Ui) {
        idle_border_on_open_field(ui.ctx());
    }
}

/// Give the focused text field its idle border back: egui draws a text field
/// holding the keyboard framed in `selection.stroke`, whose colour is also
/// the ink of selected text and of selected labels, so the frame is changed
/// where it was painted rather than in the style. Only the focused field's
/// own frame is touched: a rectangle on its layer, exactly its rect, stroked
/// in the selection stroke.
fn idle_border_on_open_field(ctx: &Context) {
    let Some(id) = ctx.memory(egui::Memory::focused) else {
        return;
    };
    if egui::text_edit::TextEditState::load(ctx, id).is_none() {
        return;
    }
    // Reading a widget's response applies egui's rule that a press elsewhere
    // takes the keyboard from it once more, now after the pass, when a field
    // given the keyboard this pass, as a form opening on a click gives it,
    // would lose it again. The rule is held off while the field is read.
    let surrender = ctx.options_mut(|options| {
        std::mem::replace(
            &mut options.input_options.surrender_focus_on,
            egui::SurrenderFocusOn::Never,
        )
    });
    let field = ctx.read_response(id);
    ctx.options_mut(|options| options.input_options.surrender_focus_on = surrender);
    let Some(field) = field else {
        return;
    };
    let style = ctx.global_style();
    let open = style.visuals.selection.stroke;
    let idle = if field.hovered() {
        style.visuals.widgets.hovered.bg_stroke
    } else {
        style.visuals.widgets.inactive.bg_stroke
    };
    if open == idle {
        return;
    }
    ctx.graphics_mut(|graphics| {
        let Some(list) = graphics.get_mut(field.layer_id) else {
            return;
        };
        let frames = list
            .all_entries()
            .enumerate()
            .filter(|(_, clipped)| {
                matches!(&clipped.shape, egui::Shape::Rect(frame)
                    if frame.stroke == open && frame.rect == field.rect)
            })
            .map(|(index, _)| egui::layers::ShapeIdx(index))
            .collect::<Vec<_>>();
        for index in frames {
            list.mutate_shape(index, |clipped| {
                if let egui::Shape::Rect(frame) = &mut clipped.shape {
                    frame.stroke = idle;
                }
            });
        }
    });
}

/// The user-selected theme. Cheap to copy and compare; persisted with the
/// application state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EngineeringCanvasTheme {
    /// Reviewed low-luminance palette for schematic, waveform, layout, and
    /// field-view document wells.
    #[default]
    Dark,
    /// Reviewed high-luminance palette for schematic, waveform, layout, and
    /// field-view document wells.
    Light,
}

/// Paint the mockup's standard 2 px keyboard outline with a 2 px exterior gap.
/// Use the inset helper above only for dense tabular/tab-strip controls whose
/// canonical contract explicitly keeps the indicator inside their bounds.
/// Like the inset ring, it shows only while [`focus_is_visible`] says so.
pub fn paint_focus_ring_outset(ui: &egui::Ui, response: &egui::Response, rect: egui::Rect) {
    if !focus_is_visible(ui.ctx(), response) || !ui.is_rect_visible(rect) {
        return;
    }
    let tokens = Tokens::get(ui.ctx());
    let ring = rect.expand(4.0);
    #[cfg(any(test, feature = "test-support"))]
    crate::probe::probe(ui, "focus.ring", ring);
    ui.painter().rect_stroke(
        ring,
        tokens.radius + 4.0,
        focus_ring_stroke(&tokens),
        egui::StrokeKind::Inside,
    );
}

impl EngineeringCanvasTheme {
    /// Every engineering-canvas palette that this build can genuinely render.
    pub const ALL: [Self; 2] = [Self::Dark, Self::Light];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "RSpice dark engineering",
            Self::Light => "RSpice light engineering",
        }
    }

    const fn palette(self) -> Palette {
        match self {
            Self::Dark => INSTRUMENT_DARK,
            Self::Light => INSTRUMENT_LIGHT,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Theme {
    /// Visual identity.
    pub direction: Direction,
    /// Dark or light surfaces.
    pub mode: Mode,
    /// Control density.
    pub density: Density,
    /// Tell traces apart by dash and marker as well as by hue (≈8 % of male
    /// engineers cannot separate red from green). Off by default: a curve is
    /// a solid line in its palette hue, as in every waveform viewer, and
    /// symbols and dashes are a style the reader opts into. Stored as
    /// `color_safe_traces`.
    #[serde(rename = "color_safe_traces")]
    pub colorblind_traces: bool,
    /// Symbol/grid separation on engineering canvases. `62` is the reviewed
    /// palette baseline used by the mockup.
    #[serde(deserialize_with = "deserialize_canvas_contrast")]
    pub canvas_contrast: u8,
    /// Independent reviewed palette for engineering document wells. This is
    /// deliberately separate from application chrome color mode.
    pub canvas_theme: EngineeringCanvasTheme,
}

const fn default_canvas_contrast() -> u8 {
    62
}

const fn default_color_safe_traces() -> bool {
    false
}

fn deserialize_canvas_contrast<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(u8::deserialize(deserializer)?.min(100))
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            direction: Direction::default(),
            mode: Mode::default(),
            density: Density::default(),
            colorblind_traces: default_color_safe_traces(),
            canvas_contrast: default_canvas_contrast(),
            canvas_theme: EngineeringCanvasTheme::default(),
        }
    }
}

fn system_contrast_id() -> egui::Id {
    egui::Id::new("rspice.theme.system-contrast")
}

impl Theme {
    /// Resolve this selection into a concrete token set.
    pub fn tokens(self) -> Tokens {
        let mut tokens = Tokens::new(self.direction, self.mode, self.density);
        tokens.color_safe_traces = self.colorblind_traces;
        // A contrast palette is whole: its canvas and traces are part of it.
        if self.mode == Mode::HighContrast {
            return tokens;
        }
        // Color-safe traces keep the canvas theme's own seven hues, each of
        // which stands off that canvas, and add a dash and a marker per slot.
        // A substitute set would have to stand 4.5:1 off both canvases, which
        // the colourblind sets' sky blue and orange do not on paper.
        let canvas_palette = self.canvas_theme.palette();
        apply_engineering_canvas_palette(&mut tokens, canvas_palette);
        apply_canvas_contrast(&mut tokens, self.canvas_contrast, canvas_palette.text);
        tokens
    }

    /// This selection's tokens on `ctx`'s host. A contrast theme the operating
    /// system is running takes precedence over any selection, as it does in
    /// every other application on the machine.
    fn tokens_on_host(self, ctx: &Context) -> Tokens {
        if let Some(inks) = Self::system_contrast(ctx) {
            let mut tokens = Tokens::new(self.direction, Mode::HighContrast, self.density);
            tokens.color = high_contrast(inks);
            tokens.color_safe_traces = self.colorblind_traces;
            tokens.mode = if inks.has_dark_ground() {
                Mode::Dark
            } else {
                Mode::Light
            };
            return tokens;
        }
        let mut effective = self;
        effective.mode = self.mode.effective(ctx);
        effective.tokens()
    }

    /// The contrast theme the operating system is running, as last reported.
    pub fn system_contrast(ctx: &Context) -> Option<ContrastInks> {
        ctx.data(|data| data.get_temp::<Option<ContrastInks>>(system_contrast_id()))
            .flatten()
    }

    /// Report the contrast theme the operating system is running.
    pub fn report_system_contrast(ctx: &Context, inks: Option<ContrastInks>) {
        ctx.data_mut(|data| data.insert_temp(system_contrast_id(), inks));
    }

    /// Apply the theme to an egui context: install fonts (once) and the
    /// keyboard focus pass, map tokens onto the egui style, and publish the
    /// tokens for custom widgets.
    pub fn apply(self, ctx: &Context) {
        let fonts_installed_key = egui::Id::new("rspice.fonts.installed");
        let fonts_installed: bool =
            ctx.data_mut(|d| *d.get_temp_mut_or_default(fonts_installed_key));
        if !fonts_installed {
            fonts::install(ctx);
            ctx.data_mut(|d| d.insert_temp(fonts_installed_key, true));
        }
        // egui adds a plugin once: a theme applied again adds nothing.
        ctx.add_plugin(FocusPlugin);

        let t = self.tokens_on_host(ctx);
        ctx.set_global_style(build_style(&t));
        t.install(ctx);
    }

    /// Re-resolve the active theme for the current input capability and
    /// viewport. Responsive touch targets are transient layout policy, not a
    /// persisted density preference: leaving a narrow/coarse viewport must
    /// restore the user's Compact or Relaxed metrics immediately.
    /// Apply responsive metrics with the user's validated minimum target.
    /// Device capability may increase this value but never reduce it.
    pub fn apply_responsive_metrics_with_target(self, ctx: &Context, touch_target: Option<f32>) {
        let mut t = self.tokens_on_host(ctx);
        if let Some(touch_target) = touch_target {
            let touch_target = touch_target.max(44.0);
            t.metrics = Metrics {
                ctl_h: touch_target,
                row_h: touch_target,
                // A grid's touched lines take the target from `ctl_h`; the
                // lines nobody touches keep the density's grid row.
                grid_row_h: t.metrics.grid_row_h,
                bar_pad: 9.0 + (touch_target - 44.0) * 0.5,
            };
        }
        ctx.set_global_style(build_style(&t));
        t.install(ctx);
    }
}

fn apply_engineering_canvas_palette(tokens: &mut Tokens, canvas: Palette) {
    tokens.color.canvas_bg = canvas.canvas_bg;
    tokens.color.canvas_grid = canvas.canvas_grid;
    tokens.color.canvas_frame = canvas.canvas_frame;
    tokens.color.wire = canvas.wire;
    tokens.color.symbol = canvas.symbol;
    tokens.color.net_label = canvas.net_label;
    tokens.color.canvas_select = canvas.canvas_select;
    tokens.color.canvas_net_highlight = canvas.canvas_net_highlight;
    tokens.color.net_class_ground = canvas.net_class_ground;
    tokens.color.net_class_supply = canvas.net_class_supply;
    tokens.color.canvas_text = canvas.canvas_text;
    tokens.color.canvas_text_dim = canvas.canvas_text_dim;
    tokens.color.canvas_text_faint = canvas.canvas_text_faint;
    tokens.color.canvas_cursor_a = canvas.canvas_cursor_a;
    tokens.color.canvas_cursor_b = canvas.canvas_cursor_b;
    tokens.color.traces = canvas.traces;
}

fn apply_canvas_contrast(tokens: &mut Tokens, preference: u8, canvas_text: Color32) {
    const BASELINE: f32 = 62.0;
    let contrast = f32::from(preference.min(100));
    if contrast < BASELINE {
        let amount = contrast / BASELINE;
        tokens.color.canvas_grid = mix(tokens.color.canvas_bg, tokens.color.canvas_grid, amount);
        // Symbols remain legible at the low end while still responding to the
        // same user control as the grid.
        tokens.color.symbol = mix(
            tokens.color.canvas_bg,
            tokens.color.symbol,
            0.35 + amount * 0.65,
        );
    } else if contrast > BASELINE {
        let amount = (contrast - BASELINE) / (100.0 - BASELINE);
        tokens.color.canvas_grid = mix(tokens.color.canvas_grid, canvas_text, amount * 0.45);
        tokens.color.symbol = mix(tokens.color.symbol, canvas_text, amount * 0.35);
    }
}

/// Map a token set onto an egui [`egui::Style`].
///
/// Token → egui mapping (from the design spec):
/// - `bg-app`            → window background of the viewport (per-panel fills)
/// - `bg-panel`          → `Visuals::panel_fill`
/// - `bg-inset`          → `Visuals::extreme_bg_color` (inputs, wells)
/// - `bg-elevated`       → `Visuals::window_fill` (dialogs, menus, popovers)
/// - `bg-hover/active`   → `widgets.hovered/.active.bg_fill`
/// - `border`            → `widgets.noninteractive.bg_stroke`
/// - `accent/accent-dim` → `Visuals::selection` + `hyperlink_color`
/// - `radius`            → widget rounding; `radius-lg` → window/menu rounding
fn build_style(t: &Tokens) -> egui::Style {
    let c = &t.color;

    // ------------------------------------------------------------- typography
    let mut style = egui::Style {
        text_styles: [
            (TextStyle::Small, FontId::new(tokens::FS_0, fonts::sans())),
            (TextStyle::Body, FontId::new(tokens::FS_2, fonts::sans())),
            (TextStyle::Button, FontId::new(tokens::FS_1, fonts::sans())),
            (
                TextStyle::Monospace,
                FontId::new(tokens::FS_1, fonts::mono()),
            ),
            (
                TextStyle::Heading,
                FontId::new(tokens::FS_3, fonts::sans_semibold()),
            ),
            (field_text_style(), field_mono()),
        ]
        .into(),
        // A drag value is a number field: its number reads at the size every
        // other field draws its value at.
        drag_value_text_style: field_text_style(),
        ..Default::default()
    };

    // --------------------------------------------------------------- spacing
    let m = &t.metrics;
    style.spacing.item_spacing = egui::vec2(tokens::SP_4, tokens::SP_2);
    style.spacing.button_padding = egui::vec2(12.0, (m.ctl_h - 17.0).max(2.0) * 0.5);
    style.spacing.menu_margin = egui::Margin::same(5);
    style.spacing.window_margin = egui::Margin::same(tokens::SP_5 as i8);
    style.spacing.indent = 16.0;
    style.spacing.interact_size = egui::vec2(40.0_f32.max(m.ctl_h), m.ctl_h);
    style.spacing.combo_height = 260.0;
    style.spacing.icon_width = 14.0;
    style.spacing.icon_width_inner = 8.0;
    style.spacing.icon_spacing = 6.0;
    style.spacing.tooltip_width = 360.0;
    // A thin bar floating over the content's right edge, with no gutter of
    // its own: the thumb shows whenever a list overflows, widens under the
    // pointer, and its track appears only while it is dragged or hovered.
    // A band, a table head, a rule or a row's fill runs under it to the
    // pane's edge; text keeps clear of it on the pane's own right inset,
    // which is as wide as the widened thumb (`scroll_thumb_room`). egui's
    // solid bar paints its thumb in the inactive widget fill, which is
    // `bg-inset`, the track's own colour, so no list ever showed that it
    // scrolled; and a reserved gutter, solid or floating, cut every fill and
    // rule short of the edge beside a strip of bare pane.
    style.spacing.scroll = ScrollStyle {
        floating: true,
        bar_width: 10.0,
        floating_width: 6.0,
        floating_allocated_width: 0.0,
        handle_min_length: 30.0,
        bar_inner_margin: 3.0,
        bar_outer_margin: 0.0,
        foreground_color: true,
        dormant_background_opacity: 0.0,
        active_background_opacity: 0.0,
        interact_background_opacity: 0.4,
        dormant_handle_opacity: 0.35,
        active_handle_opacity: 0.5,
        interact_handle_opacity: 0.75,
        // egui fades the content at a scrolled edge by default, which greys
        // the last visible row of a table or line of a log as if it were
        // disabled. The thumb is the sign that more is there.
        fade: ScrollFadeStyle {
            strength: 0.0,
            ..ScrollFadeStyle::default()
        },
        ..ScrollStyle::solid()
    };

    // --------------------------------------------------------------- visuals
    let radius = corner_radius(t.radius);
    let visuals = &mut style.visuals;
    visuals.dark_mode = t.mode == Mode::Dark;
    visuals.override_text_color = None;

    visuals.panel_fill = c.bg_panel;
    visuals.window_fill = c.bg_elevated;
    visuals.window_stroke = Stroke::new(1.0, c.border_strong);
    visuals.window_corner_radius = corner_radius(t.radius_lg);
    visuals.window_shadow = t.shadow();
    visuals.popup_shadow = t.shadow();
    visuals.menu_corner_radius = corner_radius(t.radius_lg);

    visuals.extreme_bg_color = c.bg_inset;
    visuals.code_bg_color = c.bg_inset;
    visuals.faint_bg_color = c.bg_hover.gamma_multiply(0.5);

    visuals.widgets = Widgets {
        noninteractive: WidgetVisuals {
            bg_fill: c.bg_panel,
            weak_bg_fill: c.bg_panel,
            bg_stroke: Stroke::new(1.0, c.border),
            fg_stroke: Stroke::new(1.0, c.text),
            corner_radius: radius,
            expansion: 0.0,
        },
        inactive: WidgetVisuals {
            bg_fill: c.bg_inset,
            weak_bg_fill: c.bg_panel,
            bg_stroke: Stroke::new(1.0, c.border),
            fg_stroke: Stroke::new(1.0, c.text_dim),
            corner_radius: radius,
            expansion: 0.0,
        },
        hovered: WidgetVisuals {
            bg_fill: c.bg_hover,
            weak_bg_fill: c.bg_hover,
            bg_stroke: Stroke::new(1.0, c.border_strong),
            fg_stroke: Stroke::new(1.0, c.text),
            corner_radius: radius,
            expansion: 0.0,
        },
        active: WidgetVisuals {
            bg_fill: c.bg_active,
            weak_bg_fill: c.bg_active,
            bg_stroke: Stroke::new(1.0, c.border_strong),
            fg_stroke: Stroke::new(1.0, c.text),
            corner_radius: radius,
            expansion: 0.0,
        },
        open: WidgetVisuals {
            bg_fill: c.bg_active,
            weak_bg_fill: c.bg_active,
            bg_stroke: Stroke::new(1.0, c.border),
            fg_stroke: Stroke::new(1.0, c.text),
            corner_radius: radius,
            expansion: 0.0,
        },
    };

    visuals.selection = Selection {
        bg_fill: c.accent_dim,
        stroke: Stroke::new(1.0, c.accent),
    };
    visuals.hyperlink_color = c.accent;
    visuals.warn_fg_color = c.warn;
    visuals.error_fg_color = c.err;
    visuals.text_cursor = TextCursorStyle {
        stroke: Stroke::new(1.5, c.accent),
        ..Default::default()
    };

    visuals.striped = false;
    visuals.slider_trailing_fill = true;
    visuals.indent_has_left_vline = false;
    visuals.collapsing_header_frame = false;
    visuals.window_highlight_topmost = false;

    // ------------------------------------------------------------- animation
    style.animation_time = 0.16;

    style
}

/// How much of a scroll area's right edge its bar covers at its widest,
/// under the pointer: the room text laid out against that edge keeps clear
/// of. A floating bar takes no gutter, so content runs under it; a solid one
/// takes its gutter, and the room is that gutter.
#[must_use]
pub fn scroll_thumb_room(ui: &egui::Ui) -> f32 {
    let scroll = ui.spacing().scroll;
    if scroll.floating {
        scroll.bar_width + scroll.bar_outer_margin
    } else {
        scroll.allocated_width()
    }
}

fn corner_radius(radius: f32) -> CornerRadius {
    CornerRadius::same(radius.round().clamp(0.0, u8::MAX as f32) as u8)
}

/// Resolve a [`FontId`] for UI text at a given size and weight.
///
/// Weights follow the design spec: 400 regular, 500 medium, 600 semibold.
pub fn sans(size: f32, weight: FontWeight) -> FontId {
    FontId::new(size, weight.sans_family())
}

/// Resolve a [`FontId`] for monospace data text.
pub fn mono(size: f32, weight: FontWeight) -> FontId {
    FontId::new(size, weight.mono_family())
}

/// What a text input or a select draws the value it holds in: the body size,
/// so every field and every choice in a form reads at one size. Names,
/// numbers, expressions and code keep the mono face.
pub fn field_mono() -> FontId {
    mono(tokens::FS_2, FontWeight::Regular)
}

/// The face a chip prints in, and every control standing on a line of
/// chips: a compact select's choice, a field's text and its hint, a menu
/// button's label. One line, one size of type.
pub fn chip_mono() -> FontId {
    mono(tokens::FS_0, FontWeight::Regular)
}

/// [`field_mono`] for prose, and for a choice named in words.
pub fn field_sans() -> FontId {
    sans(tokens::FS_2, FontWeight::Regular)
}

/// The text style that resolves to [`field_mono`]: what a drag value draws
/// its number in.
pub fn field_text_style() -> TextStyle {
    TextStyle::Name("field".into())
}

/// Font weight selection (egui has no variable axis, so weights map to
/// dedicated families).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontWeight {
    /// 400.
    #[default]
    Regular,
    /// 500.
    Medium,
    /// 600.
    SemiBold,
}

impl FontWeight {
    fn sans_family(self) -> FontFamily {
        match self {
            FontWeight::Regular => fonts::sans(),
            FontWeight::Medium => fonts::sans_medium(),
            FontWeight::SemiBold => fonts::sans_semibold(),
        }
    }

    fn mono_family(self) -> FontFamily {
        match self {
            FontWeight::Regular => fonts::mono(),
            // Mono ships regular + medium; semibold falls back to medium.
            FontWeight::Medium | FontWeight::SemiBold => fonts::mono_medium(),
        }
    }
}

/// Linear interpolation between two colors in gamma space (for subtle
/// hover transitions on custom widgets).
pub fn mix(a: Color32, b: Color32, k: f32) -> Color32 {
    let k = k.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| -> u8 { (f32::from(x) + (f32::from(y) - f32::from(x)) * k) as u8 };
    Color32::from_rgba_premultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responsive_touch_metrics_are_transient_and_restore_user_density() {
        let ctx = Context::default();
        let theme = Theme {
            density: Density::Relaxed,
            ..Theme::default()
        };

        theme.apply_responsive_metrics_with_target(&ctx, Some(44.0));
        assert_eq!(Tokens::get(&ctx).metrics.ctl_h, 44.0);
        assert_eq!(Tokens::get(&ctx).metrics.row_h, 44.0);
        assert_eq!(ctx.global_style().spacing.interact_size.y, 44.0);
        assert_eq!(ctx.global_style().spacing.interact_size.x, 44.0);

        theme.apply_responsive_metrics_with_target(&ctx, None);
        assert_eq!(Tokens::get(&ctx).metrics.ctl_h, 32.0);
        assert_eq!(Tokens::get(&ctx).metrics.row_h, 33.0);
        assert_eq!(ctx.global_style().spacing.interact_size.y, 32.0);
    }

    #[test]
    fn system_mode_and_canvas_contrast_round_trip_as_user_preferences() {
        let theme = Theme {
            mode: Mode::System,
            canvas_contrast: 87,
            ..Theme::default()
        };

        let json = serde_json::to_string(&theme).expect("theme serializes");
        let restored: Theme = serde_json::from_str(&json).expect("theme deserializes");

        assert_eq!(restored, theme);
    }

    #[test]
    fn out_of_range_canvas_contrast_is_clamped() {
        let mut stored = serde_json::to_value(Theme::default()).expect("theme serializes");
        stored["canvas_contrast"] = 255.into();
        let restored: Theme =
            serde_json::from_value(stored).expect("theme contrast is recoverable");
        assert_eq!(restored.canvas_contrast, 100);
    }

    /// One frame of a canvas-like surface that, like the drawing canvases,
    /// takes focus on every press. Returns (has focus, ring visible).
    fn focus_frame(ctx: &Context, events: Vec<egui::Event>) -> (bool, bool) {
        let mut result = (false, false);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 400.0),
            )),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            let response = ui.interact(
                egui::Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(200.0, 200.0)),
                egui::Id::new("focus-visible-canvas"),
                egui::Sense::click_and_drag(),
            );
            if response.is_pointer_button_down_on() {
                response.request_focus();
            }
            result = (response.has_focus(), focus_is_visible(ui.ctx(), &response));
        });
        result
    }

    fn press(pressed: bool) -> Vec<egui::Event> {
        let at = egui::pos2(60.0, 60.0);
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    fn tab() -> Vec<egui::Event> {
        vec![egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]
    }

    fn settle(ctx: &Context, events: Vec<egui::Event>) -> (bool, bool) {
        focus_frame(ctx, events);
        focus_frame(ctx, Vec::new());
        focus_frame(ctx, Vec::new())
    }

    #[test]
    fn a_press_focuses_a_canvas_without_showing_its_ring() {
        let ctx = Context::default();
        focus_frame(&ctx, Vec::new());
        focus_frame(&ctx, press(true));
        assert_eq!(settle(&ctx, press(false)), (true, false));
    }

    #[test]
    fn tab_into_a_canvas_shows_its_ring_until_a_press_lands_on_it() {
        let ctx = Context::default();
        focus_frame(&ctx, Vec::new());
        assert_eq!(settle(&ctx, tab()), (true, true));

        focus_frame(&ctx, press(true));
        assert_eq!(settle(&ctx, press(false)), (true, false));
    }

    #[test]
    fn f6_shows_the_ring_of_a_canvas_a_press_focused() {
        let ctx = Context::default();
        focus_frame(&ctx, Vec::new());
        focus_frame(&ctx, press(true));
        assert_eq!(settle(&ctx, press(false)), (true, false));

        let f6 = vec![egui::Event::Key {
            key: egui::Key::F6,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }];
        assert_eq!(settle(&ctx, f6), (true, true));
    }

    /// Every rectangle a pass painted, with the stroke it was drawn in.
    fn stroked_rects(output: &egui::FullOutput) -> Vec<(egui::Rect, Stroke)> {
        output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(shape) => Some((shape.rect, shape.stroke)),
                _ => None,
            })
            .collect()
    }

    /// A kit button that keeps the keyboard once pressed, as many controls
    /// do, above a text field, in a themed context.
    struct Controls {
        ctx: Context,
        text: String,
        button: egui::Rect,
        field: egui::Rect,
        /// Whether the button and the field hold the keyboard.
        focus: (bool, bool),
    }

    impl Controls {
        fn new() -> Self {
            let ctx = Context::default();
            Theme::default().apply(&ctx);
            let mut controls = Self {
                ctx,
                text: String::from("10u"),
                button: egui::Rect::NOTHING,
                field: egui::Rect::NOTHING,
                focus: (false, false),
            };
            controls.pass(Vec::new());
            controls
        }

        fn pass(&mut self, events: Vec<egui::Event>) -> (egui::FullOutput, crate::probe::Geometry) {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                events,
                ..Default::default()
            };
            let Self {
                ctx,
                text,
                button,
                field,
                focus,
            } = self;
            crate::probe::pass(ctx, input, |ui| {
                let pressed = crate::widgets::Button::new("Add output").show(ui);
                if pressed.clicked() {
                    pressed.request_focus();
                }
                let typed = ui.add(egui::TextEdit::singleline(text));
                (*button, *field) = (pressed.rect, typed.rect);
                *focus = (pressed.has_focus(), typed.has_focus());
            })
        }

        /// A click at `at`, then the pointer gone so nothing shows hovered.
        fn click(&mut self, at: egui::Pos2) {
            self.pass(
                press(true)
                    .into_iter()
                    .map(|event| moved_to(event, at))
                    .collect(),
            );
            self.pass(
                press(false)
                    .into_iter()
                    .map(|event| moved_to(event, at))
                    .collect(),
            );
            self.pass(vec![egui::Event::PointerGone]);
        }

        /// The frame after the input settled, with the pointer away.
        fn settled(&mut self) -> (egui::FullOutput, crate::probe::Geometry) {
            self.pass(vec![egui::Event::PointerGone]);
            self.pass(Vec::new())
        }
    }

    fn moved_to(event: egui::Event, at: egui::Pos2) -> egui::Event {
        match event {
            egui::Event::PointerMoved(_) => egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                button,
                pressed,
                modifiers,
                ..
            } => egui::Event::PointerButton {
                pos: at,
                button,
                pressed,
                modifiers,
            },
            other => other,
        }
    }

    #[test]
    fn a_pressed_button_keeps_the_keyboard_without_any_ring() {
        let mut controls = Controls::new();
        controls.click(controls.button.center());
        let (output, geometry) = controls.settled();

        assert_eq!(
            controls.focus,
            (true, false),
            "the press focused the button"
        );
        assert_eq!(
            geometry.all("focus.ring"),
            Vec::new(),
            "a press draws no ring"
        );
        let accent = Tokens::get(&controls.ctx).color.accent;
        assert!(
            !stroked_rects(&output)
                .iter()
                .any(|(_, stroke)| stroke.width > 0.0 && stroke.color == accent),
            "nothing is outlined in the accent"
        );
    }

    #[test]
    fn tab_rings_the_button_it_reaches_in_a_neutral_grey() {
        let mut controls = Controls::new();
        controls.pass(tab());
        let (output, geometry) = controls.settled();

        assert_eq!(controls.focus, (true, false), "Tab reached the button");
        let ring = geometry.one("focus.ring").expect("Tab shows the ring");
        assert!(
            ring.contains_rect(controls.button),
            "the ring goes round the button"
        );
        let tokens = Tokens::get(&controls.ctx);
        let stroke = focus_ring_stroke(&tokens);
        assert_eq!(stroke.color, tokens.color.text_faint, "the ring is grey");
        assert_ne!(stroke.color, tokens.color.accent, "never the accent");
        assert!(
            stroked_rects(&output).contains(&(ring, stroke)),
            "the ring is painted in the focus stroke"
        );
    }

    /// Whether the field's own frame was painted in `stroke`.
    fn field_framed_in(controls: &Controls, output: &egui::FullOutput, stroke: Stroke) -> bool {
        stroked_rects(output).contains(&(controls.field, stroke))
    }

    #[test]
    fn a_clicked_text_field_keeps_its_idle_border_and_draws_no_ring() {
        let mut controls = Controls::new();
        controls.click(controls.field.center());
        let (output, geometry) = controls.settled();

        assert_eq!(controls.focus, (false, true), "the click opened the field");
        let style = controls.ctx.global_style();
        assert!(
            field_framed_in(&controls, &output, style.visuals.widgets.inactive.bg_stroke),
            "the open field keeps the border it has when idle"
        );
        assert!(
            !field_framed_in(&controls, &output, style.visuals.selection.stroke),
            "the open field is not framed in the selection colour"
        );
        assert_eq!(geometry.all("focus.ring"), Vec::new());
    }

    /// A form that opens on a click gives its field the keyboard in the pass
    /// of the click, away from the field; the field keeps it, and what is
    /// typed next lands in it.
    #[test]
    fn a_field_given_the_keyboard_on_a_press_elsewhere_keeps_it() {
        let ctx = Context::default();
        Theme::default().apply(&ctx);
        let id = egui::Id::new("focus-tests.opened-field");
        let mut text = String::new();
        let mut pass = |events: Vec<egui::Event>, give_keyboard: bool| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                events,
                ..Default::default()
            };
            let mut focused = false;
            let _ = ctx.run_ui(input, |ui| {
                let field = ui.add(egui::TextEdit::singleline(&mut text).id(id));
                if give_keyboard {
                    field.request_focus();
                }
                focused = field.has_focus();
            });
            focused
        };
        let away = egui::pos2(300.0, 250.0);
        pass(Vec::new(), false);
        pass(
            press(true)
                .into_iter()
                .map(|event| moved_to(event, away))
                .collect(),
            false,
        );
        pass(
            press(false)
                .into_iter()
                .map(|event| moved_to(event, away))
                .collect(),
            true,
        );
        assert!(
            pass(Vec::new(), false),
            "the field kept the keyboard it was given"
        );
        pass(vec![egui::Event::Text("GAIN".to_owned())], false);
        assert_eq!(text, "GAIN", "what was typed landed in it");
    }

    #[test]
    fn a_text_field_tab_reaches_keeps_its_idle_border_too() {
        let mut controls = Controls::new();
        controls.pass(tab());
        controls.pass(tab());
        let (output, geometry) = controls.settled();

        assert_eq!(
            controls.focus,
            (false, true),
            "the second Tab reached the field"
        );
        let style = controls.ctx.global_style();
        assert!(field_framed_in(
            &controls,
            &output,
            style.visuals.widgets.inactive.bg_stroke
        ));
        assert!(!field_framed_in(
            &controls,
            &output,
            style.visuals.selection.stroke
        ));
        assert_eq!(geometry.all("focus.ring"), Vec::new(), "the caret marks it");
    }
}
