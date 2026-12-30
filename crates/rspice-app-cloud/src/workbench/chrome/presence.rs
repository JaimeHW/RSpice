//! The live session in the title bar: who else is there, whether it is live,
//! and how many people wait for an answer.

use egui::{Align2, Response, Sense, Stroke, Ui, WidgetInfo, WidgetType, pos2, vec2};

use crate::services::live_sessions::{Phase, Side};
use crate::ui::people::{Standing, paint_initials, paint_more};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::live_session::{Live, Member};

const HEIGHT: f32 = 28.0;
const TOUCH_HEIGHT: f32 = 44.0;
const SIDE: f32 = 22.0;
/// From one person's initials to the next: they overlap by a point.
const PITCH: f32 = SIDE - 1.0;
/// The initials that show at most. The others are a number.
const SHOWN: usize = 3;
const DOT: f32 = 7.0;
const BADGE: f32 = 17.0;

/// How the session stands, as its button says it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Link {
    Connecting,
    Waiting,
    HostAway,
    Live,
}

impl Link {
    fn of(live: &Live) -> Option<Self> {
        let state = live.session()?.state();
        Some(match (&state.phase, &state.side) {
            (Phase::Over(_), _) => return None,
            (Phase::Opening, _) => Self::Connecting,
            (Phase::WaitsForHost, _) => Self::Waiting,
            (Phase::Open, Some(side)) if side.connected() => match side {
                Side::Guest(guest) if !guest.host_connected() => Self::HostAway,
                _ => Self::Live,
            },
            (Phase::Open, _) => Self::Connecting,
        })
    }

    const fn says(self) -> &'static str {
        match self {
            Self::Connecting => "CONNECTING",
            Self::Waiting => "WAITING",
            Self::HostAway => "HOST AWAY",
            Self::Live => "LIVE",
        }
    }
}

/// How somebody's initials stand while the session is `live` or not.
pub(super) fn standing(member: &Member, live: bool) -> Standing {
    match (member.host, live) {
        (true, true) => Standing::Host(member.color),
        (true, false) => Standing::HostAway,
        (false, true) => Standing::Guest(member.color),
        (false, false) => Standing::Away,
    }
}

/// How many people and requests wait for this person's answer.
fn waiting(live: &Live) -> usize {
    let asks = live
        .session()
        .map_or(0, |session| match &session.state().side {
            Some(Side::Host(host)) => host.run_asks().len(),
            _ => 0,
        });
    let hosting = live.hosted().is_some();
    let joins = live.people().iter().filter(|person| person.waits).count();
    asks + if hosting { joins } else { 0 }
}

