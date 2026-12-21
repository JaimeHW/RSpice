//! The mockup's `.segmented` control: contiguous option buttons in one
//! bordered group.
//!
//! A segmented control is how this product says "one of these, and here are
//! all of them" in a single row — the scope of a browser, the mode of a
//! preference. It reads as one object: a shared border and inset fill, hair
//! rules between the options, and the chosen one lifted with the active fill
//! and full-contrast text. Arrow keys walk the options, because a control
//! that behaves like a radio group must be reachable like one.
//!
//! It draws no accent underline. An underline is how a tab says it opens onto
//! the page under the strip it stands on; a bordered group floats in its row,
//! and an underline there only flattened the chosen option's foot and cut the
//! group's rounded corner.

use egui::{Rect, Sense, Stroke, Ui, WidgetInfo, WidgetType, vec2};

use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

/// `.segmented button { min-width: 54px; padding: 0 8px; }`
const SEGMENT_MIN_WIDTH: f32 = 54.0;
const SEGMENT_HORIZONTAL_PADDING: f32 = 8.0;
const PHONE_MAX_WIDTH: f32 = 560.0;

/// How the group sizes itself against the space it is given.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SegmentedWidth {
    /// Hug the options, as `display: inline-flex` does. The group is an
    /// object in a row, not the row itself.
    Natural,
    /// Fill the available width at the phone breakpoint, where the owning
    /// grid item stretches. The options keep their natural widths and the
    /// remaining inset area stays deliberately blank.
    PhoneStretch,
    /// Fill the available width in equal segments, as a control in a form's
    /// field column does, so the options stand in that column's thirds or
    /// quarters. A label wider than its share gives the group its natural
    /// proportions instead, stretched to the width. For a group whose caller
    /// sized the width to agree with the controls above and below it.
    Equal,
    /// Equal segments, each as wide as the widest option: a form's control,
    /// as wide as its options say and no wider however wide its column. Where
    /// the column is narrower, the group keeps its options' proportions.
    Fitted,
}

/// Each option's width when the group hugs its options.
fn natural_widths(ui: &Ui, options: &[&str]) -> Vec<f32> {
    let t = Tokens::get(ui.ctx());
    options
        .iter()
        .map(|label| {
            let text_width = ui.fonts_mut(|fonts| {
                fonts
                    .layout_no_wrap(
                        (*label).to_owned(),
                        theme::sans(tokens::FS_0, FontWeight::Regular),
                        t.color.text,
                    )
                    .size()
                    .x
            });
            (text_width + SEGMENT_HORIZONTAL_PADDING * 2.0).max(SEGMENT_MIN_WIDTH)
        })
        .collect()
}

/// How wide a [`SegmentedWidth::Natural`] group of `options` stands, for a
/// panel sized from the rows it holds.
pub fn segmented_natural_width(ui: &Ui, options: &[&str]) -> f32 {
    natural_widths(ui, options).iter().sum()
}

/// How wide a [`SegmentedWidth::Fitted`] group of `options` stands: a
/// segment for each option, each the widest option's width. Groups that
/// stand one above another agree by each drawing [`SegmentedWidth::Equal`]
/// in the widest of their fitted widths.
pub fn segmented_fitted_width(ui: &Ui, options: &[&str]) -> f32 {
    let widest = natural_widths(ui, options).into_iter().fold(0.0, f32::max);
    widest * options.len() as f32
}

/// Contiguous option buttons matching the mockup `.segmented` control.
///
/// Returns whether the selection changed.
pub fn segmented(
    ui: &mut Ui,
    id_salt: &'static str,
    options: &[&str],
    selected: &mut usize,
    sizing: SegmentedWidth,
) -> bool {
    segmented_where(ui, id_salt, options, &[], selected, sizing)
}

