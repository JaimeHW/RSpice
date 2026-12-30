//! Which side of its point a net label put down on a sheet letters its name
//! on.
//!
//! A name stands away from what its label connects to, as KiCad turns a
//! label to the pin it is put on: left of a pin that points left, right of
//! one that points right, over a pin that points up and under one that
//! points down; past the end of a wire, away from the way the wire runs. A
//! label on the middle of a wire, or where things reach it from more than
//! one side, is not settled by that and starts from the side it has. A name
//! that would stand on anything the sheet draws there takes another side
//! instead: the clear one that reads most nearly away from what its label
//! connects to, or where none is clear the one it covers least on
//! ([`placed_label_sides`]). Of the clear ones, a side where it would read as
//! the name of another pin comes last. The side is stored on the label, so
//! the Inspector can still stand the name elsewhere.
//!
//! An edit that turns a pin under a label, or carries a label onto a pin or
//! a wire end, settles the side again ([`followed_label_sides`]), and so does
//! one that draws something on a name that stood clear. Any other label keeps
//! the side it has, whoever chose it. A pasted label is judged against the
//! copy it came from ([`pasted_label_sides`]), so a copy that lands clear
//! reads as it did.

use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};

use super::{
    bus::{Bus, BusTap},
    clipboard::ClipboardData,
    component::Component,
    design_note::DesignNote,
    document::SchematicDocument,
    documentation_shape::DocumentationShape,
    history::SchematicSnapshot,
    ink,
    label_cover::Carriage,
    label_room::{SheetInk, name_reach, sides_from},
    net_label::{Junction, NetLabel, NetLabelKind, NetLabelSide, SupplyDirection, SupplyGlyph},
    probe::SchematicProbe,
    wire::{Wire, WiresThrough},
};
use crate::fast_hash::{FastMap, FastSet};
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::symbol_generation::inward_step;
use rspice_design_model::Point;

pub use super::label_room::{LayoutConflict, layout_conflicts};

/// One state of a drawing as a label's side is judged in it: everything it
/// draws, less the objects `hidden` names. Those are the cell view's other
/// sheets, which share its coordinates.
#[derive(Clone, Copy)]
pub struct LabelGround<'d> {
    pub components: &'d [Component],
    pub wires: &'d [Wire],
    pub buses: &'d [Bus],
    pub bus_taps: &'d [BusTap],
    pub junctions: &'d [Junction],
    pub net_labels: &'d [NetLabel],
    pub design_notes: &'d [DesignNote],
    pub documentation_shapes: &'d [DocumentationShape],
    pub probes: &'d [SchematicProbe],
    pub hidden: &'d dyn Fn(u64) -> bool,
}

impl<'d> LabelGround<'d> {
    /// `document`, less the objects `hidden` names.
    pub fn of(document: &'d SchematicDocument, hidden: &'d dyn Fn(u64) -> bool) -> Self {
        Self {
            components: &document.components,
            wires: &document.wires,
            buses: &document.buses,
            bus_taps: &document.bus_taps,
            junctions: &document.junctions,
            net_labels: &document.net_labels,
            design_notes: &document.design_notes,
            documentation_shapes: &document.documentation_shapes,
            probes: &document.probes,
            hidden,
        }
    }

    /// The drawing `snapshot` holds, less the objects `hidden` names.
    pub(super) fn of_snapshot(
        snapshot: &'d SchematicSnapshot,
        hidden: &'d dyn Fn(u64) -> bool,
    ) -> Self {
        Self {
            components: &snapshot.components,
            wires: &snapshot.wires,
            buses: &snapshot.buses,
            bus_taps: &snapshot.bus_taps,
            junctions: &snapshot.junctions,
            net_labels: &snapshot.net_labels,
            design_notes: &snapshot.design_notes,
            documentation_shapes: &snapshot.documentation_shapes,
            probes: &snapshot.probes,
            hidden,
        }
    }

    /// A copy, which has no other sheets: nothing in it is hidden. Its
    /// junctions' dots stand on its wires.
    fn of_copy(copied: &'d ClipboardData) -> Self {
        Self {
            components: &copied.components,
            wires: &copied.wires,
            buses: &copied.buses,
            bus_taps: &copied.bus_taps,
            junctions: &[],
            net_labels: &copied.net_labels,
            design_notes: &copied.design_notes,
            documentation_shapes: &copied.documentation_shapes,
            probes: &copied.probes,
            hidden: &|_| false,
        }
    }

    fn parts(self) -> impl Iterator<Item = &'d Component> {
        self.components
            .iter()
            .filter(move |part| !(self.hidden)(part.id))
    }

    fn wires(self) -> impl Iterator<Item = (u64, &'d [Point])> {
        self.wires
            .iter()
            .filter(move |wire| !(self.hidden)(wire.id))
            .map(|wire| (wire.id, wire.points.as_slice()))
    }

    fn buses(self) -> impl Iterator<Item = (u64, &'d [Point])> {
        self.buses
            .iter()
            .filter(move |bus| !(self.hidden)(bus.id))
            .map(|bus| (bus.id, bus.points.as_slice()))
    }

    pub(super) fn labels(self) -> impl Iterator<Item = &'d NetLabel> {
        self.net_labels
            .iter()
            .filter(move |label| !(self.hidden)(label.id))
    }
}

/// The side `label`, not yet in `document`, letters its name on when it is
/// put down there: a placement's ghost reads as the label will
/// ([`placed_label_sides`]).
///
/// `hidden` names the cell view's other sheets' objects, which share the
/// sheet's coordinates but are not what the label stands on. `symbol`
/// gives the authored symbol a library cell instance is drawn with, as the
/// canvas resolves it, so the pin is judged where it is drawn.
pub fn placed_label_side<'s>(
    document: &SchematicDocument,
    label: &NetLabel,
    hidden: impl Fn(u64) -> bool,
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> NetLabelSide {
    if label.kind.supply_glyph().is_some() {
        return label.side;
    }
    let ground = LabelGround::of(document, &hidden);
    let sheet = SheetInk::of(ground, &symbol, name_reach(label));
    side_on(&sheet, ground, label, &symbol)
}

/// Resolve a single ghost or new label. Try the usual sides first. If
/// boxed in, look just beyond the neighbouring runs. Keep the attachment
/// on its original wire and indicate the displacement with a leader.
pub fn placed_label_text<'s>(
    document: &SchematicDocument,
    label: &NetLabel,
    hidden: impl Fn(u64) -> bool,
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> (NetLabelSide, Option<Point>) {
    if label.text_offset.is_some()
        || label.kind.supply_glyph().is_some()
        || !label.drawing.is_native()
    {
        return (label.side, label.text_offset);
    }
    let ground = LabelGround::of(document, &hidden);
    let sheet = SheetInk::of(ground, &symbol, ink::grown(name_reach(label), 40.0));
    let side = side_on(&sheet, ground, label, &symbol);
    if label.kind != super::net_label::NetLabelKind::Local || sheet.is_clear(label, side) {
        return (side, None);
    }
    let mut candidate = label.clone();
    for distance in [10, 20, 30, 40] {
        for (side, dx, dy) in [
            (NetLabelSide::Right, distance, 0),
            (NetLabelSide::Left, -distance, 0),
            (NetLabelSide::BelowRight, distance, 0),
            (NetLabelSide::BelowLeft, -distance, 0),
            (NetLabelSide::Above, 0, -distance),
            (NetLabelSide::Below, 0, distance),
        ] {
            candidate.side = side;
            candidate.text_offset = Some(Point::new(dx, dy));
            if sheet.is_clear(&candidate, side) {
                return (side, candidate.text_offset);
            }
        }
    }
    (side, None)
}

