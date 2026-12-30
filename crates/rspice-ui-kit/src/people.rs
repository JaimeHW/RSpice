//! The people in a live session: a colour for each, their round initials, and
//! the tag with their name.

use egui::{
    Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, Ui, Vec2, pos2, vec2,
};

use crate::palette::Palette;
use crate::theme::{self, FontWeight, mix};
use crate::tokens::{self, Tokens};

mod pointers;

pub use pointers::{Pointers, paint_pointer, paint_press};

/// The ink on a person's colour.
const INK: Color32 = Color32::from_rgb(0x10, 0x16, 0x1a);

/// Each stands apart from the others, from the wires and the selection of a
/// sheet and from an error.
const COLORS: [Color32; PersonColor::COUNT] = [
    Color32::from_rgb(0x3f, 0xd0, 0xd4),
    Color32::from_rgb(0x74, 0xb4, 0xe8),
    Color32::from_rgb(0xd9, 0x87, 0xb6),
    Color32::from_rgb(0x58, 0xcf, 0x8b),
    Color32::from_rgb(0x84, 0x87, 0xf5),
    Color32::from_rgb(0xb0, 0xd9, 0x57),
    Color32::from_rgb(0xcb, 0xa4, 0xf7),
    Color32::from_rgb(0xf9, 0xbd, 0xa0),
];

/// The colour of a person, wherever something of theirs is drawn.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct PersonColor(usize);

impl PersonColor {
    pub const COUNT: usize = 8;

    /// The colour of the person who came at `place`, counted from 0.
    #[must_use]
    pub const fn of_place(place: usize) -> Self {
        Self(place % Self::COUNT)
    }

    /// The colour after this one, and the first one after the last.
    #[must_use]
    pub const fn next(self) -> Self {
        Self::of_place(self.0 + 1)
    }

    /// The colour as a fill, with [`Self::ink`] on it.
    #[must_use]
    pub const fn fill(self) -> Color32 {
        COLORS[self.0]
    }

    #[must_use]
    pub const fn ink(self) -> Color32 {
        INK
    }

    /// The colour as a line on a drawing, and the ink on it: a light drawing
    /// takes it darker.
    #[must_use]
    pub fn on_canvas(self, palette: &Palette) -> (Color32, Color32) {
        let ground = palette.canvas_bg;
        let light = u32::from(ground.r()) + u32::from(ground.g()) + u32::from(ground.b()) > 384;
        if light {
            (mix(self.fill(), Color32::BLACK, 0.45), Color32::WHITE)
        } else {
            (self.fill(), INK)
        }
    }
}

/// The first letters of a person's first and last name.
#[must_use]
pub fn initials(name: &str) -> String {
    let mut words = name
        .split_whitespace()
        .filter_map(|word| word.chars().next());
    let first = words.next();
    let last = words.next_back();
    (first.into_iter().chain(last))
        .flat_map(char::to_uppercase)
        .collect()
}

/// How a person's initials stand.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Standing {
    Guest(PersonColor),
    /// The host has the amber ring.
    Host,
    /// Somebody who waits for an answer.
    Waits,
    /// A guest who is not connected.
    Away,
    HostAway,
}

/// Paint somebody's round initials around `center`.
pub fn paint_initials(ui: &Ui, center: Pos2, side: f32, initials: &str, standing: Standing) {
    let c = Tokens::get(ui.ctx()).color;
    let painter = ui.painter();
    let radius = side * 0.5;
    let away = mix(c.bg_active, c.text_faint, 0.1);
    let ring = |color| Stroke::new(1.5, mix(color, Color32::BLACK, 0.24));
    let (fill, edge, ink) = match standing {
        Standing::Guest(color) => (color.fill(), Stroke::NONE, color.ink()),
        Standing::Host => (mix(c.bg_inset, c.accent, 0.14), ring(c.accent), c.accent),
        Standing::Waits => (Color32::TRANSPARENT, Stroke::NONE, c.accent),
        Standing::Away => (away, Stroke::NONE, c.text_dim),
        Standing::HostAway => (away, ring(c.accent), c.text_dim),
    };
    painter.circle(center, radius - edge.width * 0.5, fill, edge);
    if standing == Standing::Waits {
        dashed_circle(painter, center, radius - 0.75, Stroke::new(1.5, c.accent));
    }
    painter.text(
        center,
        Align2::CENTER_CENTER,
        initials,
        theme::sans(
            (side * 0.4).round_ties_even().max(9.0),
            FontWeight::SemiBold,
        ),
        ink,
    );
}

/// Paint `+N`, the people whose initials find no room.
pub fn paint_more(ui: &Ui, center: Pos2, side: f32, more: usize) {
    let c = Tokens::get(ui.ctx()).color;
    let painter = ui.painter();
    painter.circle_filled(center, side * 0.5, mix(c.bg_active, c.text_dim, 0.2));
    painter.text(
        center,
        Align2::CENTER_CENTER,
        format!("+{more}"),
        theme::sans(9.0, FontWeight::SemiBold),
        c.text,
    );
}

fn dashed_circle(painter: &Painter, center: Pos2, radius: f32, stroke: Stroke) {
    const DASHES: usize = 14;
    let turn = std::f32::consts::TAU / DASHES as f32;
    for dash in 0..DASHES {
        let points = (0..=4)
            .map(|step| {
                let angle = turn * (dash as f32 + step as f32 / 4.0 * 0.62);
                center + radius * Vec2::angled(angle)
            })
            .collect();
        painter.add(egui::Shape::line(points, stroke));
    }
}

/// The height of the tag with a person's name.
pub const TAG_HEIGHT: f32 = 17.0;
const TAG_INSET: f32 = 7.0;

/// The letters on a tag.
#[must_use]
pub fn tag_font() -> FontId {
    theme::sans(tokens::FS_0, FontWeight::SemiBold)
}

/// How much room the tag that says `words` takes.
#[must_use]
pub fn tag_size(painter: &Painter, words: &str) -> Vec2 {
    let text = painter.layout_no_wrap(words.to_owned(), tag_font(), INK);
    vec2(text.size().x.ceil() + 2.0 * TAG_INSET, TAG_HEIGHT)
}

/// Paint the tag that says `words` with its top left corner at `at`.
pub fn paint_tag(painter: &Painter, at: Pos2, words: &str, (fill, ink): (Color32, Color32)) {
    let rect = Rect::from_min_size(at, tag_size(painter, words));
    painter.rect_filled(rect, CornerRadius::same(2), fill);
    painter.text(
        pos2(rect.left() + TAG_INSET, rect.center().y),
        Align2::LEFT_CENTER,
        words,
        tag_font(),
        ink,
    );
}