/// A [`segmented`] group whose options stand greyed where `enabled` says
/// `false`: drawn in the faint tone, never hovered or chosen. An option
/// past the end of `enabled` is enabled.
///
/// Returns whether the selection changed.
pub fn segmented_where(
    ui: &mut Ui,
    id_salt: &'static str,
    options: &[&str],
    enabled: &[bool],
    selected: &mut usize,
    sizing: SegmentedWidth,
) -> bool {
    let t = Tokens::get(ui.ctx());
    let height = super::control_height(ui);
    let natural_widths = natural_widths(ui, options);
    let desired_width = natural_widths.iter().sum::<f32>();
    let phone = ui.ctx().content_rect().width() <= PHONE_MAX_WIDTH;
    let fitted = sizing == SegmentedWidth::Fitted;
    let fill = sizing == SegmentedWidth::Equal || fitted;
    let width = if fitted {
        segmented_fitted_width(ui, options).min(ui.available_width())
    } else if fill || (phone && sizing == SegmentedWidth::PhoneStretch) {
        ui.available_width()
    } else {
        desired_width.min(ui.available_width())
    };
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let share = rect.width() / options.len().max(1) as f32;
    let equal = fill && natural_widths.iter().all(|natural| *natural <= share);
    let scale = if desired_width <= 0.0 {
        1.0
    } else if fill {
        rect.width() / desired_width
    } else {
        (rect.width() / desired_width).min(1.0)
    };
    let mut changed = false;
    ui.painter().rect(
        rect,
        t.radius,
        t.color.bg_inset,
        Stroke::new(1.0, t.color.border),
        egui::StrokeKind::Inside,
    );
    // Cell edges fall on whole pixels, so every divider is the same crisp
    // line whichever option is chosen.
    let pixels = ui.painter().pixels_per_point();
    let snap = |x: f32| (x * pixels).round() / pixels;
    let chosen = *selected;
    let mut cell_left = rect.left();
    for (index, label) in options.iter().enumerate() {
        let cell_width = if equal {
            share
        } else {
            natural_widths[index] * scale
        };
        let cell = Rect::from_min_max(
            egui::pos2(cell_left, rect.top()),
            egui::pos2(
                if index + 1 == options.len() && (fill || rect.width() <= desired_width) {
                    rect.right()
                } else {
                    snap(cell_left + cell_width)
                },
                rect.bottom(),
            ),
        );
        cell_left = cell.right();
        let open = enabled.get(index).copied().unwrap_or(true);
        let response = ui.interact(
            cell,
            ui.make_persistent_id((id_salt, index)),
            if open { Sense::click() } else { Sense::hover() },
        );
        response.widget_info(|| {
            WidgetInfo::selected(WidgetType::RadioButton, open, *selected == index, *label)
        });
        let active = *selected == index;
        let fill = if active {
            t.color.bg_active
        } else if open && response.hovered() {
            t.color.bg_hover
        } else {
            egui::Color32::TRANSPARENT
        };
        let first = index == 0;
        let last = index + 1 == options.len();
        if fill != egui::Color32::TRANSPARENT {
            // The fill keeps clear of the group's border and reaches the
            // dividers; the end cells round their outer corners with the
            // group, so a chosen end option keeps the group's shape.
            let round = (t.radius - 1.0).clamp(0.0, f32::from(u8::MAX)) as u8;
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
            ui.painter().rect_filled(filled, corners, fill);
        }
        // A divider parts two unchosen options. Beside the chosen one its
        // fill is the edge, so a divider there read as a gap on one side of
        // the choice and not the other.
        // A choice past the options is none chosen, as a caller with nothing
        // to select passes it; its successor is no option either.
        if index > 0 && chosen != index && chosen.checked_add(1) != Some(index) {
            ui.painter().vline(
                ui.painter().round_to_pixel_center(cell.left()),
                egui::Rangef::new(cell.top() + 1.0, cell.bottom() - 1.0),
                Stroke::new(1.0, t.color.border),
            );
        }
        ui.painter().text(
            cell.center(),
            egui::Align2::CENTER_CENTER,
            *label,
            theme::sans(tokens::FS_0, FontWeight::Regular),
            if active {
                t.color.text
            } else if open {
                t.color.text_dim
            } else {
                t.color.text_faint
            },
        );
        theme::paint_focus_ring(ui, &response, cell);
        let keyboard_previous =
            response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::ArrowLeft));
        let keyboard_next =
            response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::ArrowRight));
        let open_at = |at: usize| enabled.get(at).copied().unwrap_or(true);
        let next = if keyboard_previous {
            (0..index).rev().find(|at| open_at(*at))
        } else if keyboard_next {
            (index + 1..options.len()).find(|at| open_at(*at))
        } else {
            None
        };
        if let Some(next) = next {
            *selected = next;
            let next_id = ui.make_persistent_id((id_salt, next));
            ui.memory_mut(|memory| memory.request_focus(next_id));
            changed = true;
        } else if open && response.clicked() && !active {
            *selected = index;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::{SegmentedWidth, segmented};
    use crate::raster::HeadlessContext as _;

    /// A group with no option chosen is drawn, not refused: the run chip
    /// passes `usize::MAX` for a plan with no analysis, and the divider rule
    /// beside the choice overflowed on it and took the app down.
    #[test]
    fn a_group_with_no_option_chosen_draws_with_none_chosen() {
        let ctx = egui::Context::default();
        let mut selected = usize::MAX;
        let mut changed = true;
        let _ = ctx.run_headless(egui::RawInput::default(), |ui| {
            changed = segmented(
                ui,
                "segmented.none-chosen",
                &["Operating point", "Transient", "AC"],
                &mut selected,
                SegmentedWidth::Equal,
            );
        });
        assert!(!changed, "drawing alone chooses nothing");
        assert_eq!(selected, usize::MAX, "and leaves none chosen");
    }

    /// A fitted group stands as wide as its options in equal segments, the
    /// widest option's each, however wide the column it stands in.
    #[test]
    fn a_fitted_group_is_its_options_wide_in_equal_segments() {
        let ctx = egui::Context::default();
        let options = ["Random", "Latin hypercube", "Low discrepancy"];
        let mut drawn = (0.0, 0.0, 0.0);
        let _ = ctx.run_headless(egui::RawInput::default(), |ui| {
            let column = ui.available_width();
            let widest = super::natural_widths(ui, &options)
                .into_iter()
                .fold(0.0, f32::max);
            let before = ui.cursor().left();
            let mut selected = 0;
            let _ = segmented(
                ui,
                "segmented.fitted",
                &options,
                &mut selected,
                SegmentedWidth::Fitted,
            );
            drawn = (ui.min_rect().right() - before, widest, column);
        });
        let (width, widest, column) = drawn;
        assert!(
            column > 3.0 * widest + 100.0,
            "the column has room to spare"
        );
        assert!(
            (width - 3.0 * widest).abs() < 1.0,
            "{width} wide for three options of {widest}"
        );
    }
}
