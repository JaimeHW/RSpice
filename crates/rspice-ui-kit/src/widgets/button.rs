//! Buttons: the labeled control button (`Button`) and the square tool button
//! (`IconButton`).

use egui::{Rect, Response, Sense, Stroke, Ui, WidgetInfo, WidgetType, vec2};

use crate::icons::Icon;
use crate::theme::{self, FontWeight, mix};
use crate::tokens::{self, Tokens};

use super::{PROBLEM_MARK_GAP, PROBLEM_MARK_SIDE, Problem, mark_response_disabled};

fn trailing_shortcut(text: &str) -> Option<&str> {
    let (prefix, suffix) = text.rsplit_once('(')?;
    let shortcut = suffix.strip_suffix(')')?.trim();
    (!prefix.trim().is_empty() && !shortcut.is_empty() && shortcut.len() <= 24).then_some(shortcut)
}

/// A labeled button: bordered by default, filled when [`Button::accent`].
///
/// Matches the design's `.button` / `.button.primary`: control height, 10 px
/// horizontal padding, 1 px border, 11 px label, with an optional 13 px
/// leading icon.
pub struct Button<'a> {
    label: &'a str,
    icon: Option<Icon>,
    accent: bool,
    ghost: bool,
    destructive: bool,
    enabled: bool,
    compact: bool,
    min_width: f32,
    min_height: f32,
    max_width: Option<f32>,
    /// The width a row that shares its width out between its buttons gave
    /// this one, in place of the width its label asks for.
    width: Option<f32>,
    square: bool,
    menu: bool,
    mono: bool,
    selected: Option<bool>,
    accessible_label: Option<&'a str>,
    /// A problem's mark after the label: what pressing the button would
    /// show the reader, such as a check's findings.
    problem: Option<Problem>,
    /// Why the button is greyed: its disabled hover, and what a press on it
    /// says on the status bar.
    refusal: Option<String>,
    /// Whether its label takes the warning tone.
    warn: bool,
}

/// The least room a standard button keeps above and below its label, when
/// the row it stands in is shorter than the theme's control.
const LABEL_GAP: f32 = 3.0;

/// The chevron a menu button paints after its label, and the gap before it.
const MENU_CHEVRON: f32 = 11.0;
const MENU_CHEVRON_GAP: f32 = 4.0;

/// The gap a compact button leaves above and below itself inside its row, and
/// what it takes off each side of its label against a standard button.
const COMPACT_ROW_GAP: f32 = 3.0;
const COMPACT_PADDING_RELIEF: f32 = 6.0;

/// The least air a button given its width keeps either side of its label,
/// together: past that its frame would touch its words.
const LEAST_PADDING: f32 = 8.0;

/// The height of a standard control in `ui`: the theme's control height,
/// unless the row the control stands in set its own through
/// `interact_size`, as a bar shorter than a control does. Every standard kit
/// control and every egui button in that row then stands at one height.
#[must_use]
pub fn control_height(ui: &Ui) -> f32 {
    ui.spacing().interact_size.y
}

/// The height of a compact control in a row of the design's row height: the
/// row's last point is its rule, and what is left takes an equal gap above
/// and below. A touch shell gives nothing up: there it is the control height.
///
/// Public because a strip that draws its own controls must stand them at the
/// height the kit's compact button takes, or the two sit a point apart.
#[must_use]
pub fn compact_height(metrics: &tokens::Metrics) -> f32 {
    if metrics.is_touch() {
        metrics.ctl_h
    } else {
        (metrics.row_h - 1.0 - 2.0 * COMPACT_ROW_GAP).min(metrics.ctl_h)
    }
}

impl<'a> Button<'a> {
    /// A standard bordered button.
    pub fn new(label: &'a str) -> Self {
        Self {
            label,
            icon: None,
            accent: false,
            ghost: false,
            destructive: false,
            enabled: true,
            compact: false,
            min_width: 0.0,
            min_height: 0.0,
            max_width: None,
            width: None,
            square: false,
            menu: false,
            mono: false,
            selected: None,
            accessible_label: None,
            problem: None,
            refusal: None,
            warn: false,
        }
    }

