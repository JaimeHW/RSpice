//! Where a part's name and value stand when nobody placed them: beside its
//! body, clear of its leads, of a wire running straight on from each pin, of
//! what it letters, and of each other, with a letter's width between two
//! texts on one line.
//!
//! They leave every pin a side for a net name. The letters of a pin take one
//! side of its wire, and a name or value on the other would leave a net name
//! no place clear of both. Where the usual places do that, one text moves to
//! the nearest place that does not, and both only where one is not enough.
//!
//! A place is judged for a text of any length, so renaming a part or
//! changing its value never moves either text: a text is centred only where
//! nothing leaves the body on its side, and otherwise starts past the last
//! lead there and grows away from it.

use rspice_design_model::Point;

use super::{
    GLYPH_ADVANCE_EM, INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD, InstanceLabelLayout, LINE_BOX_EM,
    LayoutPoint, LayoutRect, NET_LABEL_FONT_WORLD, NET_LABEL_GLYPH_WIDTH_WORLD, PlacedText,
    TextEdge, net_name_corner,
};
use crate::schematic::component::Component;
use crate::schematic::component_type::ComponentType;
use crate::schematic::drawing_metrics::{OPEN_PIN_SIDE_WORLD, WIRE_WIDTH_WORLD};
use crate::schematic::ink::{
    artwork_letter_boxes, artwork_name_boxes, grown, overlaps, part_ink, wider,
};
use crate::schematic::label_room::SIDES;
use crate::schematic::net_label::NetLabelSide;

/// The air a name or value keeps from the body and from a lead it stands
/// beside.
const MARGIN: f32 = 4.0;
/// The least air it keeps from any lead and the wire that runs on from it.
const LEAD_AIR: f32 = 2.0;
/// The air it keeps over or under the box of a pin's name, whose letters
/// stand clear of their box's edges already.
const LETTER_GAP: f32 = 1.0;
/// How near a side of the body a pin counts as on it.
const ON_SIDE: f32 = 0.5;
/// The line boxes of a name and of a value.
const NAME_LINE: f32 = INSTANCE_NAME_WORLD * LINE_BOX_EM;
const VALUE_LINE: f32 = INSTANCE_VALUE_WORLD * LINE_BOX_EM;
/// How long a net name every pin is left a side for.
const NET_NAME_LETTERS: f32 = 10.0;
/// How long a name and a value centred on the body are taken to be where a
/// net name is to stand beside them. One that grows away from the body can be
/// any length.
const NAME_LETTERS: f32 = 4.0;
const VALUE_LETTERS: f32 = 6.0;

/// A letter's width of `size` type: the air between two texts on one line.
const fn letter(size: f32) -> f32 {
    size * GLYPH_ADVANCE_EM
}

/// The places the layout gives `component`'s name and value: `scale` the
/// size of one world unit in the caller's space, and `origin` where the part
/// stands in it.
pub(super) fn automatic(
    origin: LayoutPoint,
    scale: f32,
    component: &Component,
) -> InstanceLabelLayout {
    let layout = Surroundings::of(component).layout(component);
    let place = |text: PlacedText| PlacedText {
        anchor: LayoutPoint::new(
            origin.x + text.anchor.x * scale,
            origin.y + text.anchor.y * scale,
        ),
        ..text
    };
    InstanceLabelLayout {
        name: place(layout.name),
        value: place(layout.value),
    }
}

/// A side of the turned body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
    Above,
    Below,
}

/// What a part's texts keep off, about its position in world units: the box
/// its turned body and leads stand in, the pins a wire may run straight on
/// from, and what it letters at its pins and in its drawing.
struct Surroundings {
    half_width: f32,
    half_height: f32,
    exits: Vec<(LayoutPoint, Side)>,
    letters: Vec<LayoutRect>,
}