/// The side each of `labels`, just put down in `ground`, letters its name
/// on: away from the pin or wire end it stands on, or the side it has where
/// nothing settles that, and clear of everything drawn there while any side
/// is. Each is judged beside those before it as they stand now. A supply
/// symbol's name follows its symbol and is left out.
pub fn placed_label_sides<'s>(
    ground: LabelGround<'_>,
    labels: &[u64],
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> Vec<(u64, NetLabelSide)> {
    let placed =
        |label: &NetLabel| labels.contains(&label.id) && label.kind.supply_glyph().is_none();
    let reach = (ground
        .labels()
        .filter(|label| placed(label))
        .map(name_reach))
    .reduce(ink::joined);
    let Some(reach) = reach else {
        return Vec::new();
    };
    let sheet = SheetInk::of(ground, &symbol, reach);
    (sheet.names().iter())
        .filter(|name| placed(name.label))
        .map(|name| {
            let label = name.label;
            name.side.set(side_on(&sheet, ground, label, &symbol));
            (label.id, name.side.get())
        })
        .collect()
}

/// Whether the label `id` of `ground` covers nothing there with its name on
/// `side`.
pub(super) fn covers_nothing_on<'s>(
    ground: LabelGround<'_>,
    id: u64,
    side: NetLabelSide,
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> bool {
    (ground.labels().find(|label| label.id == id))
        .is_none_or(|label| SheetInk::of(ground, symbol, name_reach(label)).is_clear(label, side))
}

/// Plan repairs to colliding net names on one sheet. Clear names, imported
/// drawings and supply glyphs keep their author's placement. The index is
/// built once and each accepted turn is visible to the next label.
pub fn arranged_label_sides<'s>(
    ground: LabelGround<'_>,
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> Vec<(u64, NetLabelSide)> {
    let Some(reach) = ground.labels().map(name_reach).reduce(ink::joined) else {
        return Vec::new();
    };
    let sheet = SheetInk::of(ground, symbol, reach);
    let mut changes = Vec::new();
    for name in sheet.names() {
        let label = name.label;
        if sheet.is_clear(label, label.side) {
            continue;
        }
        let side = sheet.clear_side(label, label.side, None);
        // If even the best side collides, keep the author's choice.
        if side != label.side && sheet.is_clear(label, side) {
            name.side.set(side);
            changes.push((label.id, side));
        }
    }
    changes
}

/// The side `label` letters its name on in `ground`, whose ink near it
/// `sheet` holds.
pub(super) fn side_on<'s, S>(
    sheet: &SheetInk<'_, S>,
    ground: LabelGround<'_>,
    label: &NetLabel,
    symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> NetLabelSide
where
    S: Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
{
    let rule = reading_in(ground, label.pos, symbol);
    sheet.clear_side(
        label,
        rule.map_or(label.side, |rule| rule.side),
        rule.map(|rule| rule.away),
    )
}

/// The labels an edit from `before` to `after` changed the ground under,
/// each with the side it reads on now: a label the edit carried onto a pin
/// or a wire end, and one whose pin or wire end it turned or reached from
/// another side. A label the rule settles as it did before keeps the side it
/// has, so a part moved with its labels leaves a side chosen in the
/// Inspector alone, and a turned one does not. A label new in `after` is put
/// down as a placed one is. One on the middle of a wire, open sheet or a
/// rail keeps its side.
///
/// A name that was clear and that the edit drew something on, or carried onto
/// something, stands on a side that is clear, as one put down there does.
///
/// `symbol` gives the authored symbol a library cell instance is drawn
/// with, for both states.
pub fn followed_label_sides<'s>(
    before: LabelGround<'_>,
    after: LabelGround<'_>,
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> Vec<(u64, NetLabelSide)> {
    let changed = ChangedGround::between(before, after, &symbol);
    let conductors = WiresThrough::new(&changed.conductors);
    let is_changed = |at| changed.pins.contains(&at) || !conductors.indices(at).is_empty();
    let stood: HashMap<u64, Point> = before.labels().map(|label| (label.id, label.pos)).collect();
    // Only a label that moved, or one on ground the edit changed, can read
    // another way now.
    let touched: Vec<(&NetLabel, Option<Point>)> = after
        .labels()
        .filter(|label| label.kind.supply_glyph().is_none())
        .map(|label| (label, stood.get(&label.id).copied()))
        .filter(|(label, was)| *was != Some(label.pos) || is_changed(label.pos))
        .collect();
    let mut turned: FastMap<u64, Reading> = FastMap::default();
    let carriage = Carriage::between(before, after);
    let mut reach = carriage.reach(after, &symbol);
    // What each state holds is filed by place once, not walked for every
    // label: a Move of a whole sheet carries every label on it.
    let then = LazyCell::new(|| Standing::of(before, &symbol));
    let now = LazyCell::new(|| Standing::of(after, &symbol));
    for (label, was) in touched {
        let Some(reads) = now.reading_at(label.pos, &symbol) else {
            continue;
        };
        let read = was.and_then(|was| then.reading_at(was, &symbol));
        if read.map(|read| read.side) != Some(reads.side) {
            turned.insert(label.id, reads);
            let own = name_reach(label);
            reach = Some(reach.map_or(own, |reach| ink::joined(reach, own)));
        }
    }
    let Some(reach) = reach else {
        return Vec::new();
    };
    let sheet = SheetInk::of(after, &symbol, reach);
    let covered: FastSet<u64> = (carriage.covered(before, &sheet, &symbol).iter())
        .map(|name| name.label.id)
        .collect();
    (sheet.names().iter())
        .filter_map(|name| {
            let label = name.label;
            let side = if let Some(rule) = turned.get(&label.id) {
                sheet.clear_side(label, rule.side, Some(rule.away))
            } else if covered.contains(&label.id) && !sheet.is_clear(label, label.side) {
                let rule = now.reading_at(label.pos, &symbol);
                sheet.clear_side(label, label.side, rule.map(|rule| rule.away))
            } else {
                return None;
            };
            name.side.set(side);
            (side != label.side).then_some((label.id, side))
        })
        .collect()
}

