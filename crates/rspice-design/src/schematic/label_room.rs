//! Where a net name has room: the side of its label it covers nothing on.
//!
//! A name is judged by its box, a connector's by its whole flag, against all
//! the sheet inks ([`super::ink`]). It may stand beside its own pin's lead
//! and its own wire, which every side it is offered clears, and never across
//! them; a flag starts on its own pin or wire end and may lie along neither.
//! Of the sides it covers nothing on, it takes one where it does not
//! read as the name of another pin.

use std::cell::{Cell, OnceCell};

use super::{
    bus::{Bus, BusTap},
    component::Component,
    component_display::SchematicParameterLabelVisibility,
    design_note::DesignNote,
    documentation_shape::DocumentationShape,
    ink::{self, Ink, grown, wider},
    label_layout::{
        LINE_BOX_EM, LayoutPoint, LayoutRect, NET_LABEL_FONT_WORLD, NET_LABEL_GLYPH_WIDTH_WORLD,
        NET_LABEL_OFFSET, net_label_display_name, net_label_flag, net_label_layout,
    },
    label_position::LabelPosition,
    label_side::{LabelGround, lead_from},
    net_label::{NetLabel, NetLabelDrawing, NetLabelSide},
    probe::SchematicProbe,
    value_label::component_value_label,
};
use crate::fast_hash::FastMap;
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::symbol::SYMBOL_TERMINAL_GRID;
use rspice_design_model::Point;

mod conflicts;
pub use conflicts::{LayoutConflict, layout_conflicts};

/// The air a name keeps before and after it from what is drawn on its line,
/// while some side has it.
pub(super) const AIR_ACROSS: f32 = 2.0;
/// The air it keeps so from other lettering, less of which would run the two
/// together as one word: a letter's width.
const LETTER_AIR: f32 = NET_LABEL_GLYPH_WIDTH_WORLD;
/// How near a pin's end a name is next to it: a step of the grid pins stand
/// on. The pin's own name stands a little nearer.
const NEXT_TO_A_PIN: f32 = SYMBOL_TERMINAL_GRID as f32;
/// How much of a flag, from its point, stands on what its label is on: past
/// the largest mark a pin's end or a junction there has.
const FLAG_FOOT: f32 = 4.0;
/// The side of a square of the sheet its ink is found by.
const SQUARE: f32 = 120.0;
/// The most squares one object is filed under; one that spans more is looked
/// at wherever a name stands.
const MOST_SQUARES: i64 = 256;

/// The sides a name is offered, in the order they are taken where nothing
/// says which way it should read.
pub(super) const SIDES: [NetLabelSide; 6] = [
    NetLabelSide::Right,
    NetLabelSide::Above,
    NetLabelSide::Left,
    NetLabelSide::BelowRight,
    NetLabelSide::Below,
    NetLabelSide::BelowLeft,
];

/// `first`, then every other side `label` is offered, those that read most
/// nearly `away` before the rest. A flag runs one of four ways.
pub(super) fn sides_from(
    label: &NetLabel,
    first: NetLabelSide,
    away: Option<Point>,
) -> impl Iterator<Item = NetLabelSide> + use<> {
    let flag = label.kind.is_off_sheet();
    let first = if flag { first.along_wire() } else { first };
    let mut sides = SIDES;
    if let Some(away) = away {
        sides.sort_by_key(|side| {
            // The way a name on this side lies from its point.
            let (across, down) = match side {
                NetLabelSide::Left => (-2, -1),
                NetLabelSide::Above => (0, -2),
                NetLabelSide::Below => (0, 2),
                NetLabelSide::BelowRight => (2, 1),
                NetLabelSide::BelowLeft => (-2, 1),
                _ => (2, -1),
            };
            -(across * away.x + down * away.y)
        });
    }
    let others = move |side: &NetLabelSide| *side != first && (!flag || side.along_wire() == *side);
    std::iter::once(first).chain(sides.into_iter().filter(others))
}