    /// The label in the warning tone while `warn`: a button whose state the
    /// reader must act on, such as Save over the limit.
    #[must_use]
    pub const fn warn(mut self, warn: bool) -> Self {
        self.warn = warn;
        self
    }

    /// The same button greyed for `reason`, when there is one. The reason
    /// is the greyed button's hover, and a press on it, a tap included,
    /// hands it to the status bar, so it never lives only under a pointer.
    #[must_use]
    pub fn unavailable<S: Into<String>>(mut self, reason: Option<S>) -> Self {
        self.refusal = reason.map(Into::into);
        if self.refusal.is_some() {
            self.enabled = false;
        }
        self
    }

    /// The same button with `problem`'s mark after its label, when there is
    /// one: the worst of what the button's action found, such as Check with
    /// findings. A screen reader hears the severity before the label.
    pub fn problem(mut self, problem: Option<Problem>) -> Self {
        self.problem = problem;
        self
    }

    /// Mark the button as opening a menu: a painted chevron follows the label
    /// (IBM Plex has no glyph for one).
    pub fn menu(mut self) -> Self {
        self.menu = true;
        self
    }

    /// Make the button a toggle, lit while `selected`: the pressed fill, the
    /// strong border and the full text ink, with no accent. For a toggle that
    /// stands among buttons, as a plot's grid or scale does on its bar, where
    /// it reads as one of them rather than as a chip of another family.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }

    /// Print the label in the chips' mono face, for a button standing on a
    /// line of chips and compact selects, which print in it.
    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    /// Shorten the control for a verb that lives inside a table row.
    ///
    /// A row is as tall as the design's row height, which is the control
    /// height or a point over it: a standard button in one is clipped at both
    /// ends. A compact button gives up six points of height and six of label
    /// padding, which is also what keeps a row of four verbs from spending a
    /// table's whole trailing column. A touch shell is left alone — there the
    /// control height is the touch target and may not be given up.
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    /// Add a leading 13 px icon.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Render as the primary accent action.
    pub fn accent(mut self) -> Self {
        self.accent = true;
        self
    }

    /// Keep the standard border while using a transparent resting fill.
    pub fn ghost(mut self) -> Self {
        self.ghost = true;
        self
    }

    /// Mark the action as destructive.
    ///
    /// With [`Button::accent`] it fills with the error color — the dialog
    /// grammar's destructive primary, kept for the confirmation of an
    /// irreversible delete. A bordered button is left as it is: its label is
    /// ordinary text on the ordinary border, because a row of buttons with one
    /// painted red reads as an alarm rather than as a choice, and the verb on
    /// it already says what it does.
    pub fn destructive(mut self, destructive: bool) -> Self {
        self.destructive = destructive;
        self
    }

    /// Enable or disable interaction (disabled renders at 40 % opacity).
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Enforce a minimum width (label centered).
    pub fn min_width(mut self, min_width: f32) -> Self {
        self.min_width = min_width;
        self
    }

    /// Lay the button out at `width`, its label centred in it, for a row
    /// that shares one width out between its buttons so they span it edge to
    /// edge. A width too narrow for the label and [`LEAST_PADDING`] is widened
    /// to that, so the label is never cut; the row that asked can tell by
    /// [`Button::measured_width`].
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// Enforce a minimum height, used by responsive surfaces whose final
    /// cascade raises interactive controls to the 44 px touch target.
    pub fn min_height(mut self, min_height: f32) -> Self {
        self.min_height = min_height;
        self
    }

    /// Constrain the control to a responsive cell and wrap its visible label.
    pub fn max_width(mut self, max_width: f32) -> Self {
        self.max_width = Some(max_width.max(1.0));
        self
    }