/// Stand each label of `document` that an edit from `before` turned
/// ([`followed_label_sides`]) on the side it reads on now, judging both
/// states without the objects `before` hides. Says whether any did.
pub fn follow_label_sides<'s>(
    document: &mut SchematicDocument,
    before: LabelGround<'_>,
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> bool {
    let sides = followed_label_sides(before, LabelGround::of(document, before.hidden), symbol);
    stand_labels(document, sides)
}

/// The labels a paste laid down that read on another side than they have,
/// each with that side. `copied` is the copy as it was taken, before R or M
/// turned it while it floated, and `pasted` pairs each copied label's id
/// with the id of the label laid down for it in `landed`.
///
/// A label whose pin or wire end reads the same way where it landed as at
/// its point in the copy keeps the side it was copied with, one chosen in
/// the Inspector included. One the rule reads another way now, because the
/// copy turned or landed on a pin or a wire end, takes the rule's side.
/// Either way a name that would stand on something where it landed takes a
/// side that is clear, as one put down there does.
pub fn pasted_label_sides<'s>(
    copied: &ClipboardData,
    landed: LabelGround<'_>,
    pasted: &[(u64, u64)],
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> Vec<(u64, NetLabelSide)> {
    if pasted.is_empty() {
        return Vec::new();
    }
    let source = LabelGround::of_copy(copied);
    let copies: HashMap<u64, &NetLabel> = source.labels().map(|label| (label.id, label)).collect();
    let copy_of: HashMap<u64, u64> = pasted.iter().map(|&(from, to)| (to, from)).collect();
    let laid = (landed.labels()).filter(|label| copy_of.contains_key(&label.id));
    let Some(reach) = laid.map(name_reach).reduce(ink::joined) else {
        return Vec::new();
    };
    let sheet = SheetInk::of(landed, &symbol, reach);
    let (copy, sheet_now) = (Standing::of(source, &symbol), Standing::of(landed, &symbol));
    (sheet.names().iter())
        .filter_map(|name| {
            let (was, now) = (copies.get(copy_of.get(&name.label.id)?)?, name.label);
            if now.kind.supply_glyph().is_some() {
                return None;
            }
            let then = copy.reading_at(was.pos, &symbol);
            let rule = sheet_now.reading_at(now.pos, &symbol);
            let read = |rule: Option<Reading>| rule.map(|rule| rule.side);
            let turned = rule.filter(|_| read(then) != read(rule));
            let side = if turned.is_none() && sheet.is_clear(now, was.side) {
                was.side
            } else {
                let first = turned.map_or(was.side, |rule| rule.side);
                sheet.clear_side(now, first, rule.map(|rule| rule.away))
            };
            name.side.set(side);
            (name.side.get() != now.side).then_some((now.id, name.side.get()))
        })
        .collect()
}

/// Stand each label a paste laid down in `document` on the side
/// [`pasted_label_sides`] reads for it, judging the drawing without the
/// objects `hidden` names. Says whether any label turned.
pub fn settle_pasted_label_sides<'s>(
    document: &mut SchematicDocument,
    copied: &ClipboardData,
    pasted: &[(u64, u64)],
    hidden: &dyn Fn(u64) -> bool,
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> bool {
    let sides = pasted_label_sides(copied, LabelGround::of(document, hidden), pasted, symbol);
    stand_labels(document, sides)
}

/// Stand each label `sides` names on its side. Says whether any did.
pub(super) fn stand_labels(
    document: &mut SchematicDocument,
    sides: Vec<(u64, NetLabelSide)>,
) -> bool {
    let sides: HashMap<u64, NetLabelSide> = sides.into_iter().collect();
    if sides.is_empty() {
        return false;
    }
    for label in &mut document.net_labels {
        if let Some(side) = sides.get(&label.id) {
            label.side = *side;
        }
    }
    true
}

/// Turn each off-sheet connector whose flag would lie along a wire at its
/// own point, or over the part whose pin it stands on, to run on from the
/// wire's end or the pin, or off the middle of a wire to a side no wire
/// leaves by. One that something reaches from every side stays. `same_sheet`
/// says whether two objects are drawn on one sheet.
pub(super) fn stand_flags_off_wires(
    document: &mut SchematicDocument,
    same_sheet: impl Fn(u64, u64) -> bool,
) {
    let turned = (document.net_labels.iter())
        .filter(|label| label.kind.is_off_sheet())
        .filter_map(|label| {
            let hidden = |id| !same_sheet(label.id, id);
            let ground = LabelGround::of(document, &hidden);
            let mut reached = conductor_runs_at(ground, label.pos);
            reached.extend(
                ground
                    .parts()
                    .filter_map(|part| pin_lead_at(part, None, label.pos)),
            );
            let is_free = |side: &NetLabelSide| {
                !reached
                    .iter()
                    .any(|reach| away_from(Point::origin() - *reach) == *side)
            };
            if is_free(&label.side.along_wire()) {
                return None;
            }
            let rule = reading_in(ground, label.pos, &|_| None);
            let first = rule.map_or(label.side, |rule| rule.side);
            let side = sides_from(label, first, None).find(is_free)?;
            Some((label.id, side))
        })
        .collect::<Vec<_>>();
    stand_labels(document, turned);
}

/// The way a symbol with its pin at `at` stands clear of what reaches that
/// point: `upright` where nothing comes from there, else the first side that
/// is free.
pub(super) fn free_side_at(
    ground: LabelGround<'_>,
    at: Point,
    upright: NetLabelSide,
) -> NetLabelSide {
    let mut reached = conductor_runs_at(ground, at);
    reached.extend(
        ground
            .parts()
            .filter_map(|part| pin_lead_at(part, None, at)),
    );
    [
        upright,
        NetLabelSide::Right,
        NetLabelSide::Left,
        NetLabelSide::Below,
        NetLabelSide::Above,
    ]
    .into_iter()
    .find(|side| {
        !reached
            .iter()
            .any(|reach| away_from(Point::origin() - *reach) == *side)
    })
    .unwrap_or(upright)
}

/// A supply symbol of `glyph` with its pin at `at`, as it stands clear of
/// what reaches that point: upright where nothing is in its way.
pub(super) fn supply_standing_at(
    ground: LabelGround<'_>,
    at: Point,
    glyph: SupplyGlyph,
) -> NetLabelKind {
    let upright = match glyph {
        SupplyGlyph::Down => NetLabelSide::Below,
        _ => NetLabelSide::Above,
    };
    let toward = match free_side_at(ground, at, upright) {
        NetLabelSide::Above => SupplyDirection::Up,
        NetLabelSide::Left => SupplyDirection::Left,
        NetLabelSide::Below => SupplyDirection::Down,
        _ => SupplyDirection::Right,
    };
    NetLabelKind::Supply {
        glyph,
        rotation: toward.rotation_for(glyph),
    }
}

/// What a label can stand on in one state of a drawing, found by place: an
/// edit asks it for many labels at once.
struct Standing<'d> {
    ground: LabelGround<'d>,
    /// The parts by the points their pins end at.
    pins: HashMap<Point, Vec<&'d Component>>,
    wires: WiresThrough<'d>,
}

