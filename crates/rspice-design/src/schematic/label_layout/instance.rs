//! Where a part's name and value stand when nobody placed them: beside its
//! body, clear of its leads, of a wire running straight on from each pin, of
//! the names it letters at its pins, and of each other.
//!
//! A place is judged for a text of any length, so renaming a part or
//! changing its value never moves either text: a text is centred only where
//! nothing leaves the body on its side, and otherwise starts past the last
//! lead there and grows away from it.

use rspice_design_model::Point;

use super::{
    INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD, InstanceLabelLayout, LINE_BOX_EM, LayoutPoint,
    LayoutRect, PlacedText, TextEdge,
};
use crate::schematic::component::Component;
use crate::schematic::component_type::ComponentType;
use crate::schematic::drawing_metrics::WIRE_WIDTH_WORLD;
use crate::schematic::ink::{artwork_name_boxes, overlaps};

/// The air a name or value keeps from the body and from a lead.
const MARGIN: f32 = 4.0;
/// The air it keeps from the box of a pin's name, whose letters stand clear
/// of their box's edges already.
const LETTER_GAP: f32 = 1.0;
/// How near a side of the body a pin counts as on it.
const ON_SIDE: f32 = 0.5;
/// The line boxes of a name and of a value.
const NAME_LINE: f32 = INSTANCE_NAME_WORLD * LINE_BOX_EM;
const VALUE_LINE: f32 = INSTANCE_VALUE_WORLD * LINE_BOX_EM;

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
/// from, and the names lettered beside its pins.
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

    fn layout(&self, component: &Component) -> InstanceLabelLayout {
        if let Some(source) = transistor_source(component) {
            if !component.rotation.is_vertical() {
                return self.beside_a_transistor(component, source);
            }
            // Its gate and bulk leave above and below, its drain and source
            // to the sides.
            return InstanceLabelLayout {
                name: self.above(),
                value: [self.beside(Side::Right), self.beside(Side::Left)]
                    .into_iter()
                    .find(|text| self.clear(*text, INSTANCE_VALUE_WORLD))
                    .unwrap_or_else(|| self.past_the_leads(Side::Below)),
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
            self.past_the_leads(Side::Above)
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
            .map(|side| self.beside(side))
            .find(|text| self.clear(*text, INSTANCE_VALUE_WORLD))
            .unwrap_or_else(|| self.past_the_leads(Side::Below))
    }

    /// Left or right of the body: at its middle, just above a lead that
    /// leaves there, or above every lead and pin name of that side.
    fn to_the_side(&self, side: Side, size: f32) -> PlacedText {
        let middle = self.beside(side);
        let over = |y: f32| PlacedText {
            anchor: LayoutPoint::new(middle.anchor.x, y - MARGIN),
            vertical: TextEdge::End,
            ..middle
        };
        [middle, over(0.0)]
            .into_iter()
            .find(|text| self.clear(*text, size))
            .unwrap_or_else(|| {
                let highest = self
                    .exits
                    .iter()
                    .filter(|(_, exit)| *exit == side)
                    .map(|(at, _)| at.y)
                    .chain(
                        self.letters
                            .iter()
                            .filter(|letters| match side {
                                Side::Left => letters.min.x < -self.half_width,
                                _ => letters.max.x > self.half_width,
                            })
                            .map(|letters| letters.min.y - LETTER_GAP + MARGIN),
                    )
                    .fold(0.0, f32::min);
                over(highest)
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
    fn past_the_leads(&self, side: Side) -> PlacedText {
        let last = self
            .exits
            .iter()
            .filter(|(_, exit)| *exit == side)
            .map(|(at, _)| at.x + MARGIN)
            .chain(
                self.letters
                    .iter()
                    .filter(|letters| match side {
                        Side::Above => letters.min.y < -self.half_height,
                        _ => letters.max.y > self.half_height,
                    })
                    .map(|letters| letters.max.x + LETTER_GAP),
            )
            .fold(f32::NEG_INFINITY, f32::max);
        self.over_or_under(side, last, TextEdge::Start)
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

    /// Beside the middle of the body's left or right side.
    fn beside(&self, side: Side) -> PlacedText {
        PlacedText {
            anchor: LayoutPoint::new(self.side_x(side), 0.0),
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
    /// grows, stands clear of every lead's wire and every pin name.
    fn clear(&self, text: PlacedText, size: f32) -> bool {
        let (left, right) = match text.horizontal {
            TextEdge::Start => (text.anchor.x, f32::INFINITY),
            TextEdge::Center => (f32::NEG_INFINITY, f32::INFINITY),
            TextEdge::End => (f32::NEG_INFINITY, text.anchor.x),
        };
        let line = size * LINE_BOX_EM;
        let top = match text.vertical {
            TextEdge::Start => text.anchor.y,
            TextEdge::Center => text.anchor.y - line * 0.5,
            TextEdge::End => text.anchor.y - line,
        };
        let run = LayoutRect {
            min: LayoutPoint::new(left, top),
            max: LayoutPoint::new(right, top + line),
        };
        let wire = |(at, side): &(LayoutPoint, Side)| {
            let half = WIRE_WIDTH_WORLD * 0.5;
            let (mut min, mut max) = (
                LayoutPoint::new(at.x - half, at.y - half),
                LayoutPoint::new(at.x + half, at.y + half),
            );
            match side {
                Side::Left => min.x = f32::NEG_INFINITY,
                Side::Right => max.x = f32::INFINITY,
                Side::Above => min.y = f32::NEG_INFINITY,
                Side::Below => max.y = f32::INFINITY,
            }
            LayoutRect { min, max }
        };
        !self.exits.iter().any(|exit| overlaps(run, wire(exit)))
            && !self.letters.iter().any(|letters| overlaps(run, *letters))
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
