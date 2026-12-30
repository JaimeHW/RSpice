//! What shows that this window follows somebody in the live session: a frame
//! around the window, their pointer in it, who that is, and how to stop.

use egui::{
    Align2, Area, Color32, Context, Event, Id, Key, LayerId, Order, Pos2, Rect, Sense, Stroke,
    StrokeKind, Ui, WidgetInfo, WidgetType, pos2, vec2,
};

use crate::ui::arranged::{self, Spot};
use crate::ui::panels::elide_text;
use crate::ui::people::{Pointers, paint_pointer, paint_press};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::Tokens;
use crate::workbench::live_session::Live;

const FRAME: f32 = 2.0;
/// The height of the tag where there is no status bar.
const HEIGHT: f32 = 27.0;
const INSET: f32 = 10.0;
const GAP: f32 = 9.0;
/// Around the button of the tag.
const AROUND: f32 = 4.0;

/// Draw the frame around the window and the other person's pointer in it, and
/// end the following when the reader goes on by themselves. A window without a
/// status bar has the tag in the same corner, `above` its lower edge.
pub(in crate::workbench) fn show(ctx: &Context, live: &mut Live, above: Option<f32>) {
    let Some((member, _)) = live.followed() else {
        return;
    };
    let window = ctx.content_rect();
    // Over what the window shows, and under everything that opens over it.
    ctx.layer_painter(LayerId::background()).rect_stroke(
        window,
        0.0,
        Stroke::new(FRAME, member.color.fill()),
        StrokeKind::Inside,
    );
    pointer(ctx, live);
    if let Some(above) = above {
        Area::new(Id::new("live-session.following"))
            .order(Order::Middle)
            .fixed_pos(window.left_bottom() - vec2(0.0, above + HEIGHT))
            .show(ctx, |ui| show_in_bar(ui, live, HEIGHT));
    }
    if goes_on(ctx) {
        live.stop_following();
        ctx.request_repaint();
    }
}

/// Draw whom this window follows at the start of a bar of this `height`, with
/// the button that ends it.
pub(in crate::workbench) fn show_in_bar(ui: &mut Ui, live: &mut Live, height: f32) {
    let Some((tag, stop)) = tag(ui, live, height) else {
        return;
    };
    own(ui.ctx(), Own::Tag, tag);
    if stop {
        live.stop_following();
        ui.ctx().request_repaint();
    }
}

/// What the reader can use without going on by themselves.
#[derive(Clone, Copy, Debug, Hash)]
pub(super) enum Own {
    /// The button of the session in the title bar.
    Session,
    Tag,
}

impl Own {
    fn id(self) -> Id {
        Id::new("live-session.own").with(self)
    }
}

/// `what` was drawn in `area`.
pub(super) fn own(ctx: &Context, what: Own, area: Rect) {
    ctx.data_mut(|data| data.insert_temp(what.id(), area));
}

/// The tag that says whom this window follows, and whether its button was
/// pressed.
fn tag(ui: &mut Ui, live: &Live, height: f32) -> Option<(Rect, bool)> {
    let (member, waits) = live.followed()?;
    let (fill, ink) = (member.color.fill(), member.color.ink());
    let mut says = vec![format!("Following {}", member.name), member.name.clone()];
    if waits {
        says.insert(0, format!("{} \u{b7} not here yet", says[0]));
    }
    // The other half of the bar is for what it says itself.
    let room = ui.ctx().content_rect().width() * 0.5;
    let strong = theme::sans(12.0, FontWeight::SemiBold);
    let small = theme::sans(11.0, FontWeight::SemiBold);
    let stop = (ui.painter()).layout_no_wrap("Stop".to_owned(), small, fill);
    let button = vec2(stop.size().x + 2.0 * 7.0, height - 2.0 * AROUND);
    let around = INSET + GAP + button.x + AROUND;
    let measure = |says: &String| {
        let words = (ui.painter()).layout_no_wrap(says.clone(), strong.clone(), ink);
        words.size().x + around
    };
    // A narrow bar says the name alone, and in the end only a part of it.
    let shown = (says.iter().find(|says| measure(says) <= room)).map_or_else(
        || elide_text(ui, &member.name, &strong, (room - around).max(0.0)),
        String::clone,
    );
    let words = ui.painter().layout_no_wrap(shown, strong, ink);
    let size = vec2(words.size().x + around, height);
    let (rect, tag) = ui.allocate_exact_size(size, Sense::hover());
    tag.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, &says[0]));
    ui.painter().rect_filled(rect, 0.0, fill);
    let text = pos2(rect.left() + INSET, rect.center().y - words.size().y * 0.5);
    ui.painter().galley(text, words, ink);
    let corner = rect.right_top() + vec2(-AROUND - button.x, AROUND);
    let area = Rect::from_min_size(corner, button);
    // It takes a press up to the edges of the tag.
    let reach = Rect::from_min_max(pos2(area.left() - AROUND, rect.top()), rect.max);
    let response = ui.interact(reach, ui.id().with("stop-following"), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, "Stop following"));
    let ground = if response.hovered() {
        ink.gamma_multiply(0.85)
    } else {
        ink
    };
    ui.painter().rect_filled(area, 3.0, ground);
    let at = Align2::CENTER_CENTER.anchor_size(area.center(), stop.size());
    ui.painter().galley(at.min, stop, Color32::PLACEHOLDER);
    theme::paint_focus_ring(ui, &response, area);
    let stop = response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked();
    Some((rect, stop))
}

