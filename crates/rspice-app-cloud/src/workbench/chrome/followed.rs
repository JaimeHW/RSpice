//! The frame around the page while this window follows somebody in the live
//! session, who that is, and how to stop.

use egui::{
    Align2, Area, Color32, Context, CornerRadius, Event, Id, LayerId, Order, Rect, Sense, Stroke,
    StrokeKind, WidgetInfo, WidgetType, pos2, vec2,
};

use crate::ui::panels::elide_text;
use crate::ui::theme::{self, FontWeight};
use crate::workbench::chrome::live_panel;
use crate::workbench::live_session::Live;

const FRAME: f32 = 2.0;
const HEIGHT: f32 = 27.0;
const TOUCH_HEIGHT: f32 = 36.0;
const INSET: f32 = 10.0;
const GAP: f32 = 10.0;
/// What the words leave clear of the page's edges and of what stands beside
/// them.
const CLEAR: f32 = 8.0;

/// The page in front, as following somebody is drawn over it.
pub struct FollowedPage {
    pub area: Rect,
    /// What stands in the corner of the page, which the words stay clear of.
    pub corner: Option<Rect>,
    /// It is a drawing, which says itself when it is moved, and which has
    /// nothing at its top that the words would cover.
    pub is_drawing: bool,
    pub large_target: bool,
}

/// Draw the frame around `page`, and end the following when the reader goes on
/// there by themselves. `editor` is the text on the page.
pub(in crate::workbench) fn show(
    ctx: &Context,
    live: &mut Live,
    page: &FollowedPage,
    editor: Option<Id>,
) {
    let Some((member, waits)) = live.followed() else {
        return;
    };
    let (fill, ink) = (member.color.fill(), member.color.ink());
    let mut says = format!("Following {}", member.name);
    if waits {
        says.push_str(" \u{b7} not here yet");
    }
    // Over the page, and under everything that opens over it.
    ctx.layer_painter(LayerId::background()).rect_stroke(
        page.area,
        0.0,
        Stroke::new(FRAME, fill),
        StrokeKind::Inside,
    );
    let height = if page.large_target {
        TOUCH_HEIGHT
    } else {
        HEIGHT
    };
    let id = Id::new("live-session.following");
    let width = ctx
        .memory(|memory| memory.area_rect(id))
        .map_or(0.0, |shown| shown.width());
    // Elsewhere the names and controls of the page are at its top, and what is
    // above it has room in the middle.
    let window = ctx.content_rect();
    let is_above = !page.is_drawing && page.area.top() - height >= window.top();
    let top = page.area.top() - if is_above { height } else { 0.0 };
    let left = page
        .corner
        .map_or(page.area.left(), |corner| corner.right())
        + CLEAR;
    let mut right = page.area.right() - CLEAR;
    // They make room for the panel where there is some.
    if let Some(panel) = live_panel::place(ctx)
        && panel.bottom() > top
        && panel.left() - CLEAR - width >= left
    {
        right = right.min(panel.left() - CLEAR);
    }
    let middle = page.area.center().x - width * 0.5;
    let stop = Area::new(id)
        .order(Order::Middle)
        .fixed_pos(pos2(middle.max(left).min(right - width), top))
        .constrain_to(window)
        .show(ctx, |ui| {
            let strong = theme::sans(12.5, FontWeight::SemiBold);
            let small = theme::sans(11.5, FontWeight::SemiBold);
            let stop = (ui.painter()).layout_no_wrap("Stop".to_owned(), small, fill);
            let button = vec2(stop.size().x + 2.0 * 8.0, height - 8.0);
            let room = right - left - INSET - GAP - button.x - 4.0;
            let shown = elide_text(ui, &says, &strong, room);
            let words = ui.painter().layout_no_wrap(shown, strong, ink);
            let width = INSET + words.size().x + GAP + button.x + 4.0;
            let (rect, tag) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            tag.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, &says));
            // Rounded where it does not hang on the frame.
            let (upper, lower) = if is_above { (5, 0) } else { (0, 5) };
            let radius = CornerRadius {
                nw: upper,
                ne: upper,
                sw: lower,
                se: lower,
            };
            ui.painter().rect_filled(rect, radius, fill);
            let text = pos2(rect.left() + INSET, rect.center().y - words.size().y * 0.5);
            ui.painter().galley(text, words, ink);
            let area = Rect::from_min_size(
                pos2(
                    rect.right() - 4.0 - button.x,
                    rect.center().y - button.y * 0.5,
                ),
                button,
            );
            let response = ui.interact(area, ui.id().with("stop"), Sense::click());
            response
                .widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, "Stop following"));
            let ground = if response.hovered() {
                ink.gamma_multiply(0.85)
            } else {
                ink
            };
            ui.painter().rect_filled(area, 3.0, ground);
            let at = Align2::CENTER_CENTER.anchor_size(area.center(), stop.size());
            ui.painter().galley(at.min, stop, Color32::PLACEHOLDER);
            theme::paint_focus_ring_outset(ui, &response, area);
            response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
        })
        .inner;
    if stop || !page.is_drawing && goes_on(ctx, page.area, editor) {
        live.stop_following();
        ctx.request_repaint();
    }
}

/// Whether the reader scrolls, zooms, presses or types on `page`.
fn goes_on(ctx: &Context, page: Rect, editor: Option<Id>) -> bool {
    let moves = |event: &Event| {
        matches!(
            event,
            Event::MouseWheel { .. } | Event::Zoom(_) | Event::PointerButton { pressed: true, .. }
        )
    };
    let types = |event: &Event| {
        matches!(
            event,
            Event::Text(_) | Event::Paste(_) | Event::Key { pressed: true, .. }
        )
    };
    let (at, moves, types) = ctx.input(|input| {
        (
            input.pointer.latest_pos(),
            input.events.iter().any(moves),
            input.events.iter().any(types),
        )
    });
    let on_page = at.is_some_and(|at| {
        page.contains(at)
            && ctx
                .layer_id_at(at)
                .is_none_or(|layer| layer.order == Order::Background)
    });
    let writes = editor.is_some_and(|id| ctx.memory(|memory| memory.has_focus(id)));
    on_page && moves || writes && types
}
