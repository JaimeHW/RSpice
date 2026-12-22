//! A row of switches in one bordered group: the severity filters a list of
//! findings stands under.
//!
//! It is the [`segmented`](super::segmented) control's grammar for a set of
//! switches rather than one choice: one bordered inset group, each switch
//! that is on lifted with full-contrast text and a fill one step above the
//! band's, quieter than a chosen segment's, since several stand lit at
//! once. A switch
//! may lead with the status mark of what it lists, in that mark's own colour
//! while it is on and in a faint grey while it is off, so the colour on the
//! line is the marks', never the group's.
//!
//! Each switch says how many of its kind there are, and looks off while there
//! are none. It stands as wide with none as with ninety-nine, so the line
//! does not shift as findings come and go.

use egui::{Color32, Rect, Sense, Stroke, Ui, WidgetInfo, WidgetType, vec2};

use super::status_mark::{PROBLEM_MARK_GAP, PROBLEM_MARK_SIDE, StatusMark, paint_status_mark};
use crate::theme::{self, mix};
use crate::tokens::Tokens;

/// The space between a switch's edge and what it prints.
const PADDING: f32 = 8.0;

/// One switch of a [`toggle_group`].
#[derive(Debug, Clone)]
pub struct GroupToggle {
    /// The status mark it leads with, and that mark's colour while it is lit.
    pub mark: Option<(StatusMark, Color32)>,
    /// How many of its kind there are to show.
    pub count: usize,
    /// What one of them is called, and what any other number of them is.
    pub words: [&'static str; 2],
    /// Whether they are shown.
    pub on: bool,
}

impl GroupToggle {
    /// What it says: "1 Error", "2 Errors".
    fn label(&self) -> String {
        let [one, many] = self.words;
        let word = if self.count == 1 { one } else { many };
        format!("{} {word}", self.count)
    }

    /// Whether it is drawn on: it shows its kind, and there are some.
    const fn is_lit(&self) -> bool {
        self.on && self.count > 0
    }