    /// Supply a contextual accessible name without changing visible copy.
    /// Drop the corner radius.
    ///
    /// For a full-bleed button that sits flush against a panel edge: a rounded
    /// corner there reads as a control floating inside the panel rather than
    /// as the panel's own last row.
    pub fn square(mut self) -> Self {
        self.square = true;
        self
    }

    pub fn accessible_label(mut self, accessible_label: &'a str) -> Self {
        self.accessible_label = Some(accessible_label);
        self
    }

    /// The width the leading icon, the problem mark and the menu chevron add
    /// to the label.
    fn icon_width(&self) -> f32 {
        let leading = if self.icon.is_some() { 13.0 + 6.0 } else { 0.0 };
        let mark = if self.problem.is_some() {
            PROBLEM_MARK_GAP + PROBLEM_MARK_SIDE
        } else {
            0.0
        };
        let trailing = if self.menu {
            MENU_CHEVRON_GAP + MENU_CHEVRON
        } else {
            0.0
        };
        leading + mark + trailing
    }

    /// What `compact` gives up here, which is nothing in a touch shell.
    fn compact_relief(&self, t: &Tokens, relief: f32) -> f32 {
        if self.compact && !t.metrics.is_touch() {
            relief
        } else {
            0.0
        }
    }

    /// The label galley and the width the control is laid out at.
    ///
    /// One owner for that arithmetic, because two surfaces ask for it: the
    /// paint below, and a caller sizing a neighbouring control against the
    /// space this one leaves.
    fn measure(&self, ui: &Ui, fg: egui::Color32) -> (std::sync::Arc<egui::Galley>, f32) {
        let t = Tokens::get(ui.ctx());
        let font_id = if self.mono {
            theme::chip_mono()
        } else {
            theme::sans(
                tokens::FS_1,
                if self.accent {
                    FontWeight::SemiBold
                } else {
                    FontWeight::Regular
                },
            )
        };
        let mut job = egui::text::LayoutJob::default();
        if let Some(max_width) = self.max_width {
            job.wrap.max_width = (max_width - 20.0).max(1.0);
        }
        job.append(
            self.label,
            0.0,
            egui::TextFormat {
                font_id,
                color: fg,
                ..Default::default()
            },
        );
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        let icon_w = self.icon_width();
        let padding = 20.0 - self.compact_relief(&t, COMPACT_PADDING_RELIEF);
        let content = galley.size().x + icon_w;
        let unconstrained_width = match self.width {
            Some(width) => width.max(content + LEAST_PADDING),
            None => (content + padding).max(self.min_width),
        };
        let width = self
            .max_width
            .map_or(unconstrained_width, |max_width| {
                unconstrained_width.min(max_width)
            })
            .max(if t.metrics.is_touch() {
                t.metrics.touch_target()
            } else {
                0.0
            });
        (galley, width)
    }

    /// The width [`Button::show`] will take, asked before it is shown.
    ///
    /// A toolbar with one control that grows into whatever the fixed controls
    /// leave has to know that remainder before it lays the growing one out. The
    /// only honest source for it is the arithmetic the paint uses; a width
    /// authored beside the row is a second account of it, free to drift the
    /// first time a label changes.
    pub fn measured_width(&self, ui: &Ui) -> f32 {
        self.measure(ui, egui::Color32::PLACEHOLDER).1
    }