/// Draw the session's button while there is a session. It stands pressed while
/// the panel under it is `open`.
pub(super) fn session_button(
    ui: &mut Ui,
    live: &Live,
    open: bool,
    large_target: bool,
) -> Option<Response> {
    let link = Link::of(live)?;
    let is_live = matches!(link, Link::Live | Link::HostAway);
    let t = Tokens::get(ui.ctx());
    let c = &t.color;
    // Where the connection is gone, those who were there.
    let there =
        |person: &&Member| !person.waits && (person.here || !is_live && person.at.is_some());
    let mut people: Vec<_> = (live.people().iter())
        .filter(|person| !person.me)
        .filter(there)
        .collect();
    if link == Link::Waiting {
        people = live.people().iter().filter(|person| person.host).collect();
    } else if people.is_empty() {
        people = live.people().iter().filter(|person| person.me).collect();
    }
    let waiting = waiting(live);

    let ink = match link {
        Link::Live => c.ok,
        Link::HostAway => c.accent,
        Link::Connecting | Link::Waiting => c.text_dim,
    };
    let words = ui
        .painter()
        .layout_job(spaced(link.says(), 11.0, 0.77, ink));
    let badge = (waiting > 0).then(|| {
        let font = theme::sans(tokens::FS_0, FontWeight::SemiBold);
        ui.painter()
            .layout_no_wrap(waiting.to_string(), font, c.accent_ink)
    });
    let badge_width = |galley: &egui::Galley| (galley.size().x + 8.0).max(BADGE);
    let rest = DOT
        + 6.0
        + words.size().x
        + 11.0
        + badge.as_ref().map_or(0.0, |badge| 3.0 + badge_width(badge));
    let stack = |shown: usize| match shown + usize::from(people.len() > shown) {
        0 => 11.0,
        circles => 4.0 + SIDE + PITCH * (circles - 1) as f32 + 8.0,
    };
    // A narrow bar shows fewer people, and in the end none.
    let shown = (1..=people.len().min(SHOWN))
        .rev()
        .find(|shown| stack(*shown) + rest <= ui.available_width())
        .unwrap_or(0);
    let left = if shown == 0 { 11.0 } else { stack(shown) };
    let height = if large_target { TOUCH_HEIGHT } else { HEIGHT };
    let (area, response) = ui.allocate_exact_size(vec2(left + rest, height), Sense::click());
    let label = match waiting {
        0 => format!("Live session: {}", link.says().to_lowercase()),
        1 => "Live session: 1 request waits for you".to_owned(),
        _ => format!("Live session: {waiting} requests wait for you"),
    };
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &label));
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_expanded(open));

    let rect = egui::Rect::from_center_size(area.center(), vec2(area.width(), HEIGHT));
    let ground = if open {
        c.bg_active
    } else if response.hovered() {
        c.bg_hover
    } else {
        c.bg_elevated
    };
    ui.painter().rect_filled(rect, HEIGHT * 0.5, ground);
    let mut center = pos2(rect.left() + 4.0 + SIDE * 0.5, rect.center().y);
    if shown > 0 {
        for person in &people[..shown] {
            ui.painter().circle_filled(center, SIDE * 0.5 + 2.0, ground);
            paint_initials(
                ui,
                center,
                SIDE,
                &person.initials,
                standing(person, is_live),
            );
            center.x += PITCH;
        }
        if people.len() > shown {
            ui.painter().circle_filled(center, SIDE * 0.5 + 2.0, ground);
            paint_more(ui, center, SIDE, people.len() - shown);
        }
    }
    let dot = pos2(rect.left() + left + DOT * 0.5, rect.center().y);
    if is_live {
        ui.painter().circle_filled(dot, DOT * 0.5, ink);
    } else {
        ui.painter()
            .circle_stroke(dot, (DOT - 1.5) * 0.5, Stroke::new(1.5, ink));
    }
    let text = pos2(
        dot.x + DOT * 0.5 + 6.0,
        rect.center().y - words.size().y * 0.5,
    );
    let words_end = text.x + words.size().x;
    ui.painter().galley(text, words, ink);
    if let Some(badge) = badge {
        let size = vec2(badge_width(&badge), BADGE);
        let at =
            egui::Rect::from_min_size(pos2(words_end + 8.0, rect.center().y - BADGE * 0.5), size);
        ui.painter().rect_filled(at, BADGE * 0.5, c.accent);
        let text = Align2::CENTER_CENTER.anchor_size(at.center(), badge.size());
        ui.painter().galley(text.min, badge, c.accent_ink);
    }
    theme::paint_focus_ring_outset(ui, &response, rect);
    Some(response.on_hover_cursor(egui::CursorIcon::PointingHand))
}

/// Capitals with air between them.
pub(super) fn spaced(
    words: &str,
    size: f32,
    air: f32,
    ink: egui::Color32,
) -> egui::text::LayoutJob {
    egui::text::LayoutJob::single_section(
        words.to_owned(),
        egui::TextFormat {
            font_id: theme::sans(size, FontWeight::SemiBold),
            extra_letter_spacing: air,
            color: ink,
            ..Default::default()
        },
    )
}