impl Surroundings {
    fn of(component: &Component) -> Self {
        let (width, height) = component.symbol_dimensions();
        let (width, height) = if component.rotation.is_vertical() {
            (height, width)
        } else {
            (width, height)
        };
        let (half_width, half_height) = (width as f32 / 2.0, height as f32 / 2.0);
        let mut exits = Vec::new();
        for (_, at) in component.terminal_positions() {
            let at = at - component.pos;
            let at = LayoutPoint::new(at.x as f32, at.y as f32);
            // A wire leaves a pin at a corner either way.
            for (side, out) in [
                (Side::Left, -at.x - half_width),
                (Side::Right, at.x - half_width),
                (Side::Above, -at.y - half_height),
                (Side::Below, at.y - half_height),
            ] {
                if out >= -ON_SIDE {
                    exits.push((at, side));
                }
            }
        }
        let (x, y) = (component.pos.x as f32, component.pos.y as f32);
        let letters = artwork_name_boxes(component)
            .into_iter()
            .chain(artwork_letter_boxes(component))
            .map(|rect| LayoutRect {
                min: LayoutPoint::new(rect.min.x - x, rect.min.y - y),
                max: LayoutPoint::new(rect.max.x - x, rect.max.y - y),
            })
            .collect();
        Self {
            half_width,
            half_height,
            exits,
            letters,
        }
    }

    /// Where the name and value stand: their usual places while those leave
    /// every pin a side for a net name, else the nearest that do.
    fn layout(&self, component: &Component) -> InstanceLabelLayout {
        let usual = self.usual(component);
        let (name, value) = runs(usual);
        let body = LayoutRect {
            min: LayoutPoint::new(-self.half_width, -self.half_height),
            max: LayoutPoint::new(self.half_width, self.half_height),
        };
        let on_body = |net_name| overlaps(net_name, body);
        let has_room = |at: LayoutPoint| {
            // Nearly every pin has a side nothing at all comes near.
            SIDES.into_iter().any(|side| {
                let net_name = net_name_box(at, side);
                !on_body(net_name)
                    && !overlaps(net_name, name)
                    && !overlaps(net_name, value)
                    && self.clear_of_letters_and_pins(net_name, at)
                    && self.clear_of_wires(net_name, at)
            }) || leaves_room(usual, &[self.net_name_room(at, on_body)], false)
        };
        if self.pins().all(has_room) {
            return usual;
        }
        // A part may draw less than its box holds.
        let drawn = part_ink(component, None);
        let (x, y) = (component.pos.x as f32, component.pos.y as f32);
        let on_the_part = |net_name: LayoutRect| {
            let on_sheet = LayoutRect {
                min: LayoutPoint::new(net_name.min.x + x, net_name.min.y + y),
                max: LayoutPoint::new(net_name.max.x + x, net_name.max.y + y),
            };
            on_body(net_name) && drawn.iter().any(|ink| ink.meets(on_sheet))
        };
        let rooms = (self.pins())
            .map(|at| self.net_name_room(at, on_the_part))
            .collect::<Vec<_>>();
        if leaves_room(usual, &rooms, false) {
            usual
        } else {
            self.with_room(usual, &rooms)
        }
    }

    /// The nearest places to `usual` that leave a net name one of its places
    /// in each of `rooms`, one text moved before both; `usual` where none do.
    fn with_room(&self, usual: InstanceLabelLayout, rooms: &[NetNameRoom]) -> InstanceLabelLayout {
        let names = self.places_near(usual.name, INSTANCE_NAME_WORLD);
        let values = self.places_near(usual.value, INSTANCE_VALUE_WORLD);
        let one_moved = || {
            let value_moved = (values.iter()).map(|&value| InstanceLabelLayout { value, ..usual });
            value_moved.chain((names.iter()).map(|&name| InstanceLabelLayout { name, ..usual }))
        };
        let both_moved = || {
            let stacked = values.iter().filter_map(|value| self.stacked_at(*value));
            stacked.chain(names.iter().flat_map(|&name| {
                (values.iter()).map(move |&value| InstanceLabelLayout { name, value })
            }))
        };
        let with_air = |layout: &InstanceLabelLayout| leaves_room(*layout, rooms, true);
        let without = |layout: &InstanceLabelLayout| leaves_room(*layout, rooms, false);
        one_moved()
            .find(with_air)
            .or_else(|| one_moved().find(without))
            .or_else(|| both_moved().find(with_air))
            .or_else(|| both_moved().find(without))
            .unwrap_or(usual)
    }

    /// What the pin at `at` has for a net name off its part, as `on_the_part`
    /// judges that.
    fn net_name_room(
        &self,
        at: LayoutPoint,
        on_the_part: impl Fn(LayoutRect) -> bool,
    ) -> NetNameRoom {
        let clear = (SIDES.into_iter().map(|side| net_name_box(at, side)))
            .filter(|name| self.clear_of_letters_and_pins(*name, at) && !on_the_part(*name))
            .collect::<Vec<_>>();
        let clear = those_or_all(clear, |name| self.clear_of_wires(*name, at));
        let aired = those_or_all(clear.clone(), |name| {
            !self.near_letters(*name, NET_LABEL_GLYPH_WIDTH_WORLD)
        });
        NetNameRoom { clear, aired }
    }