    /// Show the button.
    pub fn show(self, ui: &mut Ui) -> Response {
        let t = Tokens::get(ui.ctx());
        let c = &t.color;

        let fg = if self.accent {
            if self.destructive {
                // Dark ink over the error fill, mirroring accent_ink.
                mix(c.err, egui::Color32::BLACK, 0.82)
            } else {
                c.accent_ink
            }
        } else if self.warn {
            c.warn
        } else {
            c.text
        };
        // A disabled control is dimmed, its words included. `Painter::galley`
        // applies its colour argument only to the sections that set none, and
        // `measure` bakes one into every section, so dimming at the call site
        // left a disabled button's label exactly as bright as a live one's —
        // the frame faded and the words did not.
        let opacity = if self.enabled { 1.0 } else { 0.4 };
        let fg = fg.gamma_multiply(opacity);
        let (galley, width) = self.measure(ui, fg);
        let content_width = galley.size().x + self.icon_width();
        // A compact button is sized from the row it sits in, not from the
        // control height: the row's last point is its rule, and what is left
        // takes an equal gap above and below, so the two are never a point
        // apart. Deriving it from the control height instead left whichever of
        // the two densities had an odd remainder visibly off-centre.
        let height = if self.compact_relief(&t, 1.0) > 0.0 {
            compact_height(&t.metrics).max(galley.size().y + 4.0)
        } else {
            control_height(ui).max(galley.size().y + 2.0 * LABEL_GAP)
        }
        .max(self.min_height);
        let (rect, mut response) = ui.allocate_exact_size(
            vec2(width, height),
            if self.enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if !self.enabled {
            mark_response_disabled(&mut response);
        }
        if let Some(reason) = &self.refusal {
            if super::pressed_while_disabled(ui, &response) {
                super::refuse_press(ui.ctx(), reason.as_str());
            }
            response = response.on_disabled_hover_text(reason.as_str());
        }

        response.widget_info(|| {
            let enabled = self.enabled && ui.is_enabled();
            let label = self.accessible_label.unwrap_or(self.label);
            let label = match self.problem {
                Some(problem) => problem.announce(label),
                None => label.to_owned(),
            };
            match self.selected {
                Some(selected) => {
                    WidgetInfo::selected(WidgetType::Button, enabled, selected, label)
                }
                None => WidgetInfo::labeled(WidgetType::Button, enabled, label),
            }
        });
        if !ui.is_rect_visible(rect) {
            return response;
        }

        let hover = ui.ctx().animate_bool_with_time(
            response.id,
            response.hovered() && self.enabled,
            ui.style().animation_time,
        );
        let pressed = response.is_pointer_button_down_on() && self.enabled;

        let (fill, stroke_color) = if self.accent {
            // Hover brightens, press darkens the fill (accent or err).
            let base = if self.destructive { c.err } else { c.accent };
            let fill = if pressed {
                mix(base, egui::Color32::BLACK, 0.06)
            } else {
                mix(base, egui::Color32::WHITE, hover * 0.07)
            };
            (fill, fill)
        } else if self.selected == Some(true) {
            (c.bg_active, c.border_strong)
        } else if self.ghost {
            // Transparent at rest; the standard border remains visible.
            let fill = if pressed {
                c.bg_active
            } else {
                mix(egui::Color32::TRANSPARENT, c.bg_hover, hover)
            };
            (fill, mix(c.border, c.border_strong, hover))
        } else {
            let fill = if pressed {
                c.bg_active
            } else {
                mix(c.bg_panel_2, c.bg_hover, hover)
            };
            (fill, mix(c.border, c.border_strong, hover))
        };

        let painter = ui.painter();
        painter.rect(
            rect,
            if self.square {
                egui::CornerRadius::ZERO
            } else {
                t.radius.into()
            },
            fill.gamma_multiply(opacity),
            Stroke::new(1.0, stroke_color.gamma_multiply(opacity)),
            egui::StrokeKind::Inside,
        );

        let mut x = rect.center().x - content_width * 0.5;
        if let Some(icon) = self.icon {
            let icon_rect =
                Rect::from_center_size(egui::pos2(x + 6.5, rect.center().y), vec2(13.0, 13.0));
            icon.paint(painter, icon_rect, fg);
            x += 13.0 + 6.0;
        }
        let text_y = rect.center().y - galley.size().y * 0.5;
        painter.galley(egui::pos2(x, text_y), galley.clone(), fg);
        x += galley.size().x;
        if let Some(problem) = self.problem {
            let mark = Rect::from_min_size(
                egui::pos2(
                    x + PROBLEM_MARK_GAP,
                    rect.center().y - PROBLEM_MARK_SIDE * 0.5,
                ),
                vec2(PROBLEM_MARK_SIDE, PROBLEM_MARK_SIDE),
            );
            super::paint_status_mark(
                painter,
                mark,
                problem.mark(),
                problem.color(c).gamma_multiply(opacity),
            );
            x += PROBLEM_MARK_GAP + PROBLEM_MARK_SIDE;
        }
        if self.menu {
            let left = x + MENU_CHEVRON_GAP;
            let chevron = Rect::from_min_size(
                egui::pos2(left, rect.center().y - MENU_CHEVRON * 0.5),
                vec2(MENU_CHEVRON, MENU_CHEVRON),
            );
            Icon::ChevronDown.paint(painter, chevron, fg);
        }
        if self.enabled {
            response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        theme::paint_focus_ring_outset(ui, &response, rect);
        response
    }
}

/// A 28 × 28 square tool button holding a 16 px stroke icon.
///
/// Matches the design's `.icon-btn`: transparent at rest, hover fill, active
/// fill, and an "on" state (accent wash + accent icon) for latched tools.
pub struct IconButton<'a> {
    icon: Icon,
    on: bool,
    plain: bool,
    enabled: bool,
    tooltip: Option<&'a str>,
    toggle: bool,
    size: egui::Vec2,
}

impl<'a> IconButton<'a> {
    /// A tool button for `icon`.
    pub fn new(icon: Icon) -> Self {
        Self {
            icon,
            on: false,
            plain: false,
            enabled: true,
            tooltip: None,
            toggle: false,
            size: vec2(28.0, 28.0),
        }
    }