/// Whether a label's name is one this rule stands: a supply symbol's follows
/// its symbol, and a name imported with its drawing stands as it was drawn.
fn is_offered_sides(label: &NetLabel) -> bool {
    label.kind.is_off_sheet()
        || (label.text_offset.is_none()
            && label.kind.supply_glyph().is_none()
            && label.drawing == NetLabelDrawing::Native)
}

/// Something that inks the sheet other than a net label.
#[derive(Clone, Copy)]
enum Drawn<'d> {
    Part(&'d Component),
    Wire(&'d [Point]),
    Bus(&'d Bus),
    Tap(&'d BusTap),
    Junction(Point),
    Note(&'d DesignNote),
    Shape(&'d DocumentationShape),
    Probe(&'d SchematicProbe),
}

impl<'d> Drawn<'d> {
    /// All `ground` draws but its net labels.
    fn all(ground: LabelGround<'d>) -> impl Iterator<Item = (u64, Self)> {
        let parts = (ground.components.iter()).map(|part| (part.id, Self::Part(part)));
        let wires = (ground.wires.iter()).map(|wire| (wire.id, Self::Wire(&wire.points)));
        let buses = ground.buses.iter().map(|bus| (bus.id, Self::Bus(bus)));
        let taps = ground.bus_taps.iter().map(|tap| (tap.id, Self::Tap(tap)));
        let dots = (ground.junctions.iter()).map(|dot| (dot.id, Self::Junction(dot.pos)));
        let notes = (ground.design_notes.iter()).map(|note| (note.id, Self::Note(note)));
        let shapes = (ground.documentation_shapes.iter()).map(|it| (it.id, Self::Shape(it)));
        let probes = ground
            .probes
            .iter()
            .map(|probe| (probe.id, Self::Probe(probe)));
        parts
            .chain(wires)
            .chain(buses)
            .chain(taps)
            .chain(dots)
            .chain(notes)
            .chain(shapes)
            .chain(probes)
            .filter(move |(id, _)| !(ground.hidden)(*id))
    }
}

struct Object<'d> {
    id: u64,
    drawn: Drawn<'d>,
    /// A box that holds all its ink and every point a label can stand on.
    reach: LayoutRect,
    ink: OnceCell<Vec<Ink>>,
}

/// A net label as the sheet holds it, on the side settled for it so far.
pub(super) struct Name<'d> {
    pub(super) label: &'d NetLabel,
    pub(super) side: Cell<NetLabelSide>,
}

impl Name<'_> {
    /// What the label inks: its name or its flag, its supply symbol and the
    /// diamond at its point.
    fn ink(&self) -> impl Iterator<Item = Ink> {
        let half = net_label_layout(self.label).diamond_half;
        let diamond = Ink::Area(point_box(self.label.pos, half, half));
        boxes_on(self.label, self.side.get())
            .into_iter()
            .map(Ink::Letters)
            .chain([diamond])
            .chain(
                super::label_layout::net_label_leader(self.label).map(|[a, b]| Ink::Stroke(a, b)),
            )
    }
}

/// The boxes `label` takes with its name on `side`.
fn boxes_on(label: &NetLabel, side: NetLabelSide) -> Vec<LayoutRect> {
    if label.side == side {
        return ink::net_label_boxes(label);
    }
    ink::net_label_boxes(&NetLabel {
        side,
        ..label.clone()
    })
}

/// The boxes nothing should be drawn over with `label`'s name on `side`,
/// `air` before and after each: a flag's past its far end alone, and without
/// the foot that stands on its own pin or wire.
pub(super) fn judged_boxes(label: &NetLabel, side: NetLabelSide, air: f32) -> Vec<LayoutRect> {
    let mut boxes = boxes_on(label, side);
    if net_label_flag(label).is_none() {
        for name in &mut boxes {
            *name = wider(*name, air);
        }
        return boxes;
    }
    for flag in &mut boxes {
        match side.along_wire() {
            NetLabelSide::Left => {
                flag.min.x -= air;
                flag.max.x -= FLAG_FOOT;
            }
            NetLabelSide::Above => {
                flag.min.y -= air;
                flag.max.y -= FLAG_FOOT;
            }
            NetLabelSide::Below => {
                flag.min.y += FLAG_FOOT;
                flag.max.y += air;
            }
            _ => {
                flag.min.x += FLAG_FOOT;
                flag.max.x += air;
            }
        }
    }
    boxes
}

/// A box that holds `label`'s name on any side it is offered, and the end of
/// every pin it is next to there.
pub(super) fn name_reach(label: &NetLabel) -> LayoutRect {
    if !is_offered_sides(label) {
        return ink::net_label_boxes(label)
            .into_iter()
            .chain([point_box(label.pos, 3.0, 3.0)])
            .reduce(ink::joined)
            .unwrap_or_else(|| point_box(label.pos, 0.0, 0.0));
    }
    if let Some(flag) = net_label_flag(label) {
        let bounds = flag.bounds();
        let reach = bounds.width().max(bounds.height()) + NEXT_TO_A_PIN;
        return point_box(label.pos, reach, reach);
    }
    let letters = net_label_display_name(label).chars().count() as f32;
    point_box(
        label.pos,
        NET_LABEL_OFFSET.x + letters * NET_LABEL_GLYPH_WIDTH_WORLD * 1.05 + NEXT_TO_A_PIN,
        -NET_LABEL_OFFSET.y + NET_LABEL_FONT_WORLD * LINE_BOX_EM + NEXT_TO_A_PIN,
    )
}

fn point_box(at: Point, half_width: f32, half_height: f32) -> LayoutRect {
    let (x, y) = (at.x as f32, at.y as f32);
    LayoutRect {
        min: LayoutPoint::new(x - half_width, y - half_height),
        max: LayoutPoint::new(x + half_width, y + half_height),
    }
}

/// What one state of a sheet inks, found near a point.
pub(super) struct SheetInk<'d, S> {
    symbol: S,
    objects: Vec<Object<'d>>,
    names: Vec<Name<'d>>,
    /// The objects, then the names after them, that reach into each square,
    /// by index.
    squares: FastMap<(i32, i32), Vec<u32>>,
    /// Those that span too many squares to file.
    wide: Vec<u32>,
}

impl<'d, 's, S> SheetInk<'d, S>
where
    S: Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
{
    /// The ink of `ground` that reaches into `within`.
    pub(super) fn of(ground: LabelGround<'d>, symbol: S, within: LayoutRect) -> Self {
        let wanted = |reach: LayoutRect| ink::overlaps(reach, within);
        let mut sheet = Self {
            symbol,
            objects: Vec::new(),
            names: Vec::new(),
            squares: FastMap::default(),
            wide: Vec::new(),
        };
        for (id, drawn) in Drawn::all(ground) {
            if matches!(drawn, Drawn::Part(part) if !may_reach(part, within)) {
                continue;
            }
            let ink = OnceCell::new();
            let reach = match drawn {
                Drawn::Part(part) => sheet.part_reach(part, &ink),
                Drawn::Wire(points) => ink::bounds(
                    (points.iter()).map(|at| LayoutPoint::new(at.x as f32, at.y as f32)),
                ),
                _ => ink_bounds(ink.get_or_init(|| sheet.ink_of(drawn))),
            };
            // A level wire's box has no height of its own to be met by.
            let Some(reach) = reach
                .map(|reach| grown(reach, 1.0))
                .filter(|&it| wanted(it))
            else {
                continue;
            };
            sheet.file(sheet.objects.len(), reach);
            sheet.objects.push(Object {
                id,
                drawn,
                reach,
                ink,
            });
        }
        let first = sheet.objects.len();
        for label in ground.labels() {
            let reach = name_reach(label);
            if !wanted(reach) {
                continue;
            }
            sheet.file(first + sheet.names.len(), reach);
            sheet.names.push(Name {
                label,
                side: Cell::new(label.side),
            });
        }
        sheet
    }

    pub(super) fn names(&self) -> &[Name<'d>] {
        &self.names
    }

    /// A box that holds everything this holds.
    pub(super) fn reach(&self) -> Option<LayoutRect> {
        let objects = self.objects.iter().map(|object| object.reach);
        let names = self.names.iter().map(|name| name_reach(name.label));
        objects.chain(names).reduce(ink::joined)
    }

    /// The objects and labels that may reach into `area`, by id.
    pub(super) fn ids_near(&self, area: LayoutRect) -> impl Iterator<Item = u64> + '_ {
        self.near(area).into_iter().filter_map(move |index| {
            let index = index as usize;
            match self.objects.get(index) {
                Some(object) => ink::overlaps(object.reach, area).then_some(object.id),
                None => Some(self.names[index - self.objects.len()].label.id),
            }
        })
    }

    fn file(&mut self, index: usize, reach: LayoutRect) {
        let index = index as u32;
        let (min, max) = squares_of(reach);
        let (across, down) = (
            i64::from(max.0) - i64::from(min.0) + 1,
            i64::from(max.1) - i64::from(min.1) + 1,
        );
        if across.saturating_mul(down) > MOST_SQUARES {
            self.wide.push(index);
            return;
        }
        for x in min.0..=max.0 {
            for y in min.1..=max.1 {
                self.squares.entry((x, y)).or_default().push(index);
            }
        }
    }

    /// The objects and names that may reach into `area`, each once.
    fn near(&self, area: LayoutRect) -> Vec<u32> {
        let (min, max) = squares_of(area);
        // A large imported block can span millions of empty grid cells.
        if (i64::from(max.0) - i64::from(min.0) + 1)
            .saturating_mul(i64::from(max.1) - i64::from(min.1) + 1)
            > MOST_SQUARES
        {
            return (0..(self.objects.len() + self.names.len()) as u32).collect();
        }
        let mut found = self.wide.clone();
        for x in min.0..=max.0 {
            for y in min.1..=max.1 {
                found.extend(self.squares.get(&(x, y)).into_iter().flatten());
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    /// How much of `label`'s name, on `side`, what the sheet draws covers:
    /// `air` before and after the name counts as part of it, and `letter_air`
    /// where it is lettering that would cover it.
    fn covered(&self, label: &NetLabel, side: NetLabelSide, air: f32, letter_air: f32) -> f32 {
        let (drawn, lettered) = (
            judged_boxes(label, side, air),
            judged_boxes(label, side, letter_air),
        );
        let Some(area) = (drawn.iter().chain(&lettered).copied()).reduce(ink::joined) else {
            return 0.0;
        };
        let covers = |ink: Ink| {
            let boxes = match ink {
                Ink::Letters(_) => &lettered,
                _ => &drawn,
            };
            boxes.iter().map(|name| ink.covers(*name)).sum::<f32>()
        };
        let mut covered = 0.0;
        for index in self.near(area) {
            let index = index as usize;
            if let Some(object) = self.objects.get(index) {
                if ink::overlaps(object.reach, area) {
                    let ink = object.ink.get_or_init(|| self.ink_of(object.drawn));
                    covered += ink.iter().copied().map(covers).sum::<f32>();
                }
            } else {
                let name = &self.names[index - self.objects.len()];
                if name.label.id != label.id {
                    covered += name.ink().map(covers).sum::<f32>();
                }
            }
        }
        covered
    }

    /// Whether nothing the sheet draws reaches into `area`.
    pub(super) fn is_free(&self, area: LayoutRect) -> bool {
        self.near(area).into_iter().all(|index| {
            let index = index as usize;
            let Some(object) = self.objects.get(index) else {
                let name = &self.names[index - self.objects.len()];
                return !name.ink().any(|ink| ink.meets(area));
            };
            !ink::overlaps(object.reach, area)
                || !(object.ink.get_or_init(|| self.ink_of(object.drawn)))
                    .iter()
                    .any(|ink| ink.meets(area))
        })
    }

    /// Whether `label`'s name covers nothing on `side`. A letter's width to
    /// other lettering is looked for on a side not chosen yet and is not
    /// asked of one that was.
    pub(super) fn is_clear(&self, label: &NetLabel, side: NetLabelSide) -> bool {
        self.covered(label, side, AIR_ACROSS, AIR_ACROSS) <= 0.0
    }

    /// Whether `label`'s name, on `side`, reads as the name of a pin its
    /// label is not on ([`reads_as_the_name_of`]). Centred on its label's
    /// point, it reads as that point's.
    fn reads_as_another_pins(&self, label: &NetLabel, side: NetLabelSide) -> bool {
        let flag = label.kind.is_off_sheet();
        if !flag && matches!(side, NetLabelSide::Above | NetLabelSide::Below) {
            return false;
        }
        let Some(name) = judged_boxes(label, side, 0.0)
            .into_iter()
            .reduce(ink::joined)
        else {
            return false;
        };
        let beside = grown(name, NEXT_TO_A_PIN);
        let is_another_beside =
            |end: Point| end != label.pos && ink::overlaps(point_box(end, 0.0, 0.0), beside);
        self.near(beside).into_iter().any(|index| {
            let Some(Object {
                drawn: Drawn::Part(part),
                ..
            }) = self.objects.get(index as usize)
            else {
                return false;
            };
            let symbol = (self.symbol)(part);
            (part.terminal_positions_resolved(symbol).into_iter())
                .filter(|(_, end)| is_another_beside(*end))
                .filter_map(|(_, end)| Some((end, lead_from(part, symbol, end)?)))
                .any(|(end, inward)| reads_as_the_name_of(name, end, inward))
        })
    }

    /// The side `label`'s name stands on: `first` while it is clear there,
    /// else the first clear side after it, those that read most nearly
    /// `away` first, else the one it covers least of what is drawn on. A
    /// clear side it would read as another pin's name on is taken only where
    /// no other is clear.
    pub(super) fn clear_side(
        &self,
        label: &NetLabel,
        first: NetLabelSide,
        away: Option<Point>,
    ) -> NetLabelSide {
        if label.text_offset.is_some() {
            return label.side;
        }
        if !is_offered_sides(label) {
            return first;
        }
        let mut astray = None;
        for letter_air in [LETTER_AIR, AIR_ACROSS] {
            let clear =
                |side: &NetLabelSide| self.covered(label, *side, AIR_ACROSS, letter_air) <= 0.0;
            for side in sides_from(label, first, away).filter(clear) {
                if !self.reads_as_another_pins(label, side) {
                    return side;
                }
                astray.get_or_insert(side);
            }
        }
        if let Some(side) = astray {
            return side;
        }
        let mut least = (f32::INFINITY, first);
        for side in sides_from(label, first, away) {
            let covered = self.covered(label, side, 0.0, 0.0);
            if covered < least.0 {
                least = (covered, side);
            }
        }
        least.1
    }

    /// A box that holds all `part` draws and the ends of its pins. A symbol
    /// document's is found from its ink, which `drawn` then keeps.
    fn part_reach(&self, part: &Component, drawn: &OnceCell<Vec<Ink>>) -> Option<LayoutRect> {
        if !is_drawn_from_artwork(part) {
            return ink_bounds(drawn.get_or_init(|| self.ink_of(Drawn::Part(part))));
        }
        self.texts_of(part)
            .into_iter()
            .chain([grown(ink::native_body(part), ARTWORK_OVERHANG)])
            .reduce(ink::joined)
    }

    /// The boxes `part`'s own name and value take.
    fn texts_of(&self, part: &Component) -> Vec<LayoutRect> {
        ink::lettering_boxes(
            part,
            ink::lettering_symbol(part, || (self.symbol)(part)),
            SchematicParameterLabelVisibility::NamesAndValues,
            |part| component_value_label(part).into_owned(),
        )
    }

    fn ink_of(&self, drawn: Drawn<'_>) -> Vec<Ink> {
        match drawn {
            Drawn::Part(part) => {
                let symbol = (self.symbol)(part);
                let mut ink = ink::part_ink(part, symbol);
                ink.extend(ink::pin_mark_ink(part, symbol));
                ink.extend(self.texts_of(part).into_iter().map(Ink::Letters));
                ink
            }
            Drawn::Wire(points) => ink::wire_ink(points),
            Drawn::Bus(bus) => ink::bus_ink(bus),
            Drawn::Tap(tap) => ink::tap_ink(tap),
            Drawn::Junction(dot) => vec![ink::junction_ink(dot)],
            Drawn::Note(note) => vec![Ink::Letters(ink::note_box(note, note.pos))],
            Drawn::Shape(shape) => ink::shape_ink(shape),
            Drawn::Probe(probe) => ink::probe_ink(probe),
        }
    }
}

/// Whether what stands in `name` reads as the name of the pin that ends at
/// `end`, whose lead runs `inward` from there: it stands past that end and
/// next to it, with the lead's line running through it or no further off
/// than from the pin's own name, which stands over a lead that runs across
/// and right of a wire that runs up or down.
fn reads_as_the_name_of(name: LayoutRect, end: Point, inward: Point) -> bool {
    let (x, y) = (end.x as f32, end.y as f32);
    // How far past the end it reaches, and how far past it starts.
    let (reaches, starts) = match (inward.x, inward.y) {
        (1.., _) => (x - name.min.x, x - name.max.x),
        (..=-1, _) => (name.max.x - x, name.min.x - x),
        (_, 1..) => (y - name.min.y, y - name.max.y),
        _ => (name.max.y - y, name.min.y - y),
    };
    let on_its_line = if inward.x == 0 {
        (name.min.x - NET_LABEL_OFFSET.x..=name.max.x).contains(&x)
    } else {
        (name.min.y..=name.max.y - NET_LABEL_OFFSET.y).contains(&y)
    };
    reaches > 0.0 && starts <= NEXT_TO_A_PIN && on_its_line
}

/// How far a part's own artwork may ink outside the box its size gives it.
const ARTWORK_OVERHANG: f32 = 10.0;

/// Whether `part` is drawn from RSpice's own artwork, which stands in the
/// box the part's size gives it.
fn is_drawn_from_artwork(part: &Component) -> bool {
    part.source_symbol().is_none()
        && (!part.is_drawn_from_a_symbol_document() || part.builtin_artwork().is_some())
}

/// Whether anything of `part` can stand in `area`, from the length of what
/// it letters alone: an answer that takes no layout, for a sheet whose parts
/// are nearly all far from the one name judged.
fn may_reach(part: &Component, area: LayoutRect) -> bool {
    /// More than any artwork reaches from its part's position, less its pins'.
    const BODY: f32 = 120.0;
    /// Wider than a letter of a name or a value, at the size either is set.
    const LETTER: f32 = 7.0;
    if !is_drawn_from_artwork(part)
        || part.name_label_pos != LabelPosition::default()
        || part.value_label_pos != LabelPosition::default()
        || !part.value_pieces.is_empty()
    {
        return true;
    }
    let pins = part
        .library_cell
        .as_ref()
        .map_or(0, |cell| cell.terminal_order.len());
    // A source's value label spells its parameters out, a line for each.
    let letters = part.name.len() + part.value.len() + 2 * part.params.len();
    let reach = BODY + 20.0 * pins as f32 + LETTER * letters as f32;
    ink::overlaps(point_box(part.pos, reach, reach), area)
}

fn ink_bounds(ink: &[Ink]) -> Option<LayoutRect> {
    ink.iter().copied().map(Ink::bounds).reduce(ink::joined)
}

/// The first and last square `area` reaches into, across and down.
fn squares_of(area: LayoutRect) -> ((i32, i32), (i32, i32)) {
    let square = |at: f32| (at / SQUARE).floor() as i32;
    (
        (square(area.min.x), square(area.min.y)),
        (square(area.max.x), square(area.max.y)),
    )
}