    /// Where each pin is, once each: a pin at a corner has two exits.
    fn pins(&self) -> impl Iterator<Item = LayoutPoint> + '_ {
        (self.exits.iter().enumerate())
            .filter(|(index, (at, _))| *index == 0 || self.exits[index - 1].0 != *at)
            .map(|(_, (at, _))| *at)
    }

    /// Whether a net name on the pin at `at` is clear of what the part
    /// letters and of the mark an open pin of its others has.
    fn clear_of_letters_and_pins(&self, name: LayoutRect, at: LayoutPoint) -> bool {
        !self.near_letters(name, 0.0)
            && !self.exits.iter().any(|(pin, _)| {
                let point = LayoutRect {
                    min: *pin,
                    max: *pin,
                };
                *pin != at && overlaps(name, grown(point, OPEN_PIN_SIDE_WORLD / 2.0))
            })
    }

    /// Whether it is clear of the wires that run on from its other pins.
    fn clear_of_wires(&self, name: LayoutRect, at: LayoutPoint) -> bool {
        !(self.exits.iter()).any(|exit| exit.0 != at && overlaps(name, wire_on(exit)))
    }

    /// The places a line of `size` type has clear of the part, over, under
    /// and beside the body, the nearest to `usual` first.
    fn places_near(&self, usual: PlacedText, size: f32) -> Vec<PlacedText> {
        let mut places = Vec::new();
        for side in [Side::Above, Side::Below] {
            places.extend([
                self.centred(side),
                self.past_the_leads(side, size),
                self.before_the_leads(side, size),
            ]);
        }
        for side in [Side::Right, Side::Left] {
            places.extend([
                self.beside(side, size),
                self.over(side, 0.0),
                self.under(side, 0.0),
                self.over(side, self.highest(side)),
                self.under(side, self.lowest(side)),
            ]);
        }
        places.retain(|place| self.clear(*place, size));
        let usual = middle(usual, size);
        let away = |place: &PlacedText| {
            let at = middle(*place, size);
            (at.x - usual.x).hypot(at.y - usual.y)
        };
        places.sort_by(|a, b| away(a).total_cmp(&away(b)));
        places
    }

    /// The name and value on two lines that take up from the place `value`
    /// has alone, the name over the value; `None` where they are not clear.
    fn stacked_at(&self, value: PlacedText) -> Option<InstanceLabelLayout> {
        let (name_y, value_y) = match value.vertical {
            TextEdge::Start => (value.anchor.y, value.anchor.y + NAME_LINE),
            TextEdge::End => (value.anchor.y - VALUE_LINE, value.anchor.y),
            TextEdge::Center => return None,
        };
        let at = |y: f32| PlacedText {
            anchor: LayoutPoint::new(value.anchor.x, y),
            ..value
        };
        let layout = InstanceLabelLayout {
            name: at(name_y),
            value: at(value_y),
        };
        (self.clear(layout.name, INSTANCE_NAME_WORLD)
            && self.clear(layout.value, INSTANCE_VALUE_WORLD))
        .then_some(layout)
    }

    /// The places the name and value of a part like `component` take where
    /// nothing asks for others.
    fn usual(&self, component: &Component) -> InstanceLabelLayout {
        if let Some(source) = transistor_source(component) {
            if !component.rotation.is_vertical() {
                return self.beside_a_transistor(component, source);
            }
            // Its gate and bulk leave above and below, its drain and source
            // to the sides.
            return InstanceLabelLayout {
                name: self.above(),
                value: [Side::Right, Side::Left]
                    .into_iter()
                    .map(|side| self.beside(side, INSTANCE_VALUE_WORLD))
                    .find(|text| self.clear(*text, INSTANCE_VALUE_WORLD))
                    .unwrap_or_else(|| self.past_the_leads(Side::Below, INSTANCE_VALUE_WORLD)),
            };
        }
        if stands_upright(component, self.half_width, self.half_height) {
            return InstanceLabelLayout {
                name: self.to_the_side(Side::Left, INSTANCE_NAME_WORLD),
                value: self.to_the_side(Side::Right, INSTANCE_VALUE_WORLD),
            };
        }
        let (name, value) = (self.above(), self.below());
        // A relay's leads all leave above and below, and keep both texts from
        // the middle: beside its body the two are read together.
        let apart = name.horizontal != TextEdge::Center && value.vertical == TextEdge::Center;
        if apart && !self.lead_leaves(Side::Left) && !self.lead_leaves(Side::Right) {
            return Self::stacked_beside(value);
        }
        InstanceLabelLayout { name, value }
    }

    /// The name over the value, where `middle` stands beside the body.
    fn stacked_beside(middle: PlacedText) -> InstanceLabelLayout {
        let top = -(NAME_LINE + VALUE_LINE) * 0.5;
        let line = |y: f32| PlacedText {
            anchor: LayoutPoint::new(middle.anchor.x, y),
            vertical: TextEdge::Start,
            ..middle
        };
        InstanceLabelLayout {
            name: line(top),
            value: line(top + NAME_LINE),
        }
    }

    /// Beside an unturned transistor's body, the name over the value, as the
    /// texts of a transistor are read: on the side its drain (or collector)
    /// stands on, between that lead and the bulk (or substrate) lead that
    /// runs out along the middle. A bulk is tied toward its source, so no
    /// tie runs there either. A mirrored one, or one turned end for end, has
    /// that side on its left, and its texts end at the body.
    fn beside_a_transistor(&self, component: &Component, source: Point) -> InstanceLabelLayout {
        let side = if component.transform_point(Point::new(1, 0)).x < 0 {
            Side::Left
        } else {
            Side::Right
        };
        let drain_above = component.transform_point(source).y > 0;
        // How far from the middle the first line starts: past the bulk lead,
        // and past its name where it letters one.
        let start = self
            .letters
            .iter()
            .filter(|letters| match side {
                Side::Left => letters.min.x < -self.half_width,
                _ => letters.max.x > self.half_width,
            })
            .map(|letters| {
                if drain_above {
                    (-letters.max.y, -letters.min.y)
                } else {
                    (letters.min.y, letters.max.y)
                }
            })
            .filter(|(near, _)| (0.0..MARGIN).contains(near))
            .map(|(_, far)| far + LETTER_GAP)
            .fold(MARGIN, f32::max);
        let at = |y: f32, vertical: TextEdge| PlacedText {
            anchor: LayoutPoint::new(self.side_x(side), y),
            horizontal: reads_from(side),
            vertical,
            upward: false,
        };
        if drain_above {
            InstanceLabelLayout {
                name: at(-start - VALUE_LINE, TextEdge::End),
                value: at(-start, TextEdge::End),
            }
        } else {
            InstanceLabelLayout {
                name: at(start, TextEdge::Start),
                value: at(start + NAME_LINE, TextEdge::Start),
            }
        }
    }

    /// Above the body: over its middle, or past the leads that leave there.
    fn above(&self) -> PlacedText {
        let centred = self.centred(Side::Above);
        if self.clear(centred, INSTANCE_NAME_WORLD) {
            centred
        } else {
            self.past_the_leads(Side::Above, INSTANCE_NAME_WORLD)
        }
    }

    /// Below the body, under its middle. Where a lead leaves there, a value
    /// read off to one side of it looks astray while the body has a side no
    /// lead leaves: it stands beside that side instead, and past the leads
    /// below where both sides have one.
    fn below(&self) -> PlacedText {
        let centred = self.centred(Side::Below);
        if self.clear(centred, INSTANCE_VALUE_WORLD) {
            return centred;
        }
        [Side::Right, Side::Left]
            .into_iter()
            .filter(|side| !self.lead_leaves(*side))
            .map(|side| self.beside(side, INSTANCE_VALUE_WORLD))
            .find(|text| self.clear(*text, INSTANCE_VALUE_WORLD))
            .unwrap_or_else(|| self.past_the_leads(Side::Below, INSTANCE_VALUE_WORLD))
    }

    /// Left or right of the body: at its middle, just above a lead that
    /// leaves there, or above every lead and pin name of that side.
    fn to_the_side(&self, side: Side, size: f32) -> PlacedText {
        [self.beside(side, size), self.over(side, 0.0)]
            .into_iter()
            .find(|text| self.clear(*text, size))
            .unwrap_or_else(|| self.over(side, self.highest(side)))
    }

    /// Beside the body's left or right side, ending just above `y`.
    fn over(&self, side: Side, y: f32) -> PlacedText {
        PlacedText {
            anchor: LayoutPoint::new(self.side_x(side), y - MARGIN),
            horizontal: reads_from(side),
            vertical: TextEdge::End,
            upward: false,
        }
    }

    /// Beside the body's left or right side, starting just below `y`.
    fn under(&self, side: Side, y: f32) -> PlacedText {
        PlacedText {
            anchor: LayoutPoint::new(self.side_x(side), y + MARGIN),
            horizontal: reads_from(side),
            vertical: TextEdge::Start,
            upward: false,
        }
    }

    /// The highest a lead leaves `side`, or a pin name there reaches, as
    /// [`Self::over`] stands a text on it.
    fn highest(&self, side: Side) -> f32 {
        let names = (self.letters_off(side)).map(|name| name.min.y - LETTER_GAP + MARGIN);
        (self.leads_of(side).map(|at| at.y))
            .chain(names)
            .fold(0.0, f32::min)
    }

    /// The lowest, as [`Self::under`] hangs one from it.
    fn lowest(&self, side: Side) -> f32 {
        let names = (self.letters_off(side)).map(|name| name.max.y + LETTER_GAP - MARGIN);
        (self.leads_of(side).map(|at| at.y))
            .chain(names)
            .fold(0.0, f32::max)
    }

    /// Where the leads that leave `side` end.
    fn leads_of(&self, side: Side) -> impl Iterator<Item = LayoutPoint> + '_ {
        (self.exits.iter())
            .filter(move |(_, exit)| *exit == side)
            .map(|(at, _)| *at)
    }

    /// What is lettered past the body on `side`.
    fn letters_off(&self, side: Side) -> impl Iterator<Item = &LayoutRect> + '_ {
        self.letters.iter().filter(move |letters| match side {
            Side::Left => letters.min.x < -self.half_width,
            Side::Right => letters.max.x > self.half_width,
            Side::Above => letters.min.y < -self.half_height,
            Side::Below => letters.max.y > self.half_height,
        })
    }

    /// Whether a lead leaves `side` other than from one of its corners,
    /// where it can as well run on up or down.
    fn lead_leaves(&self, side: Side) -> bool {
        self.exits
            .iter()
            .any(|(at, exit)| *exit == side && at.y.abs() < self.half_height - ON_SIDE)
    }

    /// Over or under the middle of the body.
    fn centred(&self, side: Side) -> PlacedText {
        self.over_or_under(side, 0.0, TextEdge::Center)
    }

    /// Over or under the body, right of every lead and pin name of `side`.
    fn past_the_leads(&self, side: Side, size: f32) -> PlacedText {
        let names = (self.letters_off(side)).map(|name| name.max.x + letter(size));
        let last = (self.leads_of(side).map(|at| at.x + MARGIN))
            .chain(names)
            .fold(f32::NEG_INFINITY, f32::max);
        self.over_or_under(side, last, TextEdge::Start)
    }

    /// Over or under the body, left of every lead and pin name of `side`.
    fn before_the_leads(&self, side: Side, size: f32) -> PlacedText {
        let names = (self.letters_off(side)).map(|name| name.min.x - letter(size));
        let first = (self.leads_of(side).map(|at| at.x - MARGIN))
            .chain(names)
            .fold(f32::INFINITY, f32::min);
        self.over_or_under(side, first, TextEdge::End)
    }

    fn over_or_under(&self, side: Side, x: f32, horizontal: TextEdge) -> PlacedText {
        let (y, vertical) = match side {
            Side::Above => (-self.half_height - MARGIN, TextEdge::End),
            _ => (self.half_height + MARGIN, TextEdge::Start),
        };
        PlacedText {
            anchor: LayoutPoint::new(x, y),
            horizontal,
            vertical,
            upward: false,
        }
    }

    /// Beside the middle of the body's left or right side, a letter past
    /// anything lettered on that line.
    fn beside(&self, side: Side, size: f32) -> PlacedText {
        let half = size * LINE_BOX_EM * 0.5;
        let on_line = |letters: &&LayoutRect| letters.min.y < half && letters.max.y > -half;
        let on_line = self.letters.iter().filter(on_line);
        let x = match side {
            Side::Left => on_line
                .map(|letters| letters.min.x - letter(size))
                .fold(self.side_x(side), f32::min),
            _ => on_line
                .map(|letters| letters.max.x + letter(size))
                .fold(self.side_x(side), f32::max),
        };
        PlacedText {
            anchor: LayoutPoint::new(x, 0.0),
            horizontal: reads_from(side),
            vertical: TextEdge::Center,
            upward: false,
        }
    }

    fn side_x(&self, side: Side) -> f32 {
        match side {
            Side::Left => -self.half_width - MARGIN,
            _ => self.half_width + MARGIN,
        }
    }

    /// Whether one line of `size` type hung as `text` says, however long it
    /// grows, stands clear of every lead's wire and of what the part letters.
    fn clear(&self, text: PlacedText, size: f32) -> bool {
        let line = run(text, size, f32::INFINITY);
        let aired = grown(line, LEAD_AIR);
        !self.exits.iter().any(|exit| overlaps(aired, wire_on(exit)))
            && !self.near_letters(line, letter(size))
    }

    /// Whether anything the part letters stands in `text`'s box, or on its
    /// line less than `air` before or after it.
    fn near_letters(&self, text: LayoutRect, air: f32) -> bool {
        let text = wider(text, air);
        self.letters.iter().any(|letters| overlaps(text, *letters))
    }
}