impl<'d> Standing<'d> {
    fn of<'s>(
        ground: LabelGround<'d>,
        symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> Self {
        let mut pins: HashMap<Point, Vec<&'d Component>> = HashMap::new();
        for part in ground.parts() {
            for (_, tip) in part.terminal_positions_resolved(symbol(part)) {
                pins.entry(tip).or_default().push(part);
            }
        }
        Self {
            ground,
            pins,
            wires: WiresThrough::new(ground.wires),
        }
    }

    /// How a net label at `at` reads there, as [`reading_in`] tells it.
    fn reading_at<'s>(
        &self,
        at: Point,
        symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> Option<Reading> {
        let parts = self.pins.get(&at).into_iter().flatten().copied();
        let wires = (self.wires.indices(at).into_iter())
            .map(|index| &self.ground.wires[index])
            .filter(|wire| !(self.ground.hidden)(wire.id))
            .map(|wire| wire.points.as_slice());
        let buses = self.ground.buses().map(|(_, points)| points);
        reading_from(parts, runs_at(wires.chain(buses), at), at, symbol)
    }
}

/// Where an edit changed what a label can stand on: the pin ends of each
/// part it placed, moved, turned or took away, where they stood and where
/// they stand, and each wire or bus it drew, changed or took away.
#[derive(Default)]
struct ChangedGround {
    pins: HashSet<Point>,
    conductors: Vec<Wire>,
}

impl ChangedGround {
    fn between<'s>(
        before: LabelGround<'_>,
        after: LabelGround<'_>,
        symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> Self {
        let mut changed = Self::default();
        let then: HashMap<u64, &Component> = before.parts().map(|part| (part.id, part)).collect();
        let now: HashMap<u64, &Component> = after.parts().map(|part| (part.id, part)).collect();
        for part in before.parts().chain(after.parts()) {
            if then.get(&part.id) != now.get(&part.id) {
                changed.pins.extend(
                    part.terminal_positions_resolved(symbol(part))
                        .into_iter()
                        .map(|(_, tip)| tip),
                );
            }
        }
        changed.note_conductors(before.wires(), after.wires());
        changed.note_conductors(before.buses(), after.buses());
        changed
    }

    /// Each conductor that differs between `before` and `after`, as it was
    /// and as it is.
    fn note_conductors<'d>(
        &mut self,
        before: impl Iterator<Item = (u64, &'d [Point])>,
        after: impl Iterator<Item = (u64, &'d [Point])>,
    ) {
        let then: HashMap<u64, &[Point]> = before.collect();
        let now: HashMap<u64, &[Point]> = after.collect();
        for (id, points) in then.iter().chain(now.iter()) {
            if then.get(id) != now.get(id) {
                self.conductors.push(Wire::new(*id, points.to_vec()));
            }
        }
    }
}

/// Which way a name reads to stand away from what its label is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reading {
    side: NetLabelSide,
    /// The way from the pin or wire to its end, a unit step.
    away: Point,
}

/// How a net label at `at` reads away from the pin or wire end it stands on
/// in `ground`. `None` where nothing settles it: the middle of a wire, a
/// point things reach from more than one side, or open sheet.
fn reading_in<'s>(
    ground: LabelGround<'_>,
    at: Point,
    symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> Option<Reading> {
    reading_from(ground.parts(), conductor_runs_at(ground, at), at, symbol)
}

/// How a net label at `at` reads away from the pins of `parts` that end
/// there and the conductors that run from it by `runs`.
fn reading_from<'d, 's>(
    parts: impl Iterator<Item = &'d Component>,
    runs: Vec<Point>,
    at: Point,
    symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> Option<Reading> {
    let reading = |side: NetLabelSide, reach: Point| {
        Some(Reading {
            side,
            away: Point::origin() - reach,
        })
    };
    let leads: Vec<Point> = parts
        .filter_map(|component| pin_lead_at(component, symbol(component), at))
        .collect();
    if let Some((&inward, others)) = leads.split_first() {
        // Pins that meet from different sides leave no side clear of them.
        if others.iter().any(|lead| *lead != inward) {
            return None;
        }
        let side = away_from(inward);
        // A name centred over or under a pin would stand on a wire that
        // runs on up or down from it. Read to the right of the wire, on the
        // pin's open side of the line through its point, it is clear of
        // both the wire and the body.
        if side == NetLabelSide::Above && runs.contains(&Point::new(0, -1)) {
            return reading(NetLabelSide::Right, inward);
        }
        if side == NetLabelSide::Below && runs.contains(&Point::new(0, 1)) {
            return reading(NetLabelSide::BelowRight, inward);
        }
        return reading(side, inward);
    }
    let (&first, others) = runs.split_first()?;
    others
        .iter()
        .all(|run| *run == first)
        .then(|| reading(away_from(first), first))
        .flatten()
}

/// The side a name stands on to read away from something that reaches its
/// point from `reach`, a unit step along one axis.
pub(super) fn away_from(reach: Point) -> NetLabelSide {
    match (reach.x, reach.y) {
        (1, _) => NetLabelSide::Left,
        (-1, _) => NetLabelSide::Right,
        (_, 1) => NetLabelSide::Above,
        _ => NetLabelSide::Below,
    }
}

/// The unit step along the axis `reach` mostly runs on, or `None` for no
/// reach at all.
fn unit_step(reach: Point) -> Option<Point> {
    match (
        reach.x.abs() >= reach.y.abs(),
        reach.x.signum(),
        reach.y.signum(),
    ) {
        (true, 0, _) => None,
        (true, x, _) => Some(Point::new(x, 0)),
        (false, _, y) => Some(Point::new(0, y)),
    }
}

/// The way `component`'s lead runs from a pin whose end is at `at` into its
/// body, as a unit step; `None` when no pin of it ends there.
fn pin_lead_at(
    component: &Component,
    symbol: Option<&ResolvedCellSymbol>,
    at: Point,
) -> Option<Point> {
    component
        .terminal_positions_resolved(symbol)
        .iter()
        .any(|(_, tip)| *tip == at)
        .then(|| lead_from(component, symbol, at))
        .flatten()
}

/// The way the lead of `component`'s pin that ends at `at` runs into its
/// body, as a unit step.
///
/// A pin drawn by a symbol, authored or generated, runs in from the edge it
/// is drawn against, turned with the instance. A part drawn from its kind
/// has its leads run from each pin toward the middle of its body.
pub(super) fn lead_from(
    component: &Component,
    symbol: Option<&ResolvedCellSymbol>,
    at: Point,
) -> Option<Point> {
    let world = |offset: Point| component.pos + component.transform_point(offset);
    let drawn =
        component
            .source_symbol()
            .or(symbol
                .filter(|_| component.kind == super::component_type::ComponentType::CellInstance));
    let side = drawn
        .and_then(|symbol| {
            symbol
                .connectable_pins()
                .find(|pin| world(symbol.effective_pin_offset(pin)) == at)
                .map(|pin| pin.side)
        })
        .or_else(|| {
            component
                .library_cell
                .is_some()
                .then(|| component.instance_block_pins())
                .into_iter()
                .flatten()
                .find(|pin| world(pin.offset) == at)
                .map(|pin| pin.side)
        });
    if let Some(side) = side {
        return unit_step(component.transform_point(inward_step(side)));
    }
    let (min_x, min_y, max_x, max_y) = component.bounding_box();
    let middle = Point::new(min_x + (max_x - min_x) / 2, min_y + (max_y - min_y) / 2);
    unit_step(middle - at)
}

/// The ways the wires and buses that meet `at` run from it, each a unit
/// step: one for an end, both ways along one that `at` stands in the middle
/// of.
fn conductor_runs_at(ground: LabelGround<'_>, at: Point) -> Vec<Point> {
    let conductors = ground.wires().chain(ground.buses());
    runs_at(conductors.map(|(_, points)| points), at)
}

/// The ways those of `conductors` that meet `at` run from it.
fn runs_at<'p>(conductors: impl Iterator<Item = &'p [Point]>, at: Point) -> Vec<Point> {
    let mut runs = Vec::new();
    for points in conductors {
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if a == b {
                continue;
            }
            if a == at {
                runs.extend(unit_step(b - at));
            } else if b == at {
                runs.extend(unit_step(a - at));
            } else if strictly_between(a, b, at) {
                runs.extend(unit_step(a - at));
                runs.extend(unit_step(b - at));
            }
        }
    }
    runs
}

