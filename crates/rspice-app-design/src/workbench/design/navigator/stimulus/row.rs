//! A type's heading in the library browser.
//!
//! Painted rather than assembled from labels: the twist, the type's mark, its
//! name and its count sit inside one click target, and a label laid over
//! a click rect eats the press that was meant for the heading. The stimuli
//! under it are the kit's list rows.

use egui::{Rect, Sense, Ui, Vec2, vec2};

use crate::properties::source_preview;
use crate::state::stimulus_library::definition::StimulusFamily;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};

/// A type's heading.
const GROUP_HEIGHT: f32 = 24.0;
/// Where a heading's mark starts.
const INDENT: f32 = 20.0;
/// The inset every heading keeps at its right edge.
const RIGHT_INSET: f32 = 8.0;
/// The twist arrow's half-size, and where its column ends.
const TWIST: f32 = 3.2;
/// The type's mark on a heading.
const MARK: f32 = 14.0;

/// One type's heading: its mark, its name with its keyword, and how many
/// stimuli it holds. A click folds or unfolds it; a right-click offers a new stimulus
/// of the type.
pub(super) fn group_row(
    ui: &mut Ui,
    family: StimulusFamily,
    definitions: usize,
    expanded: bool,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), GROUP_HEIGHT), Sense::click());
    let announcement = format!("{} \u{b7} {definitions}", family.plain_name());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::CollapsingHeader, true, &announcement)
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_expanded(expanded);
    });
    if response.hovered() {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
    }

    let painter = ui.painter();
    let centre = egui::pos2(rect.left() + 11.0, rect.center().y);
    let points = if expanded {
        vec![
            centre + vec2(-TWIST, -TWIST * 0.5),
            centre + vec2(TWIST, -TWIST * 0.5),
            centre + vec2(0.0, TWIST * 0.9),
        ]
    } else {
        vec![
            centre + vec2(-TWIST * 0.5, -TWIST),
            centre + vec2(TWIST * 0.9, 0.0),
            centre + vec2(-TWIST * 0.5, TWIST),
        ]
    };
    painter.add(egui::Shape::convex_polygon(
        points,
        t.color.text_faint,
        egui::Stroke::NONE,
    ));

    let mark = Rect::from_min_size(
        egui::pos2(rect.left() + INDENT, rect.center().y - MARK * 0.5),
        Vec2::splat(MARK),
    );
    source_preview::paint_family_mark(painter, mark, family, t.color.text_dim);
    // The type menu's words: the plain name, and the keyword the netlist
    // line spells it with beside it, fainter, where the two differ.
    let name = painter.text(
        egui::pos2(mark.right() + 7.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        family.plain_name(),
        theme::sans(tokens::FS_0, FontWeight::Medium),
        t.color.text_dim,
    );
    if let Some(keyword) = family.keyword() {
        painter.text(
            egui::pos2(name.right() + 6.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            keyword,
            theme::mono(tokens::FS_MICRO, FontWeight::Regular),
            t.color.text_faint,
        );
    }
    painter.text(
        egui::pos2(rect.right() - RIGHT_INSET, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        definitions.to_string(),
        theme::mono(tokens::FS_MICRO, FontWeight::Regular),
        t.color.text_faint,
    );
    theme::paint_focus_ring(ui, &response, rect);
    response
}