/// The places about one pin a net name may take, clear of the part's own
/// drawing and of its other pins, and of the wires of those where any are.
/// There are none where the part itself leaves none, which no place of its
/// name and value changes.
struct NetNameRoom {
    clear: Vec<LayoutRect>,
    /// Those a letter or more from any other lettering on their line, or all
    /// of them where none is.
    aired: Vec<LayoutRect>,
}

/// The `places` that `suit`, or all of them where none does.
fn those_or_all(places: Vec<LayoutRect>, suit: impl Fn(&LayoutRect) -> bool) -> Vec<LayoutRect> {
    let suited = places.iter().copied().filter(suit).collect::<Vec<_>>();
    if suited.is_empty() { places } else { suited }
}

/// Whether the name and value of `layout` stand clear of each other and
/// leave a net name one of its places in each of `rooms` that has any,
/// `with_air` a letter's width from both.
fn leaves_room(layout: InstanceLabelLayout, rooms: &[NetNameRoom], with_air: bool) -> bool {
    let (name, value) = runs(layout);
    !overlaps(wider(name, letter(INSTANCE_NAME_WORLD)), value)
        && rooms.iter().all(|room| {
            let (places, air) = if with_air {
                (&room.aired, NET_LABEL_GLYPH_WIDTH_WORLD)
            } else {
                (&room.clear, 0.0)
            };
            places.is_empty()
                || places.iter().any(|place| {
                    let place = wider(*place, air);
                    !overlaps(place, name) && !overlaps(place, value)
                })
        })
}