/// Whether `at` lies on the segment from `a` to `b`, short of either end.
fn strictly_between(a: Point, b: Point, at: Point) -> bool {
    let (ax, ay) = (i64::from(a.x), i64::from(a.y));
    let (bx, by) = (i64::from(b.x), i64::from(b.y));
    let (px, py) = (i64::from(at.x), i64::from(at.y));
    let cross = (bx - ax) * (py - ay) - (by - ay) * (px - ax);
    if cross != 0 {
        return false;
    }
    let along = (px - ax) * (bx - ax) + (py - ay) * (by - ay);
    let length = (bx - ax) * (bx - ax) + (by - ay) * (by - ay);
    along > 0 && along < length
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;
    use crate::schematic::functional_catalog::{functional_library_binding, functional_part};
    use crate::schematic::rotation::Rotation;
    use rspice_design_model::design_management::CrossSheetPortDirection;

    #[test]
    fn a_boxed_in_name_can_stand_beyond_parallel_wires() {
        let mut doc = SchematicDocument::default();
        for (id, y) in [(1, -10), (2, 0), (3, 10)] {
            doc.wires
                .push(Wire::segment(id, Point::new(-100, y), Point::new(100, y)));
        }
        let mut label = NetLabel::new(4, Point::origin(), "SCLK");
        let (side, offset) = placed_label_text(&doc, &label, |_| false, |_| None);
        assert!(offset.is_some());
        label.side = side;
        label.text_offset = offset;
        doc.net_labels.push(label.clone());
        assert!(arranged_label_sides(LabelGround::of(&doc, &|_| false), |_| None).is_empty());
        assert_eq!(
            placed_label_text(&doc, &label, |_| false, |_| None),
            (side, offset)
        );
        assert_eq!(label.pos, Point::origin());
    }

    fn op_amp(rotation: Rotation) -> Component {
        let descriptor = functional_part("rspice.functional.opamp").expect("the shipped op-amp");
        let mut part = Component::new(1, ComponentType::CellInstance, Point::new(200, 200));
        part.rotation = rotation;
        part.library_cell = Some(functional_library_binding(descriptor));
        part
    }

    fn sheet(components: Vec<Component>, wires: Vec<Wire>) -> SchematicDocument {
        SchematicDocument {
            components,
            wires,
            ..SchematicDocument::default()
        }
    }

    /// How a label at `at` reads away from what it stands on.
    fn side(document: &SchematicDocument, at: Point) -> Option<NetLabelSide> {
        let ground = LabelGround::of(document, &|_| false);
        reading_in(ground, at, &|_| None).map(|rule| rule.side)
    }

    /// The pin ends of `part` at the far left, far right, top and bottom of
    /// its turned body.
    fn extreme_pins(part: &Component) -> [Point; 4] {
        let tips: Vec<Point> = part
            .terminal_positions_resolved(None)
            .into_iter()
            .map(|(_, tip)| tip)
            .collect();
        let by = |key: fn(&Point) -> i32| {
            let lowest = tips.iter().copied().min_by_key(key).expect("pins");
            let highest = tips.iter().copied().max_by_key(key).expect("pins");
            (lowest, highest)
        };
        let (left, right) = by(|tip| tip.x);
        let (top, bottom) = by(|tip| tip.y);
        [left, right, top, bottom]
    }

    /// A label put on a pin reads away from the body: left of a pin that
    /// points left, right of one that points right, over one that points up
    /// and under one that points down, however the part is turned.
    #[test]
    fn a_label_on_a_pin_reads_away_from_the_body() {
        for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
            let part = op_amp(rotation);
            let [left, right, top, bottom] = extreme_pins(&part);
            let document = sheet(vec![part], Vec::new());
            for (pin, expected) in [
                (left, NetLabelSide::Left),
                (right, NetLabelSide::Right),
                (top, NetLabelSide::Above),
                (bottom, NetLabelSide::Below),
            ] {
                assert_eq!(
                    side(&document, pin),
                    Some(expected),
                    "{rotation:?}: the label on {pin:?}"
                );
            }
        }
    }

    /// A part drawn from its kind has its leads run in toward its middle: a
    /// resistor lying down takes names left and right of its ends, and stood
    /// up, over its top and under its foot.
    #[test]
    fn a_label_on_a_kind_drawn_parts_pin_reads_away_from_its_middle() {
        for (rotation, first, second) in [
            (Rotation::R0, NetLabelSide::Left, NetLabelSide::Right),
            (Rotation::R90, NetLabelSide::Above, NetLabelSide::Below),
        ] {
            let mut resistor = Component::new(2, ComponentType::Resistor, Point::new(100, 100));
            resistor.rotation = rotation;
            let tips: Vec<Point> = resistor
                .terminal_positions()
                .into_iter()
                .map(|(_, tip)| tip)
                .collect();
            let document = sheet(vec![resistor], Vec::new());
            assert_eq!(side(&document, tips[0]), Some(first), "{rotation:?}");
            assert_eq!(side(&document, tips[1]), Some(second), "{rotation:?}");
        }
    }

    /// A label on the end of a wire reads away from the way the wire runs;
    /// one on its middle, or at a corner, is not settled and keeps its side.
    #[test]
    fn a_label_on_a_wire_end_reads_away_from_the_wire_and_one_on_its_middle_is_unsettled() {
        let document = sheet(
            Vec::new(),
            vec![
                Wire::new(1, vec![Point::new(0, 0), Point::new(100, 0)]),
                Wire::new(2, vec![Point::new(300, 0), Point::new(300, 100)]),
                Wire::new(
                    3,
                    vec![Point::new(500, 0), Point::new(600, 0), Point::new(600, 100)],
                ),
            ],
        );
        assert_eq!(side(&document, Point::new(0, 0)), Some(NetLabelSide::Left));
        assert_eq!(
            side(&document, Point::new(100, 0)),
            Some(NetLabelSide::Right)
        );
        assert_eq!(
            side(&document, Point::new(300, 0)),
            Some(NetLabelSide::Above)
        );
        assert_eq!(
            side(&document, Point::new(300, 100)),
            Some(NetLabelSide::Below)
        );
        assert_eq!(side(&document, Point::new(50, 0)), None, "middle of a run");
        assert_eq!(
            side(&document, Point::new(300, 40)),
            None,
            "middle of a rise"
        );
        assert_eq!(side(&document, Point::new(600, 0)), None, "a corner");
        assert_eq!(side(&document, Point::new(800, 0)), None, "open sheet");
    }

    /// A wire run on from a pin leaves a pin's name on the side away from
    /// the body. Over a pin pointing up, the wire would run through a
    /// centred name, so the name stands to its right, above the pin.
    #[test]
    fn a_wire_run_on_from_a_pin_keeps_the_name_off_the_body_and_the_wire() {
        let part = op_amp(Rotation::R0);
        let [left, _, top, _] = extreme_pins(&part);
        let document = sheet(
            vec![part],
            vec![
                Wire::new(1, vec![left, Point::new(left.x - 40, left.y)]),
                Wire::new(2, vec![top, Point::new(top.x, top.y - 40)]),
            ],
        );
        assert_eq!(side(&document, left), Some(NetLabelSide::Left));
        assert_eq!(side(&document, top), Some(NetLabelSide::Right));
    }

    fn label(id: u64, at: Point, side: NetLabelSide) -> NetLabel {
        NetLabel {
            side,
            ..NetLabel::new(id, at, format!("n{id}"))
        }
    }

    /// The ends of `part`, ordered left to right, then top to bottom.
    fn ends(part: &Component) -> [Point; 2] {
        let mut ends: Vec<Point> = part
            .terminal_positions()
            .into_iter()
            .map(|(_, end)| end)
            .collect();
        ends.sort_by_key(|end| (end.x, end.y));
        [ends[0], ends[1]]
    }

    fn follow(
        before: &SchematicDocument,
        after: &SchematicDocument,
        hidden: impl Fn(u64) -> bool,
    ) -> Vec<(u64, NetLabelSide)> {
        followed_label_sides(
            LabelGround::of(before, &hidden),
            LabelGround::of(after, &hidden),
            |_| None,
        )
    }

    /// What is filed by place answers for every point as a walk over the
    /// whole sheet does: on pins, on a wire's ends, middle and corners, on a
    /// slanted wire, on a bus, and with an object of another sheet there.
    #[test]
    fn a_reading_found_by_place_is_the_one_a_walk_over_the_sheet_gives() {
        let (across, down) = (Point::new(40, 0), Point::new(0, 40));
        let mut document = SchematicDocument::default();
        for id in 0..12 {
            let at = Point::new(100 + 120 * (id as i32 % 4), 100 + 120 * (id as i32 / 4));
            let mut part = Component::new(id + 1, ComponentType::Resistor, at);
            part.rotation = [Rotation::R0, Rotation::R90, Rotation::R180][id as usize % 3];
            let [first, last] = ends(&part);
            document.components.push(part);
            let points = match id % 4 {
                0 => vec![last, last + across],
                1 => vec![first - down, first, first + across],
                2 => vec![last, last + across, last + across + down],
                _ => vec![first, first + across + down],
            };
            document.wires.push(Wire::new(id + 101, points));
        }
        let corner = Point::new(60, 460);
        let along = vec![corner, corner + across, corner + across + down];
        (document.buses).push(Bus::new(201, along, None).expect("a bus"));
        for hidden in [u64::MAX, 3, 102] {
            let hidden = move |id: u64| id == hidden;
            let ground = LabelGround::of(&document, &hidden);
            let standing = Standing::of(ground, &|_| None);
            let mut read = 0;
            for step in 0..3600 {
                let at = Point::new(step % 60 * 10, step / 60 * 10);
                let walked = reading_in(ground, at, &|_| None);
                assert_eq!(standing.reading_at(at, &|_| None), walked, "{at:?}");
                read += usize::from(walked.is_some());
            }
            assert!(read > 20, "{read} points read some way");
        }
    }

    /// A part carried with its labels leaves their sides alone, a side
    /// chosen by hand included. Stood up under them, it turns both: the
    /// hand-set one too, since its own pin turned.
    #[test]
    fn an_edit_turns_a_label_only_where_it_turns_the_ground_under_it() {
        let lying = Component::new(1, ComponentType::Resistor, Point::new(100, 100));
        let [left, right] = ends(&lying);
        let before = SchematicDocument {
            components: vec![lying.clone()],
            net_labels: vec![
                label(10, left, NetLabelSide::Left),
                label(11, right, NetLabelSide::Above),
            ],
            ..SchematicDocument::default()
        };

        let step = Point::new(200, 40);
        let mut carried = before.clone();
        carried.components[0].pos = lying.pos + step;
        for label in &mut carried.net_labels {
            label.pos = label.pos + step;
        }
        assert!(follow(&before, &carried, |_| false).is_empty());

        let mut stood = before.clone();
        stood.components[0].rotation = Rotation::R90;
        let [top, bottom] = ends(&stood.components[0]);
        assert!(top.y < bottom.y, "stood up");
        (stood.net_labels[0].pos, stood.net_labels[1].pos) = (top, bottom);
        assert_eq!(
            follow(&before, &stood, |_| false),
            [(10, NetLabelSide::Above), (11, NetLabelSide::Below)]
        );
    }

    /// A label new to the drawing is put down as a placed one is. One on
    /// the middle of a wire or on open sheet keeps its side, and a part on
    /// another sheet is not under a label that shares its point.
    #[test]
    fn a_new_label_takes_the_rule_and_another_sheets_part_is_not_its_ground() {
        let part = Component::new(1, ComponentType::Resistor, Point::new(100, 100));
        let [left, right] = ends(&part);
        // A second resistor whose left end meets the first one's right end,
        // on another sheet.
        let mut beside = part.clone();
        beside.id = 2;
        beside.pos = right + (right - part.pos);
        assert_eq!(ends(&beside)[0], right);
        let before = SchematicDocument {
            components: vec![part, beside],
            wires: vec![Wire::new(5, vec![Point::new(400, 0), Point::new(600, 0)])],
            ..SchematicDocument::default()
        };
        let mut after = before.clone();
        after.net_labels = vec![
            label(10, left, NetLabelSide::Right),
            label(11, Point::new(500, 0), NetLabelSide::Above),
            label(12, Point::new(800, 800), NetLabelSide::Below),
            label(13, right, NetLabelSide::Left),
        ];
        assert_eq!(
            follow(&before, &after, |_| false),
            [(10, NetLabelSide::Left)],
            "the ends that meet at label 13 leave it no side"
        );
        assert_eq!(
            follow(&before, &after, |id| id == 2),
            [(10, NetLabelSide::Left), (13, NetLabelSide::Right)]
        );
    }

    fn connector(id: u64, at: Point) -> NetLabel {
        let direction = CrossSheetPortDirection::InOut;
        NetLabel::off_sheet(id, at, format!("n{id}"), direction)
    }

    /// An off-sheet connector's flag runs on from the end of its wire or pin,
    /// and stands off a wire that goes on both ways, whether it is put down
    /// there or read from a drawing that stood its name over the wire.
    #[test]
    fn a_flag_runs_on_from_its_wire_and_never_along_it() {
        let lying = Component::new(1, ComponentType::Resistor, Point::new(100, 300));
        let mut stood = Component::new(2, ComponentType::Resistor, Point::new(400, 300));
        stood.rotation = Rotation::R90;
        let ([left, right], [top, bottom]) = (ends(&lying), ends(&stood));
        let sheet = SchematicDocument {
            components: vec![lying, stood],
            wires: vec![
                line(5, (0, 0), (200, 0)),
                line(6, (300, 0), (300, 200)),
                // Up from a pin that points right.
                line(7, (right.x, right.y), (right.x, right.y - 60)),
                // Two wires that cross on a dot.
                line(8, (600, 100), (700, 100)),
                line(9, (650, 50), (650, 150)),
            ],
            ..SchematicDocument::default()
        };
        let cases = [
            (Point::new(0, 0), NetLabelSide::Left),
            (Point::new(200, 0), NetLabelSide::Right),
            (Point::new(100, 0), NetLabelSide::Above),
            (Point::new(300, 0), NetLabelSide::Above),
            (Point::new(300, 200), NetLabelSide::Below),
            (Point::new(300, 100), NetLabelSide::Right),
            (left, NetLabelSide::Left),
            (right, NetLabelSide::Right),
            (top, NetLabelSide::Above),
            (bottom, NetLabelSide::Below),
        ];
        for (at, side) in cases {
            let mut placed = sheet.clone();
            placed.net_labels.push(connector(20, at));
            let ground = LabelGround::of(&placed, &|_| false);
            assert_eq!(
                placed_label_sides(ground, &[20], |_| None),
                [(20, side)],
                "at {at:?}"
            );
        }

        let mut stored = sheet;
        let places = [(100, 0), (200, 0), (300, 100), (300, 200), (650, 100)];
        stored.net_labels = (places.into_iter())
            .map(|(x, y)| Point::new(x, y))
            .chain([left, right])
            .zip(30..)
            .map(|(at, id)| connector(id, at))
            .collect();
        stored.net_labels[2].side = NetLabelSide::BelowRight;
        stored.net_labels[3].side = NetLabelSide::Above;
        // Another sheet's wire runs on from where the second one stands.
        stored.wires.push(line(40, (200, 0), (400, 0)));
        let mut opened = crate::schematic::owned::Schematic::from_loaded_document(stored);
        opened.stand_flags_off_wires(|one, other| (one == 40) == (other == 40));
        let sides = (opened.document().net_labels.iter())
            .map(|label| label.side)
            .collect::<Vec<_>>();
        assert_eq!(
            sides,
            [
                NetLabelSide::Above,
                NetLabelSide::Right,
                NetLabelSide::BelowRight,
                NetLabelSide::Below,
                NetLabelSide::Right,
                NetLabelSide::Left,
                NetLabelSide::Right,
            ],
            "a flag clear of its wire stays, and so does one with no way out"
        );
    }

    /// A wire drawn on from the end a flag stands on turns the flag off it.
    #[test]
    fn a_flag_gives_way_to_a_wire_drawn_on_from_its_point() {
        let before = SchematicDocument {
            wires: vec![line(5, (0, 0), (200, 0))],
            net_labels: vec![connector(20, Point::new(200, 0))],
            ..SchematicDocument::default()
        };
        let mut after = before.clone();
        after.wires.push(line(6, (200, 0), (400, 0)));
        assert_eq!(
            follow(&before, &after, |_| false),
            [(20, NetLabelSide::Above)]
        );
    }

    /// A name of ten letters at `at`.
    fn long_name(id: u64, at: Point) -> NetLabel {
        NetLabel::new(id, at, "A_LONG_NET".to_owned())
    }

    fn line(id: u64, from: (i32, i32), to: (i32, i32)) -> Wire {
        Wire::new(id, vec![Point::new(from.0, from.1), Point::new(to.0, to.1)])
    }

    #[test]
    fn arranging_names_repairs_only_collisions_on_the_visible_sheet() {
        let mut drawing = sheet(
            vec![],
            vec![
                line(1, (-100, -10), (100, -10)),
                line(2, (-100, 0), (100, 0)),
            ],
        );
        drawing.net_labels = vec![
            label(3, Point::origin(), NetLabelSide::Right),
            label(4, Point::new(200, 0), NetLabelSide::BelowLeft),
            label(5, Point::origin(), NetLabelSide::Above),
        ];
        let repair = |doc: &SchematicDocument| {
            arranged_label_sides(LabelGround::of(doc, &|id| id == 5), |_| None)
        };
        let changes = repair(&drawing);
        assert_eq!(changes, [(3, NetLabelSide::BelowRight)]);
        assert!(stand_labels(&mut drawing, changes));
        assert_eq!(drawing.net_labels[0].pos, Point::origin());
        assert!(repair(&drawing).is_empty());
    }

    #[test]
    fn a_name_put_down_takes_the_nearest_clear_side_or_the_one_it_covers_least_on() {
        let origin = Point::origin();
        let placed = |wires: Vec<Wire>| {
            let document = sheet(vec![], wires);
            placed_label_side(&document, &long_name(9, origin), |_| false, |_| None)
        };
        assert_eq!(placed(vec![]), NetLabelSide::Right);
        // Past the end of a wire that comes from the left, with another wire
        // over it: under the line, still to the right.
        let over = line(2, (40, -40), (40, -2));
        assert_eq!(
            placed(vec![line(1, (-100, 0), (0, 0)), over.clone()]),
            NetLabelSide::BelowRight
        );
        // Nothing says which way to read, and only the left side is clear.
        let right = line(3, (24, -40), (24, 40));
        assert_eq!(placed(vec![right.clone()]), NetLabelSide::Left);
        // Every side is crossed, the left by one wire and the rest by more.
        assert_eq!(
            placed(vec![
                right,
                line(4, (28, -40), (28, 40)),
                line(5, (-20, -40), (-20, 40)),
            ]),
            NetLabelSide::Left
        );
    }

    /// The bias and supply pins of a transconductance amplifier end side by
    /// side. The supply's name stands by its own pin rather than level with
    /// the bias pin, unless that is the only clear side or the one a copied
    /// label has.
    #[test]
    fn a_name_stands_by_its_own_pin_and_not_in_line_with_the_next_one() {
        let descriptor = functional_part("rspice.functional.ota").expect("the shipped amplifier");
        let mut part = Component::new(1, ComponentType::CellInstance, Point::new(300, 300));
        part.library_cell = Some(functional_library_binding(descriptor));
        let placed = |part: &Component, at: Point, wires: Vec<Wire>| {
            let ends = part.terminal_positions();
            assert!(ends.iter().any(|(_, end)| *end == at), "{ends:?}");
            let document = sheet(vec![part.clone()], wires);
            let label = NetLabel::new(9, at, "vss".to_owned());
            placed_label_side(&document, &label, |_| false, |_| None)
        };
        assert_eq!(
            placed(&part, Point::new(300, 320), vec![]),
            NetLabelSide::Below
        );
        part.rotation = Rotation::R90;
        let supply = Point::new(280, 300);
        assert_eq!(placed(&part, supply, vec![]), NetLabelSide::BelowLeft);
        let below = line(2, (200, 312), (288, 312));
        assert_eq!(placed(&part, supply, vec![below]), NetLabelSide::Left);

        let copied = ClipboardData {
            components: vec![part.clone()],
            net_labels: vec![label(3, supply, NetLabelSide::Left)],
            ..ClipboardData::default()
        };
        let mut landed = sheet(vec![part], vec![]);
        landed.net_labels = vec![label(7, supply, NetLabelSide::Left)];
        let ground = LabelGround::of(&landed, &|_| false);
        assert_eq!(
            pasted_label_sides(&copied, ground, &[(3, 7)], |_| None),
            vec![]
        );
    }

    /// A pasted name keeps a hand-picked side if the drawing leaves room.
    /// At the pin the resistor artwork clears the letters, but the solid
    /// bounding box used without artwork covers them. Beyond the end of
    /// the lead the name is clear in both builds.
    #[test]
    fn a_pasted_name_keeps_a_side_it_covers_nothing_on() {
        let mut part = Component::new(1, ComponentType::Resistor, Point::new(100, 100));
        part.name = "R1".to_owned();
        let (_, end) = part.terminal_positions()[1];
        for (at, clear) in [
            (end, cfg!(feature = "symbol-artwork")),
            (Point::new(end.x + 40, end.y), true),
        ] {
            let named = |id| NetLabel {
                side: NetLabelSide::Above,
                ..NetLabel::new(id, at, "out".to_owned())
            };
            let copied = ClipboardData {
                components: vec![part.clone()],
                net_labels: vec![named(2)],
                ..ClipboardData::default()
            };
            let mut landed = sheet(vec![part.clone()], vec![]);
            landed.net_labels = vec![named(7)];
            let ground = LabelGround::of(&landed, &|_| false);
            let label = &landed.net_labels[0];
            let ink = SheetInk::of(ground, |_: &Component| None, name_reach(label));
            assert_eq!(ink.is_clear(label, label.side), clear);
            let changes = pasted_label_sides(&copied, ground, &[(2, 7)], |_| None);
            if clear {
                assert_eq!(changes, vec![]);
            } else {
                assert_eq!(changes, vec![(7, NetLabelSide::Right)]);
            }
        }
    }

    /// Two wires a grid step apart, each with its net's name at its end: a
    /// name put down there covers neither wire. The other wire drawn only
    /// afterwards, the name that was there gives way to it, whether it read
    /// past its wire's end or over its middle.
    #[test]
    fn a_name_leaves_a_wire_drawn_beside_it() {
        let own = line(1, (0, 0), (60, 0));
        let above = line(2, (0, -10), (120, -10));
        let clear = |document: &SchematicDocument, label: &NetLabel| {
            let ground = LabelGround::of(document, &|_| false);
            let sheet = SheetInk::of(ground, |_: &Component| None, name_reach(label));
            sheet.is_clear(label, label.side)
        };
        for at in [Point::new(60, 0), Point::new(30, 0)] {
            let mut before = sheet(vec![], vec![own.clone()]);
            let mut name = NetLabel::new(9, at, "A".to_owned());
            name.side = placed_label_side(&before, &name, |_| false, |_| None);
            before.net_labels = vec![name.clone()];
            assert!(clear(&before, &name));

            let mut after = before.clone();
            after.wires.push(above.clone());
            assert!(!clear(&after, &name), "{at:?}: the wire is on the name");
            let sides = follow(&before, &after, |_| false);
            let [(9, side)] = sides[..] else {
                panic!("{at:?}: {sides:?}");
            };
            name.side = side;
            assert!(clear(&after, &name), "{at:?}: {side:?}");
            // Put down last, it goes to a clear side at once.
            name.side = placed_label_side(&after, &NetLabel::new(9, at, "A"), |_| false, |_| None);
            assert!(clear(&after, &name), "{at:?}: {:?}", name.side);
        }
    }

    /// A part carried onto a name turns the name, and a name that already
    /// stood on something, where its author put it, stays.
    #[test]
    fn a_name_leaves_a_part_moved_onto_it_and_stays_where_it_was_stood() {
        let part = Component::new(1, ComponentType::Resistor, Point::new(400, 0));
        let wires = vec![line(2, (-60, 0), (0, 0)), line(3, (300, 0), (360, 0))];
        let mut before = sheet(vec![part], wires);
        before.net_labels = vec![label(9, Point::origin(), NetLabelSide::Right)];
        let mut after = before.clone();
        after.components[0].pos = Point::new(24, -8);
        let sides = follow(&before, &after, |_| false);
        assert!(
            matches!(sides[..], [(9, side)] if side != NetLabelSide::Right),
            "{sides:?}"
        );

        // On another sheet it is not in the way.
        assert_eq!(follow(&before, &after, |id| id == 1), []);

        // The part stood on the name before, and a wire is drawn there too.
        let mut drawn = after.clone();
        drawn.wires.push(line(4, (16, -40), (16, 40)));
        assert_eq!(follow(&after, &drawn, |_| false), []);
    }

    #[test]
    fn a_pasted_name_takes_a_clear_side_where_it_lands() {
        let copied = ClipboardData {
            net_labels: vec![long_name(1, Point::origin())],
            ..ClipboardData::default()
        };
        let landed = |wires: Vec<Wire>| {
            let mut document = sheet(vec![], wires);
            document.net_labels.push(long_name(7, Point::new(100, 0)));
            let ground = LabelGround::of(&document, &|_| false);
            pasted_label_sides(&copied, ground, &[(1, 7)], |_| None)
        };
        assert_eq!(landed(vec![]), vec![]);
        assert_eq!(
            landed(vec![line(2, (124, -40), (124, 40))]),
            vec![(7, NetLabelSide::Left)]
        );
    }
}