/// Paint the pointer of the followed person where this window has what they
/// point at. On a sheet it stands among the pointers of all.
fn pointer(ctx: &Context, live: &Live) {
    let Some((color, window, pointer)) = live.their_pointer() else {
        return;
    };
    let id = Id::new("live-session.pointer");
    let now = ctx.input(|input| input.time);
    let there = pointer.and_then(|at| {
        let spot: Spot = serde_json::from_str(&at.document).ok()?;
        let place = arranged::place(ctx, &spot, vec2(at.x, at.y))?;
        Some((window, place.to_vec2(), at.presses))
    });
    let mut pointers = ctx
        .data(|data| data.get_temp::<Pointers>(id))
        .unwrap_or_default();
    pointers.point(there, now);
    let shown = pointers.show(ctx, (window, true), now);
    ctx.data_mut(|data| data.insert_temp(id, pointers));
    let Some(shown) = shown else {
        return;
    };
    let palette = Tokens::get(ctx).color;
    let (fill, _) = color.on_canvas(&palette);
    let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, id));
    if let Some((at, part)) = shown.ring {
        paint_press(&painter, at.to_pos2(), part, fill);
    }
    let tip = shown.at.to_pos2();
    paint_pointer(&painter, tip, fill, palette.canvas_bg);
}

/// Look at what the reader types before the window takes any of it.
pub(in crate::workbench) fn begin(ctx: &Context, live: &Live) {
    let types = |event: &Event| match event {
        Event::Text(_) | Event::Paste(_) => true,
        Event::Key {
            key,
            pressed,
            modifiers,
            ..
        } => {
            // Escape may only close what is open, and the reader may look on
            // in full screen.
            let is_full_screen =
                *key == Key::F11 || *key == Key::F && modifiers.ctrl && modifiers.alt;
            *pressed && *key != Key::Escape && !is_full_screen
        }
        _ => false,
    };
    let types = live.follows() && ctx.input(|input| input.events.iter().any(types));
    ctx.data_mut(|data| data.insert_temp(typed(), types));
}

fn typed() -> Id {
    Id::new("live-session.typed")
}

/// Whether the reader scrolls, zooms, presses or types anywhere but in the
/// controls of the session and in what stands over the window.
fn goes_on(ctx: &Context) -> bool {
    let moves = |event: &Event| {
        matches!(
            event,
            Event::MouseWheel { .. } | Event::Zoom(_) | Event::PointerButton { pressed: true, .. }
        )
    };
    let (at, moves, escapes) = ctx.input(|input| {
        (
            input.pointer.latest_pos(),
            input.events.iter().any(moves),
            input.key_pressed(Key::Escape),
        )
    });
    let types = escapes || ctx.data(|data| data.get_temp(typed())).unwrap_or(false);
    if !moves && !types {
        return false;
    }
    let is_own = |at: Pos2| {
        [Own::Session, Own::Tag].into_iter().any(|what| {
            ctx.data(|data| data.get_temp::<Rect>(what.id()))
                .is_some_and(|area| area.contains(at))
        })
    };
    let is_window =
        |layer: Option<LayerId>| layer.is_none_or(|layer| layer.order == Order::Background);
    let on_window = at.is_some_and(|at| !is_own(at) && is_window(ctx.layer_id_at(at)));
    let writes_in = ctx
        .memory(|memory| memory.focused())
        .and_then(|focused| ctx.read_response(focused));
    let in_window = writes_in
        .is_none_or(|field| !is_own(field.rect.center()) && is_window(Some(field.layer_id)));
    moves && on_window || types && in_window
}