/// The middle of a short line of `size` type hung as `text` says.
fn middle(text: PlacedText, size: f32) -> LayoutPoint {
    let long = VALUE_LETTERS * letter(size);
    let tall = size * LINE_BOX_EM;
    let from = |edge: TextEdge, length: f32| match edge {
        TextEdge::Start => length * 0.5,
        TextEdge::Center => 0.0,
        TextEdge::End => -length * 0.5,
    };
    LayoutPoint::new(
        text.anchor.x + from(text.horizontal, long),
        text.anchor.y + from(text.vertical, tall),
    )
}

/// The boxes the name and value of `layout` can take.
fn runs(layout: InstanceLabelLayout) -> (LayoutRect, LayoutRect) {
    (
        run(layout.name, INSTANCE_NAME_WORLD, NAME_LETTERS),
        run(layout.value, INSTANCE_VALUE_WORLD, VALUE_LETTERS),
    )
}

/// The box of a line of `size` type hung as `text` says: of any length where
/// it grows away from its anchor, and `centred` letters long where it is
/// centred on it.
fn run(text: PlacedText, size: f32, centred: f32) -> LayoutRect {
    let half = centred * letter(size) * 0.5;
    let (left, right) = match text.horizontal {
        TextEdge::Start => (text.anchor.x, f32::INFINITY),
        TextEdge::Center => (text.anchor.x - half, text.anchor.x + half),
        TextEdge::End => (f32::NEG_INFINITY, text.anchor.x),
    };
    let line = size * LINE_BOX_EM;
    let top = match text.vertical {
        TextEdge::Start => text.anchor.y,
        TextEdge::Center => text.anchor.y - line * 0.5,
        TextEdge::End => text.anchor.y - line,
    };
    LayoutRect {
        min: LayoutPoint::new(left, top),
        max: LayoutPoint::new(right, top + line),
    }
}