    /// Whether a press does anything. One that is on with nothing to show
    /// already looks off, so a press meant to turn it on would hide what
    /// comes next.
    const fn is_pressable(&self) -> bool {
        self.count > 0 || !self.on
    }
}

/// Each switch's width: what it prints, or what it would for a count of two
/// digits where that is wider, inside its padding.
fn widths(ui: &Ui, toggles: &[GroupToggle]) -> Vec<f32> {
    let t = Tokens::get(ui.ctx());
    let floor = if t.metrics.is_touch() {
        t.metrics.touch_target()
    } else {
        0.0
    };
    toggles
        .iter()
        .map(|toggle| {
            let text = [toggle.label(), format!("00 {}", toggle.words[1])]
                .into_iter()
                .map(|text| {
                    ui.painter()
                        .layout_no_wrap(text, theme::chip_mono(), t.color.text)
                        .size()
                        .x
                })
                .fold(0.0, f32::max);
            let mark = if toggle.mark.is_some() {
                PROBLEM_MARK_SIDE + PROBLEM_MARK_GAP
            } else {
                0.0
            };
            (PADDING * 2.0 + mark + text).ceil().max(floor)
        })
        .collect()
}

/// How wide [`toggle_group`] stands for `toggles`, so a line can make room
/// for it before it draws it.
pub fn toggle_group_width(ui: &Ui, toggles: &[GroupToggle]) -> f32 {
    widths(ui, toggles).iter().sum()
}

/// Draw `toggles` as one group at the kit's compact control height. Returns
/// the index of the switch pressed; the caller owns each switch's state.
pub fn toggle_group(ui: &mut Ui, id_salt: &'static str, toggles: &[GroupToggle]) -> Option<usize> {
    if toggles.is_empty() {
        return None;
    }
    let t = Tokens::get(ui.ctx());
    let c = &t.color;
    let widths = widths(ui, toggles);
    let height = super::compact_height(&t.metrics);
    let (rect, _) = ui.allocate_exact_size(vec2(widths.iter().sum(), height), Sense::hover());
    let painter = ui.painter().clone();
    painter.rect(
        rect,
        t.radius,
        c.bg_inset,
        Stroke::new(1.0, c.border),
        egui::StrokeKind::Inside,
    );
    // Switch edges fall on whole pixels, so every divider is the same crisp
    // line whichever switches are on.
    let pixels = painter.pixels_per_point();
    let snap = |x: f32| (x * pixels).round() / pixels;
    let round = (t.radius - 1.0).clamp(0.0, f32::from(u8::MAX)) as u8;
    let mark_off = mix(c.text_faint, c.border_strong, 0.5);
    let mut pressed = None;
    let mut left = rect.left();
    for (index, (toggle, width)) in toggles.iter().zip(&widths).enumerate() {
        let first = index == 0;
        let last = index + 1 == toggles.len();
        let right = if last {
            rect.right()
        } else {
            snap(left + width)
        };
        let cell = Rect::from_min_max(
            egui::pos2(left, rect.top()),
            egui::pos2(right, rect.bottom()),
        );
        left = right;
        let (label, lit, pressable) = (toggle.label(), toggle.is_lit(), toggle.is_pressable());
        let response = ui.interact(
            cell,
            ui.make_persistent_id((id_salt, index)),
            if pressable {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        response.widget_info(|| {
            WidgetInfo::selected(
                WidgetType::SelectableLabel,
                ui.is_enabled() && pressable,
                lit,
                &label,
            )
        });
        let hovered = pressable && response.hovered();
        // A hovered switch that is off stays below a lit one's fill, so a
        // hover never reads as the switch turning on.
        let fill = if lit {
            c.bg_hover
        } else if hovered {
            c.bg_panel
        } else {
            Color32::TRANSPARENT
        };
        if fill != Color32::TRANSPARENT {
            // The fill keeps clear of the group's border; the end switches
            // round their outer corners with the group.
            let corners = egui::CornerRadius {
                nw: if first { round } else { 0 },
                sw: if first { round } else { 0 },
                ne: if last { round } else { 0 },
                se: if last { round } else { 0 },
            };
            let filled = Rect::from_min_max(
                egui::pos2(cell.left() + f32::from(u8::from(first)), cell.top() + 1.0),
                egui::pos2(
                    cell.right() - f32::from(u8::from(last)),
                    cell.bottom() - 1.0,
                ),
            );
            painter.rect_filled(filled, corners, fill);
        }
        // Two switches that are on part with a seam of the group's ground, so
        // they read as two lifted switches and not one; two that are off part
        // with a hair rule; beside one that is on, its fill is the edge.
        if !first {
            let divider = match (toggles[index - 1].is_lit(), lit) {
                (true, true) => Some(c.bg_inset),
                (false, false) => Some(c.border),
                _ => None,
            };
            if let Some(color) = divider {
                painter.vline(
                    painter.round_to_pixel_center(cell.left()),
                    egui::Rangef::new(cell.top() + 1.0, cell.bottom() - 1.0),
                    Stroke::new(1.0, color),
                );
            }
        }
        let ink = if lit {
            c.text
        } else if hovered {
            c.text_dim
        } else {
            c.text_faint
        };
        let galley = painter.layout_no_wrap(label, theme::chip_mono(), ink);
        let mark_advance = if toggle.mark.is_some() {
            PROBLEM_MARK_SIDE + PROBLEM_MARK_GAP
        } else {
            0.0
        };
        let mut x = cell.center().x - (mark_advance + galley.size().x) * 0.5;
        if let Some((mark, color)) = toggle.mark {
            let at = Rect::from_center_size(
                egui::pos2(x + PROBLEM_MARK_SIDE * 0.5, cell.center().y),
                egui::Vec2::splat(PROBLEM_MARK_SIDE),
            );
            paint_status_mark(&painter, at, mark, if lit { color } else { mark_off });
            x += mark_advance;
        }
        painter.galley(
            egui::pos2(x, cell.center().y - galley.size().y * 0.5),
            galley,
            ink,
        );
        theme::paint_focus_ring(ui, &response, cell);
        if pressable
            && response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
        {
            pressed = Some(index);
        }
    }
    pressed
}