    /// Latched ("on") state — accent wash background, accent icon.
    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self.toggle = true;
        self
    }

    /// Light the latched state without the accent: the pressed fill and the
    /// full text ink. For a control on a pane or its header, where no accent
    /// is drawn.
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    /// Enable or disable interaction (disabled renders at 35 % opacity).
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Hover tooltip.
    pub fn tooltip(mut self, tooltip: &'a str) -> Self {
        self.tooltip = Some(tooltip);
        self
    }

    /// Override the square side length (default 28).
    pub fn side(mut self, side: f32) -> Self {
        self.size = vec2(side, side);
        self
    }

    /// Override width and height independently for CSS contracts such as the
    /// desktop title/dialog icon button (28 × 27 px).
    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.size = vec2(width, height);
        self
    }

    /// Show the button.
    pub fn show(self, ui: &mut Ui) -> Response {
        let t = Tokens::get(ui.ctx());
        let c = &t.color;
        let size = if t.metrics.is_touch() {
            let side = t.metrics.touch_target();
            vec2(self.size.x.max(side), self.size.y.max(side))
        } else {
            self.size
        };

        let (rect, mut response) = ui.allocate_exact_size(
            size,
            if self.enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if !self.enabled {
            mark_response_disabled(&mut response);
        }
        let accessible_label = self.tooltip.unwrap_or_else(|| self.icon.accessible_label());
        response.widget_info(|| {
            if self.toggle {
                WidgetInfo::selected(
                    WidgetType::Button,
                    self.enabled && ui.is_enabled(),
                    self.on,
                    accessible_label,
                )
            } else {
                WidgetInfo::labeled(
                    WidgetType::Button,
                    self.enabled && ui.is_enabled(),
                    accessible_label,
                )
            }
        });
        if let Some(shortcut) = trailing_shortcut(accessible_label) {
            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_keyboard_shortcut(shortcut);
            });
        }
        if !ui.is_rect_visible(rect) {
            return response;
        }

        let hover = ui.ctx().animate_bool_with_time(
            response.id,
            response.hovered() && self.enabled,
            ui.style().animation_time,
        );
        let pressed = response.is_pointer_button_down_on() && self.enabled;

        let opacity = if self.enabled { 1.0 } else { 0.35 };
        let (fill, icon_color) = if self.on && self.plain {
            (c.bg_active, c.text)
        } else if self.on {
            (c.accent_dim, c.accent)
        } else if pressed {
            (c.bg_active, c.text)
        } else {
            (
                mix(egui::Color32::TRANSPARENT, c.bg_hover, hover),
                mix(c.text_dim, c.text, hover),
            )
        };

        let painter = ui.painter();
        if fill != egui::Color32::TRANSPARENT {
            painter.rect_filled(rect, t.radius, fill.gamma_multiply(opacity));
        }
        let icon_rect = Rect::from_center_size(rect.center(), vec2(16.0, 16.0));
        self.icon
            .paint(painter, icon_rect, icon_color.gamma_multiply(opacity));

        if let Some(tooltip) = self.tooltip {
            // An icon button carries no visible label, so the tooltip is the
            // only place its name is written. It has to survive being
            // disabled, which is the state a reader is most likely to be
            // hovering it to understand.
            response = if self.enabled {
                response.on_hover_text(tooltip)
            } else {
                response.on_disabled_hover_text(tooltip)
            };
        }
        if self.enabled {
            response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        theme::paint_focus_ring_outset(ui, &response, rect);
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::HeadlessContext as _;

    fn accesskit_nodes(
        mut add_contents: impl FnMut(&mut egui::Ui),
    ) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
        let ctx = egui::Context::default();
        crate::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        ctx.run_headless(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| add_contents(ui));
        })
        .platform_output
        .accesskit_update
        .expect("AccessKit tree update")
        .nodes
    }

    /// Every string these buttons and their tooltips paint, in one pass.
    fn painted_text(mut add_contents: impl FnMut(&mut egui::Ui)) -> Vec<String> {
        fn walk(shape: &egui::epaint::Shape, out: &mut Vec<String>) {
            match shape {
                egui::epaint::Shape::Text(text) => out.push(text.galley.text().to_owned()),
                egui::epaint::Shape::Vec(shapes) => {
                    for shape in shapes {
                        walk(shape, out);
                    }
                }
                _ => {}
            }
        }

        let ctx = egui::Context::default();
        crate::Theme::default().apply(&ctx);
        // A tooltip opens on the pointer, and a headless pass has none. This
        // is egui's own switch for laying every popup out anyway; it does not
        // bypass the check that decides *which* tooltip a response owns, so a
        // disabled tooltip still only appears if the response reports itself
        // disabled.
        ctx.memory_mut(|memory| memory.set_everything_is_visible(true));
        // Two passes: a tooltip is an `Area`, which cannot place itself until
        // a previous pass has measured it.
        let mut shapes = Vec::new();
        for _ in 0..2 {
            shapes = ctx
                .run_headless(Default::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| add_contents(ui));
                })
                .shapes;
        }

        let mut painted = Vec::new();
        for clipped in &shapes {
            walk(&clipped.shape, &mut painted);
        }
        painted
    }

    #[test]
    fn a_disabled_button_shows_the_reason_its_call_site_attached() {
        let painted = painted_text(|ui| {
            Button::new("Run simulation")
                .enabled(false)
                .show(ui)
                .on_disabled_hover_text("No analysis is selected");
        });

        assert!(
            painted.iter().any(|text| text == "No analysis is selected"),
            "the disabled reason was never painted: {painted:?}"
        );
    }

    #[test]
    fn an_enabled_button_withholds_the_disabled_reason() {
        let painted = painted_text(|ui| {
            Button::new("Run simulation")
                .show(ui)
                .on_disabled_hover_text("No analysis is selected");
        });

        assert!(
            !painted.iter().any(|text| text == "No analysis is selected"),
            "a reachable button explained why it was blocked: {painted:?}"
        );
    }

    #[test]
    fn a_disabled_icon_button_keeps_the_tooltip_that_names_it() {
        let painted = painted_text(|ui| {
            IconButton::new(Icon::Grid)
                .tooltip("Grid visibility")
                .enabled(false)
                .show(ui);
        });

        assert!(
            painted.iter().any(|text| text == "Grid visibility"),
            "an icon-only button lost its only label: {painted:?}"
        );
    }

    #[test]
    fn labeled_button_publishes_button_role_and_name() {
        let nodes = accesskit_nodes(|ui| {
            Button::new("Run simulation").show(ui);
        });

        assert!(nodes.iter().any(|(_, node)| {
            node.role() == egui::accesskit::Role::Button && node.label() == Some("Run simulation")
        }));
    }

    #[test]
    fn a_toggle_button_publishes_its_state_and_a_plain_one_none() {
        let nodes = accesskit_nodes(|ui| {
            Button::new("Grid").selected(true).show(ui);
            Button::new("Limits").selected(false).show(ui);
            Button::new("Export").show(ui);
        });
        let toggled = |label: &str| {
            nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))
                .map(|(_, node)| node.toggled())
                .expect("the button is in the tree")
        };

        assert_eq!(toggled("Grid"), Some(egui::accesskit::Toggled::True));
        assert_eq!(toggled("Limits"), Some(egui::accesskit::Toggled::False));
        assert_eq!(toggled("Export"), None);
    }

    #[test]
    fn latched_icon_button_publishes_toggle_state() {
        let nodes = accesskit_nodes(|ui| {
            IconButton::new(Icon::Grid)
                .tooltip("Grid visibility")
                .on(true)
                .show(ui);
        });

        assert!(nodes.iter().any(|(_, node)| {
            node.role() == egui::accesskit::Role::Button
                && node.label() == Some("Grid visibility")
                && node.toggled() == Some(egui::accesskit::Toggled::True)
        }));
    }

    #[test]
    fn shortcut_suffix_is_exposed_without_guessing_non_shortcut_tooltips() {
        assert_eq!(trailing_shortcut("Run simulation (F5)"), Some("F5"));
        assert_eq!(
            trailing_shortcut("Redo (Ctrl+Shift+Z)"),
            Some("Ctrl+Shift+Z")
        );
        assert_eq!(trailing_shortcut("Grid: dots - click for lines"), None);
    }

    /// A greyed button pressed hands the reason it was greyed for to the
    /// status bar, and one pressed while live hands nothing.
    #[test]
    fn a_greyed_button_pressed_hands_its_reason_to_the_status_bar() {
        let ctx = egui::Context::default();
        crate::Theme::default().apply(&ctx);
        let press = |reason: Option<&str>| {
            let mut rect = egui::Rect::NOTHING;
            // Two passes to lay the button out, then one that presses and
            // releases on its centre.
            for pass in 0..3 {
                let at = rect.center();
                let events = if pass == 2 {
                    vec![
                        egui::Event::PointerMoved(at),
                        egui::Event::PointerButton {
                            pos: at,
                            button: egui::PointerButton::Primary,
                            pressed: true,
                            modifiers: egui::Modifiers::default(),
                        },
                        egui::Event::PointerButton {
                            pos: at,
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            modifiers: egui::Modifiers::default(),
                        },
                    ]
                } else {
                    Vec::new()
                };
                let _ = ctx.run_headless(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            rect = Button::new("Sweep").unavailable(reason).show(ui).rect;
                        });
                    },
                );
            }
            crate::widgets::take_refused_press(&ctx)
        };

        assert_eq!(
            press(Some("Select a variable first.")).as_deref(),
            Some("Select a variable first.")
        );
        assert_eq!(press(None), None, "a live button refuses nothing");
    }
}