/// The ink of a wire that runs straight on from a lead.
fn wire_on((at, side): &(LayoutPoint, Side)) -> LayoutRect {
    let mut wire = grown(LayoutRect { min: *at, max: *at }, WIRE_WIDTH_WORLD * 0.5);
    match side {
        Side::Left => wire.min.x = f32::NEG_INFINITY,
        Side::Right => wire.max.x = f32::INFINITY,
        Side::Above => wire.min.y = f32::NEG_INFINITY,
        Side::Below => wire.max.y = f32::INFINITY,
    }
    wire
}

/// The box of a net name of [`NET_NAME_LETTERS`] on `side` of a pin at `at`.
fn net_name_box(at: LayoutPoint, side: NetLabelSide) -> LayoutRect {
    let width = NET_NAME_LETTERS * NET_LABEL_GLYPH_WIDTH_WORLD;
    let corner = net_name_corner(at, side, width);
    LayoutRect {
        min: LayoutPoint::new(corner.x, corner.y - NET_LABEL_FONT_WORLD * LINE_BOX_EM),
        max: LayoutPoint::new(
            corner.x + width.max(NET_NAME_LETTERS * letter(NET_LABEL_FONT_WORLD)),
            corner.y,
        ),
    }
}

/// The edge of a text beside `side` that faces the body.
const fn reads_from(side: Side) -> TextEdge {
    match side {
        Side::Left => TextEdge::End,
        _ => TextEdge::Start,
    }
}

/// Where a transistor drawn unturned has its source (or emitter), for a part
/// that draws one with its gate on the left and its drain and source on the
/// right: a primitive, or a compact model that draws a transistor's glyph.
fn transistor_source(component: &Component) -> Option<Point> {
    let transistor = matches!(
        component.kind,
        ComponentType::NpnBjt
            | ComponentType::PnpBjt
            | ComponentType::NpnBjt4
            | ComponentType::PnpBjt4
            | ComponentType::NpnBjt5
            | ComponentType::PnpBjt5
            | ComponentType::Nmos
            | ComponentType::Pmos
            | ComponentType::Njfet
            | ComponentType::Pjfet
            | ComponentType::Nmesfet
            | ComponentType::Pmesfet
            | ComponentType::NVdmos
            | ComponentType::PVdmos
            | ComponentType::NmosSoi
            | ComponentType::PmosSoi
    );
    if transistor {
        return component
            .kind
            .terminal_offsets()
            .iter()
            .find(|(terminal, _)| matches!(*terminal, "S" | "E"))
            .map(|(_, at)| *at);
    }
    component.device_glyph()?.source_offset()
}

/// Whether a part's name and value stand left and right of it rather than
/// above and below: when its pins run up and down, or, where they run both
/// ways alike, when its turned body is the taller way.
fn stands_upright(component: &Component, half_width: f32, half_height: f32) -> bool {
    match infer_terminal_axis(component) {
        TerminalAxis::Vertical => true,
        TerminalAxis::Mixed => half_height > half_width,
        TerminalAxis::Horizontal => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalAxis {
    Horizontal,
    Vertical,
    Mixed,
}

/// The dominant terminal direction after the instance's turn. Mirroring
/// never changes an axis span and a quarter turn swaps the spans, so this
/// reads the static offsets and allocates nothing.
fn infer_terminal_axis(component: &Component) -> TerminalAxis {
    let offsets = component.kind.terminal_offsets();
    if offsets.len() < 2 {
        return TerminalAxis::Mixed;
    }

    let mut min_x = i32::MAX;
    let mut max_x = i32::MIN;
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;

    for (_, p) in offsets {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }

    let mut span_x = max_x - min_x;
    let mut span_y = max_y - min_y;
    if component.rotation.is_vertical() {
        std::mem::swap(&mut span_x, &mut span_y);
    }

    // One grid of hysteresis keeps a near-square span from flapping.
    const AXIS_HYSTERESIS: i32 = 10;
    if span_x > span_y + AXIS_HYSTERESIS {
        TerminalAxis::Horizontal
    } else if span_y > span_x + AXIS_HYSTERESIS {
        TerminalAxis::Vertical
    } else {
        TerminalAxis::Mixed
    }
}
