//! Where a schematic's text stands, in world units.
//!
//! The canvas and the printed page each place an instance's name and value, a
//! net label's name and flag, a bus declaration, a tap's bit slice and a
//! probe's reference through this one layout, so a reviewer finds every label
//! in the same place on screen, in an export and on paper. It is pure
//! geometry: a renderer scales and offsets it into its own space and sets the
//! type itself.

use rspice_design_model::{Point, design_management::CrossSheetPortDirection};

use super::{
    bus::{Bus, BusTap},
    component::Component,
    component_type::ComponentType,
    ground_glyph::OPEN_PIN_HALF_WORLD,
    label_position::InstanceText,
    net_label::{
        ARTWORK_UNITS_PER_WORLD, LabelOutline, NetLabel, NetLabelDrawing, NetLabelSide,
        SupplyDirection, SupplyGlyph,
    },
};
use crate::symbol::SymbolDocument;

mod instance;

/// An instance name's type size, in world units.
pub const INSTANCE_NAME_WORLD: f32 = 10.0;
/// An instance value's type size, in world units.
pub const INSTANCE_VALUE_WORLD: f32 = 9.0;
/// The small electrical text: bus declarations, tap slices, probe
/// references.
pub const SMALL_TEXT_WORLD: f32 = 9.0;

/// A bus declaration's clearance from the centreline, across or above it.
pub const BUS_DECLARATION_OFFSET: LayoutPoint = LayoutPoint::new(8.0, -8.0);
/// A tap slice's bottom-left corner, from the tap's connection point.
pub const TAP_SLICE_OFFSET: LayoutPoint = LayoutPoint::new(5.0, -7.0);
/// A probe reference's bottom-left corner, from the probe's position.
pub const PROBE_LABEL_OFFSET: LayoutPoint = LayoutPoint::new(13.0, -9.0);

/// The type size, in world units, of text another tool's drawing letters at
/// that tool's standard size: what stands in the same proportion to the
/// drawing's scaled geometry as it does in that tool.
pub const IMPORTED_TEXT_WORLD: u16 = 15;

/// A net label's type size, in world units.
pub const NET_LABEL_FONT_WORLD: f32 = 11.0;
/// The estimated advance of one glyph of a net label's name, in world units.
pub const NET_LABEL_GLYPH_WIDTH_WORLD: f32 = 6.7;
/// Half the diagonal of a net label's attachment diamond, in world units.
pub const NET_LABEL_DIAMOND_HALF_WORLD: f32 = 2.25;
/// What a net label with a blank name reads.
pub const UNNAMED_NET_LABEL: &str = "<unnamed>";
/// The type size, in world units, of an off-sheet connector's name: under a
/// part's value's, so that with its flag it weighs no more than the parts'
/// own texts beside it.
pub const CONNECTOR_NAME_WORLD: f32 = 8.0;
/// The type size, in world units, of where a connector's partners stand,
/// beside a name of [`CONNECTOR_NAME_WORLD`].
pub const PARTNER_REFERENCE_WORLD: f32 = 7.0;

pub(super) const NET_LABEL_OFFSET: LayoutPoint = LayoutPoint::new(7.0, -5.0);
/// Air between a wire's end and a name lettered beyond it: the name all but
/// meets the wire, as LTspice sets it.
const LETTERED_NAME_ACROSS_WORLD: f32 = 1.0;
/// Air between a wire's end and a name lettered over or under it.
const LETTERED_NAME_ABOVE_WORLD: f32 = 3.0;
/// Plex's cap height and descent, in em.
pub(crate) const CAP_HEIGHT_EM: f32 = 0.698;
const DESCENT_EM: f32 = 0.275;
/// How far clear of its wire KiCad stands a label's name, in capitals:
/// its text offset, 0.15 of the height, and its pen.
const OVER_WIRE_CLEARANCE: f32 = 0.27;
/// How far a supply symbol's stem runs from its pin: one grid pitch.
pub const SUPPLY_STEM_WORLD: f32 = 10.0;
/// Half the width of a supply symbol's bar.
pub const SUPPLY_BAR_HALF_WORLD: f32 = 7.0;
/// Half the width, and the depth, of a supply arrow's head.
const SUPPLY_ARROW_HALF_WORLD: f32 = 4.0;
const SUPPLY_ARROW_DEPTH_WORLD: f32 = 5.0;
/// Air between the bar or arrow tip and the rail's name.
const SUPPLY_NAME_GAP_WORLD: f32 = 2.0;
/// Air between the far end of a connector's flag and where its partners
/// stand.
const PARTNER_REFERENCE_GAP_WORLD: f32 = 4.0;
/// Air between the side of a connector's flag and the line its partners stand
/// on beside it.
const PARTNER_REFERENCE_BESIDE_WORLD: f32 = 3.0;
/// One em of a line box: Plex's ascent plus descent.
pub const LINE_BOX_EM: f32 = 1.3;
/// Plex's ascent, in em: a line's baseline sits this far below its top.
pub const TEXT_ASCENT_EM: f32 = 1.025;
/// A run's estimated advance per glyph, in em: wide enough for Plex Sans and
/// Plex Mono alike, so a box built on it holds the text it stands for.
pub const GLYPH_ADVANCE_EM: f32 = 0.62;

/// A point in whatever linear space the caller evaluates the layout in:
/// world units, screen points or page units.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LayoutPoint {
    pub x: f32,
    pub y: f32,
}

impl LayoutPoint {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// An axis-aligned box in the same space as its points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutRect {
    pub min: LayoutPoint,
    pub max: LayoutPoint,
}

impl LayoutRect {
    pub fn width(&self) -> f32 {
        self.max.x - self.min.x
    }

    pub fn height(&self) -> f32 {
        self.max.y - self.min.y
    }

    pub fn center(&self) -> LayoutPoint {
        LayoutPoint::new(
            (self.min.x + self.max.x) * 0.5,
            (self.min.y + self.max.y) * 0.5,
        )
    }
}

/// Which end of a run of text, on one axis, sits on its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum TextEdge {
    /// The left or top edge.
    Start,
    Center,
    /// The right or bottom edge.
    End,
}

/// A run of text's anchor and how the text hangs off it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedText {
    pub anchor: LayoutPoint,
    pub horizontal: TextEdge,
    pub vertical: TextEdge,
    /// The run reads upward, turned a quarter counter-clockwise about its
    /// anchor, as LTspice letters a vertical window: `horizontal` is then
    /// the edge along its reading and `vertical` the edge across it.
    pub upward: bool,
}

impl PlacedText {
    const fn new(anchor: LayoutPoint, horizontal: TextEdge, vertical: TextEdge) -> Self {
        Self {
            anchor,
            horizontal,
            vertical,
            upward: false,
        }
    }
}

/// Where a primitive's name and value stand.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InstanceLabelLayout {
    pub name: PlacedText,
    pub value: PlacedText,
}

/// The type an instance's value is set in (D1 section 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueClass {
    /// A part's value or a cell's name: Plex Sans Regular in the dim text
    /// ink. It hides below the legibility floor.
    Value,
    /// A port's name, which is an electrical name like a net label's: Plex
    /// Mono Medium in the net-label ink. It greeks below the legibility floor
    /// rather than vanishing, so a zoomed-out sheet still shows a name there.
    NetName,
}

impl ValueClass {
    /// The class's type size, in world units.
    pub const fn size_world(self) -> f32 {
        match self {
            Self::Value => INSTANCE_VALUE_WORLD,
            Self::NetName => NET_LABEL_FONT_WORLD,
        }
    }
}

/// The class an instance's value is lettered in: a port's value is the name
/// of the net it carries across the sheet, so it reads as a net name does;
/// every other part's is an instance value. The canvas and the printed page
/// both ask here.
pub fn instance_value_class(component: &Component) -> ValueClass {
    if component.kind == ComponentType::Port {
        ValueClass::NetName
    } else {
        ValueClass::Value
    }
}

/// Where an instance's name and value stand, clear of its turned body, of its
/// leads and of a wire running on from any of them: above and below when its
/// pins run across, left and right when they run up and down, and one over
/// the other on the drain's side of an unturned transistor. The text itself
/// stays upright, and no place depends on what either text says.
///
/// Linear in `origin` and `scale`: `origin` is the instance's position and
/// `scale` the size of one world unit in the caller's space, so the canvas
/// evaluates it in screen points and an export in page units.
///
/// A name or value a drawing placed stands where it was placed.
pub fn instance_label_layout(
    origin: LayoutPoint,
    scale: f32,
    component: &Component,
) -> InstanceLabelLayout {
    let mut layout = instance::automatic(origin, scale, component);
    if let Some(name) = component.name_label_pos.placed_text(origin, scale) {
        layout.name = name;
    }
    if let Some(value) = component.value_label_pos.placed_text(origin, scale) {
        layout.value = value;
    }
    layout
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_name_clears_both_ends_in_either_drawing_direction() {
        use super::super::bus::BusDeclaration;
        let mut bus = Bus::new(
            1,
            vec![Point::new(0, 0), Point::new(120, 0), Point::new(120, 10)],
            Some(BusDeclaration::parse("RX[7:0]").unwrap()),
        )
        .unwrap();
        let placed = bus_declaration_placement(&bus).unwrap();
        let name = text_box(placed, "RX[7:0]", SMALL_TEXT_WORLD);
        assert!(name.min.x > 0.0 && name.max.x < 120.0 && name.max.y < -4.0);
        assert_eq!(placed.anchor.x, 60.0);
        assert_eq!(
            bus_declaration_layout(&bus).unwrap().1,
            LayoutPoint::new(60.0, 0.0)
        );
        bus.points.reverse();
        assert_eq!(bus_declaration_placement(&bus), Some(placed));
        bus.points = vec![Point::new(0, 0), Point::new(0, 120)];
        let name = text_box(
            bus_declaration_placement(&bus).unwrap(),
            "RX[7:0]",
            SMALL_TEXT_WORLD,
        );
        assert!(name.min.x > 4.0 && name.min.y > 0.0 && name.max.y < 120.0);
    }

    #[test]
    fn both_bus_ends_read_the_width_and_leave_the_name_clear() {
        use super::super::bus::BusDeclaration;
        let mut bus = Bus::segment(
            1,
            Point::origin(),
            Point::new(220, 0),
            Some(BusDeclaration::parse("RX[7:0]").unwrap()),
        )
        .unwrap();
        let marks = |bus: &Bus| {
            let title = text_box(
                bus_declaration_placement(bus).unwrap(),
                "RX[7:0]",
                SMALL_TEXT_WORLD,
            );
            bus_width_marks(bus, title, "8").collect::<Vec<_>>()
        };
        let ends = marks(&bus);
        assert_eq!(ends.len(), 2);
        assert_eq!(ends[0].slash[0].x, 17.);
        assert_eq!(ends[1].slash[1].x, 203.);
        bus.points.reverse();
        assert_eq!(marks(&bus), [ends[1], ends[0]]);
        bus.points = vec![
            Point::origin(),
            Point::new(10, 0),
            Point::new(10, -60),
            Point::new(210, -60),
            Point::new(210, 0),
            Point::new(220, 0),
        ];
        let bent = marks(&bus);
        assert_eq!(bent.len(), 2);
        assert_eq!(bent[0].slash[0], LayoutPoint::new(27., -55.));
        assert_eq!(bent[1].slash[1], LayoutPoint::new(193., -65.));
        bus.points.reverse();
        assert_eq!(marks(&bus), [bent[1], bent[0]]);
        bus.points = vec![Point::origin(), Point::new(0, 140)];
        assert_eq!(marks(&bus).len(), 2);
        bus.points = vec![Point::origin(), Point::new(80, 0)];
        assert!(marks(&bus).is_empty());
    }

    /// An off-sheet connector is a flag on the end of its wire: it starts at
    /// the label's point and runs the way the label's side says, its name
    /// inside and centred on the wire's own line, a point where the signal
    /// goes and a flat edge elsewhere.
    #[test]
    fn a_connector_is_a_flag_on_the_end_of_its_wire() {
        use CrossSheetPortDirection::{InOut, Input, Output, Supply};
        let at = LayoutPoint::new(100.0, 60.0);
        for (side, (dx, dy)) in [
            (NetLabelSide::Right, (1.0, 0.0)),
            (NetLabelSide::BelowRight, (1.0, 0.0)),
            (NetLabelSide::Left, (-1.0, 0.0)),
            (NetLabelSide::BelowLeft, (-1.0, 0.0)),
            (NetLabelSide::Above, (0.0, -1.0)),
            (NetLabelSide::RisingAbove, (0.0, -1.0)),
            (NetLabelSide::Below, (0.0, 1.0)),
            (NetLabelSide::RisingBelow, (0.0, 1.0)),
        ] {
            for (direction, near_point, far_point) in [
                (Output, false, true),
                (Input, true, false),
                (InOut, true, true),
                (Supply, false, false),
            ] {
                let mut connector = NetLabel::off_sheet(1, Point::new(100, 60), "BIAS", direction);
                connector.side = side;
                let case = format!("{side:?} {direction:?}");
                let flag = net_label_flag(&connector).expect("a connector is a flag");
                // Along the run from the point, and across it.
                let along = |p: LayoutPoint| (p.x - at.x) * dx + (p.y - at.y) * dy;
                let across = |p: LayoutPoint| (p.x - at.x) * dy - (p.y - at.y) * dx;
                let half = flag.corners.iter().map(|p| across(*p)).fold(0.0, f32::max);
                let length = along(flag.far_end);
                assert!(
                    half > 0.0 && length > 0.0 && across(flag.far_end) == 0.0,
                    "{case}"
                );
                let square_at = |end: f32| {
                    let on_edge = |p: &&LayoutPoint| (along(**p) - end).abs() < 1e-3;
                    let edge = flag.corners.iter().filter(on_edge);
                    edge.filter(|p| across(**p).abs() > half * 0.99).count() == 2
                };
                assert_eq!(square_at(0.0), !near_point, "{case}: at the wire");
                assert_eq!(square_at(length), !far_point, "{case}: at the far end");
                for corner in flag.corners {
                    assert!(
                        along(corner) >= -1e-3 && along(corner) <= length + 1e-3,
                        "{case}"
                    );
                }

                let layout = net_label_layout(&connector);
                assert_eq!(layout.upward, dx == 0.0, "{case}: reads along the wire");
                assert_eq!(layout.diamond_half, 0.0, "{case}: no diamond");
                // The capitals are centred on the wire's line and the name
                // stands between the flag's ends.
                let size = CONNECTOR_NAME_WORLD;
                let width = 4.0 * NET_LABEL_GLYPH_WIDTH_WORLD * size / NET_LABEL_FONT_WORLD;
                let capitals = size * (DESCENT_EM + CAP_HEIGHT_EM * 0.5);
                let (corner, other) = if layout.upward {
                    (
                        layout.corner,
                        LayoutPoint::new(layout.corner.x, layout.corner.y - width),
                    )
                } else {
                    (
                        layout.corner,
                        LayoutPoint::new(layout.corner.x + width, layout.corner.y),
                    )
                };
                let middle = if layout.upward {
                    LayoutPoint::new(corner.x - capitals, corner.y)
                } else {
                    LayoutPoint::new(corner.x, corner.y - capitals)
                };
                assert!(across(middle).abs() < 1e-3, "{case}: on the wire's line");
                for end in [along(corner), along(other)] {
                    assert!(end > 0.0 && end < length, "{case}: the name is inside");
                }

                let [behind, beside @ ..] = partner_reference_places(&connector);
                let reference_at = |place| {
                    let placed =
                        partner_reference_placement(&connector, place).expect("a reference");
                    assert_eq!(placed.upward, layout.upward, "{case}");
                    text_box(placed, "p2 B3", PARTNER_REFERENCE_WORLD)
                };
                let reference = reference_at(behind);
                for corner in [reference.min, reference.max] {
                    assert!(along(corner) > length, "{case}: past the far end");
                }
                assert!(across(reference.center()).abs() < 1e-3, "{case}");
                // Beside the flag it stands over a level one and left of one
                // that stands up, then under it and right of it.
                let bounds = flag.bounds();
                for (index, place) in beside.into_iter().enumerate() {
                    let reference = reference_at(place);
                    let clear = match (index < 3, layout.upward) {
                        (true, false) => reference.max.y < bounds.min.y,
                        (true, true) => reference.max.x < bounds.min.x,
                        (false, false) => reference.min.y > bounds.max.y,
                        (false, true) => reference.min.x > bounds.max.x,
                    };
                    assert!(clear, "{case}: {place:?} is beside the flag");
                }
            }
        }
        let local = NetLabel::new(1, Point::new(100, 60), "BIAS");
        assert!(net_label_flag(&local).is_none());
        assert!(partner_reference_placement(&local, PartnerReferencePlace::Behind).is_none());
    }
}

/// Where an instance letters its name or its value, in world units: where a
/// drawing or a drag placed it, else at `symbol`'s own anchor when the
/// instance is drawn with that authored symbol, else clear of its turned
/// body. The canvas, the printed page and a drag of the text all ask here.
pub fn instance_text_placement(
    component: &Component,
    symbol: Option<&SymbolDocument>,
    text: InstanceText,
) -> PlacedText {
    match (symbol, text) {
        (Some(document), InstanceText::Name) => symbol_name_placement(component, document),
        (Some(document), InstanceText::Value) => symbol_value_placement(component, document),
        (None, text) => {
            let layout = instance_label_layout(instance_origin(component), 1.0, component);
            match text {
                InstanceText::Name => layout.name,
                InstanceText::Value => layout.value,
            }
        }
    }
}

/// Where an instance of an authored symbol letters its name, in world
/// units: where a drawing placed it, else at the symbol's own name anchor.
pub fn symbol_name_placement(component: &Component, document: &SymbolDocument) -> PlacedText {
    component
        .name_label_pos
        .placed_text(instance_origin(component), 1.0)
        .unwrap_or_else(|| symbol_label_placement(component, document, document.name_anchor))
}

/// Where an instance of an authored symbol letters its value, in world
/// units: where a drawing placed it, else at the symbol's own value anchor.
pub fn symbol_value_placement(component: &Component, document: &SymbolDocument) -> PlacedText {
    component
        .value_label_pos
        .placed_text(instance_origin(component), 1.0)
        .unwrap_or_else(|| symbol_label_placement(component, document, document.value_anchor))
}

/// Where an instance of an authored symbol letters its model, in world
/// units: at the symbol's model anchor, while the symbol shows its model.
pub fn symbol_model_placement(
    component: &Component,
    document: &SymbolDocument,
) -> Option<PlacedText> {
    document
        .model_anchor
        .map(|anchor| symbol_label_placement(component, document, anchor))
}

fn instance_origin(component: &Component) -> LayoutPoint {
    LayoutPoint::new(component.pos.x as f32, component.pos.y as f32)
}

/// Where an instance of an authored symbol letters its name or value: the
/// symbol's own `anchor`, turned with the instance, in world units.
///
/// The text stays upright. The authored run grows rightward from its anchor
/// and its justification turns with the instance, so the run still grows
/// away from the body. A run turned to grow vertically, which upright text
/// cannot, hangs below or stands above its anchor, and starts or ends on the
/// side of the body the anchor is on. An anchor over the body counts as on a
/// side from halfway out, where a triangle leaves room beside its slopes;
/// nearer the middle the run is centred on it.
pub fn symbol_label_placement(
    component: &Component,
    document: &SymbolDocument,
    anchor: Point,
) -> PlacedText {
    let place = |point: Point| component.transform_point(point - document.origin);
    let local = place(anchor);
    let at = LayoutPoint::new(
        (component.pos.x + local.x) as f32,
        (component.pos.y + local.y) as f32,
    );
    let growth = component.transform_point(Point::new(1, 0));
    if growth.x != 0 {
        let horizontal = if growth.x > 0 {
            TextEdge::Start
        } else {
            TextEdge::End
        };
        return PlacedText::new(at, horizontal, TextEdge::Center);
    }
    let horizontal = document
        .drawn_body_bounds()
        .map_or(TextEdge::Center, |(min, max)| {
            let (min, max) = (place(min), place(max));
            // Twice the anchor's distance right of the middle, and the body's width.
            let (offset, width) = (2 * local.x - min.x - max.x, (max.x - min.x).abs());
            if 2 * offset > width {
                TextEdge::Start
            } else if 2 * offset < -width {
                TextEdge::End
            } else {
                TextEdge::Center
            }
        });
    let vertical = if growth.y > 0 {
        TextEdge::Start
    } else {
        TextEdge::End
    };
    PlacedText::new(at, horizontal, vertical)
}

/// The baselines of `lines` stacked lines of `size` type hung off `y` the way
/// `vertical` hangs the block, top line first: one line box per line, each
/// baseline [`TEXT_ASCENT_EM`] below its line's top.
pub fn text_baselines(
    y: f32,
    vertical: TextEdge,
    size: f32,
    lines: usize,
) -> impl Iterator<Item = f32> {
    let advance = LINE_BOX_EM * size;
    let height = advance * lines as f32;
    let top = match vertical {
        TextEdge::Start => y,
        TextEdge::Center => y - height * 0.5,
        TextEdge::End => y - height,
    };
    (0..lines).map(move |line| top + advance * line as f32 + TEXT_ASCENT_EM * size)
}

/// The box a block of text takes when hung off its anchor: the widest
/// line's estimated advance across, and a line box per line down.
pub fn text_box(placed: PlacedText, text: &str, size: f32) -> LayoutRect {
    let lines = text.lines().count().max(1);
    let glyphs = text
        .lines()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0);
    let width = glyphs as f32 * size * GLYPH_ADVANCE_EM;
    let height = lines as f32 * size * LINE_BOX_EM;
    if placed.upward {
        // Read upward, a run starts at its bottom and its top faces left.
        let bottom = match placed.horizontal {
            TextEdge::Start => placed.anchor.y,
            TextEdge::Center => placed.anchor.y + width * 0.5,
            TextEdge::End => placed.anchor.y + width,
        };
        let left = match placed.vertical {
            TextEdge::Start => placed.anchor.x,
            TextEdge::Center => placed.anchor.x - height * 0.5,
            TextEdge::End => placed.anchor.x - height,
        };
        return LayoutRect {
            min: LayoutPoint::new(left, bottom - width),
            max: LayoutPoint::new(left + height, bottom),
        };
    }
    let left = match placed.horizontal {
        TextEdge::Start => placed.anchor.x,
        TextEdge::Center => placed.anchor.x - width * 0.5,
        TextEdge::End => placed.anchor.x - width,
    };
    let top = match placed.vertical {
        TextEdge::Start => placed.anchor.y,
        TextEdge::Center => placed.anchor.y - height * 0.5,
        TextEdge::End => placed.anchor.y - height,
    };
    LayoutRect {
        min: LayoutPoint::new(left, top),
        max: LayoutPoint::new(left + width, top + height),
    }
}

/// Keep the name between endpoints, which often stand on symbol pins.
/// Choose a long straight run, breaking ties by geometry so drawing the
/// route in reverse leaves its name in the same place.
pub fn bus_declaration_placement(bus: &Bus) -> Option<PlacedText> {
    bus_declaration_layout(bus).map(|(text, _)| text)
}

/// The bus title and its visual attachment on the same straight run.
/// The marker is part of the declaration, never a junction or a separate net.
pub fn bus_declaration_layout(bus: &Bus) -> Option<(PlacedText, LayoutPoint)> {
    bus.declaration.as_ref()?;
    let run = bus.points.windows(2).max_by_key(|pair| {
        let (a, b) = (pair[0], pair[1]);
        let (dx, dy) = (a.x.abs_diff(b.x), a.y.abs_diff(b.y));
        (
            dx == 0 || dy == 0,
            dx.max(dy),
            dx,
            a.x.min(b.x),
            a.y.min(b.y),
        )
    })?;
    let (a, b) = (run[0], run[1]);
    let x = (a.x as f32 + b.x as f32) * 0.5;
    let y = (a.y as f32 + b.y as f32) * 0.5;
    let gap = BUS_DECLARATION_OFFSET;
    let placed = if a.y == b.y {
        PlacedText::new(
            LayoutPoint::new(x, y + gap.y),
            TextEdge::Center,
            TextEdge::End,
        )
    } else if a.x == b.x {
        PlacedText::new(
            LayoutPoint::new(x + gap.x, y),
            TextEdge::Start,
            TextEdge::Center,
        )
    } else {
        // Stay on the high side of a diagonal, away from its high end.
        let rises = (a.x < b.x) != (a.y < b.y);
        let (dx, edge) = if rises {
            (-gap.x, TextEdge::End)
        } else {
            (gap.x, TextEdge::Start)
        };
        PlacedText::new(LayoutPoint::new(x + dx, y + gap.y), edge, TextEdge::End)
    };
    Some((placed, LayoutPoint::new(x, y)))
}

/// A width slash and its bit count. The pin lead itself belongs to the symbol.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BusWidthMark {
    pub slash: [LayoutPoint; 2],
    pub number: PlacedText,
}

/// Mark both ends of a declared bus. Keep the count inward of the slash
/// and on the same side as the title. A short run loses its mark before
/// either the pin or the declaration is crowded.
pub fn bus_width_marks(
    bus: &Bus,
    title: LayoutRect,
    count: &str,
) -> impl Iterator<Item = BusWidthMark> {
    let end = |a: Point, b: Point| {
        let dx = (b.x as f32 - a.x as f32).signum();
        let dy = (b.y as f32 - a.y as f32).signum();
        let x = a.x as f32;
        let y = a.y as f32;
        let (slash, number) = if a.y == b.y && a.x.abs_diff(b.x) >= 36 + 7 * count.len() as u32 {
            let x = x + dx * 20.;
            (
                [
                    LayoutPoint::new(x - 3., y + 5.),
                    LayoutPoint::new(x + 3., y - 5.),
                ],
                PlacedText::new(
                    LayoutPoint::new(x + dx * 5., y - 8.),
                    if dx > 0. {
                        TextEdge::Start
                    } else {
                        TextEdge::End
                    },
                    TextEdge::End,
                ),
            )
        } else if a.x == b.x && a.y.abs_diff(b.y) >= 50 {
            let y = y + dy * 20.;
            (
                [
                    LayoutPoint::new(x - 5., y + 3.),
                    LayoutPoint::new(x + 5., y - 3.),
                ],
                PlacedText::new(
                    LayoutPoint::new(x + 8., y + dy * 5.),
                    TextEdge::Start,
                    if dy > 0. {
                        TextEdge::Start
                    } else {
                        TextEdge::End
                    },
                ),
            )
        } else {
            return None;
        };
        let bounds = text_box(number, count, SMALL_TEXT_WORLD);
        let clear = bounds.max.x + 4. <= title.min.x
            || bounds.min.x >= title.max.x + 4.
            || bounds.max.y + 4. <= title.min.y
            || bounds.min.y >= title.max.y + 4.;
        clear.then_some(BusWidthMark { slash, number })
    };
    // Sliding a pinned span leaves two short leads. Keep both counts
    // on the parallel middle run, clear of the bends and pin stubs.
    let points = match bus.points.as_slice() {
        [a, b, c, d, e, f]
            if (a.y == b.y
                && b.x == c.x
                && c.y == d.y
                && d.x == e.x
                && e.y == f.y
                && a.x.abs_diff(b.x) < 36
                && e.x.abs_diff(f.x) < 36)
                || (a.x == b.x
                    && b.y == c.y
                    && c.x == d.x
                    && d.y == e.y
                    && e.x == f.x
                    && a.y.abs_diff(b.y) < 50
                    && e.y.abs_diff(f.y) < 50) =>
        {
            &bus.points[2..4]
        }
        points => points,
    };
    let mut runs = points.windows(2);
    let mut reverse = runs.clone();
    [
        runs.next().and_then(|p| end(p[0], p[1])),
        reverse.next_back().and_then(|p| end(p[1], p[0])),
    ]
    .into_iter()
    .flatten()
}

/// Where a tap's bit slice (`DATA[3]`) stands: its bottom-left corner off
/// the tap's connection point.
pub fn tap_slice_placement(tap: &BusTap) -> PlacedText {
    PlacedText::new(
        LayoutPoint::new(
            tap.connection_point.x as f32 + TAP_SLICE_OFFSET.x,
            tap.connection_point.y as f32 + TAP_SLICE_OFFSET.y,
        ),
        TextEdge::Start,
        TextEdge::End,
    )
}

/// What a net label reads: its name, or a placeholder for a blank one.
pub fn net_label_display_name(label: &NetLabel) -> &str {
    let unlettered = match &label.drawing {
        NetLabelDrawing::OpenPin => true,
        NetLabelDrawing::Artwork(artwork) => artwork.name.is_none(),
        NetLabelDrawing::Native
        | NetLabelDrawing::Lettered { .. }
        | NetLabelDrawing::Outlined { .. } => false,
    };
    if unlettered {
        ""
    } else if label.name.trim().is_empty() {
        UNNAMED_NET_LABEL
    } else {
        &label.name
    }
}

/// The world corner a net label's name stands on: the bottom-left of its
/// text box.
///
/// The name stands off its point on the label's side, the same distance
/// whichever side that is, or inside its flag, on the line of its wire. A
/// supply symbol's name stands level past its bar or arrow, whichever way
/// the symbol points: centred on its pin above or below it, or beside it,
/// centred on the stem.
pub fn net_label_name_corner(label: &NetLabel) -> LayoutPoint {
    let (x, y) = (label.pos.x as f32, label.pos.y as f32);
    if let Some(flag) = FlagShape::of(label) {
        return flag.name_corner(label);
    }
    if label.drawing != NetLabelDrawing::Native {
        return lettered_name_corner(label);
    }
    let width = net_label_display_name(label).chars().count() as f32 * NET_LABEL_GLYPH_WIDTH_WORLD;
    let Some(direction) = label.kind.supply_direction() else {
        let offset = label.text_offset.unwrap_or(Point::origin());
        return net_name_corner(
            LayoutPoint::new(x + offset.x as f32, y + offset.y as f32),
            label.side,
            width,
        );
    };
    // Past the bar or arrow, level, wherever the symbol points.
    let reach = SUPPLY_STEM_WORLD + SUPPLY_NAME_GAP_WORLD;
    let height = NET_LABEL_FONT_WORLD * LINE_BOX_EM;
    match direction {
        SupplyDirection::Up => LayoutPoint::new(x - width * 0.5, y - reach),
        SupplyDirection::Down => LayoutPoint::new(x - width * 0.5, y + reach + height),
        SupplyDirection::Right => LayoutPoint::new(x + reach, y + height * 0.5),
        SupplyDirection::Left => LayoutPoint::new(x - reach - width, y + height * 0.5),
    }
}

/// A short leader in label ink, ending just before the nearest edge of
/// the name. Its endpoints never participate in electrical extraction.
pub fn net_label_leader(label: &NetLabel) -> Option<[LayoutPoint; 2]> {
    if label.text_offset? == Point::origin()
        || !label.drawing.is_native()
        || label.kind != super::net_label::NetLabelKind::Local
    {
        return None;
    }
    let start = LayoutPoint::new(label.pos.x as f32, label.pos.y as f32);
    let corner = net_label_name_corner(label);
    let width = net_label_display_name(label).chars().count() as f32 * NET_LABEL_GLYPH_WIDTH_WORLD;
    let dx = start.x.clamp(corner.x, corner.x + width) - start.x;
    let dy = start
        .y
        .clamp(corner.y - NET_LABEL_FONT_WORLD * LINE_BOX_EM, corner.y)
        - start.y;
    let length = dx.hypot(dy);
    if length <= NET_LABEL_DIAMOND_HALF_WORLD + 3.0 {
        return None;
    }
    let scale = 1.0 - 3.0 / length;
    Some([
        start,
        LayoutPoint::new(start.x + dx * scale, start.y + dy * scale),
    ])
}

/// The bottom-left corner of a net name `width` wide that stands on `side` of
/// its point `at`.
fn net_name_corner(at: LayoutPoint, side: NetLabelSide, width: f32) -> LayoutPoint {
    let LayoutPoint { x, y } = at;
    let (across, down) = (NET_LABEL_OFFSET.x, -NET_LABEL_OFFSET.y);
    let below = y + down + NET_LABEL_FONT_WORLD * LINE_BOX_EM;
    match side {
        NetLabelSide::Right => LayoutPoint::new(x + across, y - down),
        NetLabelSide::Left => LayoutPoint::new(x - across - width, y - down),
        NetLabelSide::Above
        | NetLabelSide::RisingAbove
        | NetLabelSide::RisingBelow
        | NetLabelSide::RisingBeside => LayoutPoint::new(x - width * 0.5, y - down),
        NetLabelSide::Below => LayoutPoint::new(x - width * 0.5, below),
        NetLabelSide::BelowRight => LayoutPoint::new(x + across, below),
        NetLabelSide::BelowLeft => LayoutPoint::new(x - across - width, below),
    }
}

/// The corner of a name lettered as another tool's drawing letters it: at the
/// wire end, centred on the wire when it runs on past the end, and standing
/// clear of the wire end by the air that tool leaves.
fn lettered_name_corner(label: &NetLabel) -> LayoutPoint {
    let (x, y) = (label.pos.x as f32, label.pos.y as f32);
    let size = net_label_font_world(label);
    let width = net_label_display_name(label).chars().count() as f32 * NET_LABEL_GLYPH_WIDTH_WORLD
        / NET_LABEL_FONT_WORLD
        * size;
    let height = size * LINE_BOX_EM;
    if let NetLabelDrawing::Artwork(artwork) = &label.drawing {
        let Some(name) = artwork.name else {
            return LayoutPoint::new(x, y);
        };
        // Lettered as a text of the drawing is: the middle of the line, or
        // its top or bottom edge, on the point across the run, and the
        // stated end on it along the run.
        let across = match name.across {
            TextEdge::Start => height * 0.5,
            TextEdge::Center => 0.0,
            TextEdge::End => -height * 0.5,
        };
        let along = match name.along {
            TextEdge::Start => 0.0,
            TextEdge::Center => width * 0.5,
            TextEdge::End => width,
        };
        let at = artwork_point(label, name.at);
        // Read upward, the corner is the run's foot, its line box to the
        // left of it.
        return if name.upward {
            LayoutPoint::new(at.x + across + height * 0.5, at.y + along)
        } else {
            LayoutPoint::new(at.x - along, at.y + across + height * 0.5)
        };
    }
    if let NetLabelDrawing::Lettered {
        over_wire: true, ..
    } = label.drawing
    {
        // KiCad stands a label's name on the wire from its point, about a
        // quarter of a capital clear of the line, reading upward on a
        // vertical wire with its foot at the point or its end there.
        let clear = size * CAP_HEIGHT_EM * OVER_WIRE_CLEARANCE - size * DESCENT_EM;
        return match label.side {
            NetLabelSide::Left | NetLabelSide::BelowLeft => LayoutPoint::new(x - width, y - clear),
            NetLabelSide::RisingAbove | NetLabelSide::RisingBeside => {
                LayoutPoint::new(x - clear, y)
            }
            NetLabelSide::RisingBelow => LayoutPoint::new(x - clear, y + width),
            NetLabelSide::Above => LayoutPoint::new(x - width * 0.5, y - clear),
            NetLabelSide::Below => LayoutPoint::new(x - width * 0.5, y + clear + height),
            NetLabelSide::Right | NetLabelSide::BelowRight => LayoutPoint::new(x, y - clear),
        };
    }
    match label.side {
        NetLabelSide::Right | NetLabelSide::BelowRight => {
            LayoutPoint::new(x + LETTERED_NAME_ACROSS_WORLD, y + height * 0.5)
        }
        NetLabelSide::Left | NetLabelSide::BelowLeft => {
            LayoutPoint::new(x - LETTERED_NAME_ACROSS_WORLD - width, y + height * 0.5)
        }
        NetLabelSide::Above => LayoutPoint::new(
            x - width * 0.5,
            y - LETTERED_NAME_ABOVE_WORLD + size * DESCENT_EM,
        ),
        NetLabelSide::Below => LayoutPoint::new(
            x - width * 0.5,
            y + LETTERED_NAME_ABOVE_WORLD + size * (CAP_HEIGHT_EM + DESCENT_EM),
        ),
        // Read upward, the box's left edge is the run's foot and its bottom
        // edge faces right: the same air on the same sides, a quarter turned.
        NetLabelSide::RisingAbove => {
            LayoutPoint::new(x + height * 0.5, y - LETTERED_NAME_ACROSS_WORLD)
        }
        NetLabelSide::RisingBelow => {
            LayoutPoint::new(x + height * 0.5, y + LETTERED_NAME_ACROSS_WORLD + width)
        }
        NetLabelSide::RisingBeside => LayoutPoint::new(
            x - LETTERED_NAME_ABOVE_WORLD + size * DESCENT_EM,
            y + width * 0.5,
        ),
    }
}

/// A net label's type size, in world units.
pub fn net_label_font_world(label: &NetLabel) -> f32 {
    match label.drawing {
        NetLabelDrawing::Native if label.kind.off_sheet_direction().is_some() => {
            CONNECTOR_NAME_WORLD
        }
        NetLabelDrawing::Native => NET_LABEL_FONT_WORLD,
        NetLabelDrawing::Lettered { size_percent, .. }
        | NetLabelDrawing::Outlined { size_percent, .. } => {
            f32::from(IMPORTED_TEXT_WORLD) * f32::from(size_percent) / 100.0
        }
        NetLabelDrawing::OpenPin => f32::from(IMPORTED_TEXT_WORLD),
        NetLabelDrawing::Artwork(ref artwork) => {
            let percent = artwork.name.map_or(100, |name| name.size_percent);
            f32::from(IMPORTED_TEXT_WORLD) * f32::from(percent) / 100.0
        }
    }
}

/// A point of a label's artwork, in world units.
fn artwork_point(label: &NetLabel, point: Point) -> LayoutPoint {
    let unit = ARTWORK_UNITS_PER_WORLD as f32;
    LayoutPoint::new(
        label.pos.x as f32 + point.x as f32 / unit,
        label.pos.y as f32 + point.y as f32 / unit,
    )
}

/// The triangles a label's artwork fills with its ink, in world units. Any
/// other label fills none.
pub fn net_label_fills(label: &NetLabel) -> Vec<[LayoutPoint; 3]> {
    let NetLabelDrawing::Artwork(artwork) = &label.drawing else {
        return Vec::new();
    };
    artwork
        .fills
        .iter()
        .map(|triangle| triangle.map(|point| artwork_point(label, point)))
        .collect()
}

/// A supply symbol's strokes, in world units: the stem from its pin, then
/// the bar across its end or the arrowhead whose tip it is, pointing the
/// way the symbol is turned; for a power symbol from a drawing, the
/// strokes that symbol draws. Any other label draws none.
pub fn supply_glyph_marks(label: &NetLabel) -> Vec<[LayoutPoint; 2]> {
    if let NetLabelDrawing::Artwork(artwork) = &label.drawing {
        return artwork
            .strokes
            .iter()
            .flat_map(|stroke| stroke.windows(2))
            .map(|pair| [artwork_point(label, pair[0]), artwork_point(label, pair[1])])
            .collect();
    }
    let (Some(glyph), Some(direction)) = (label.kind.supply_glyph(), label.kind.supply_direction())
    else {
        return Vec::new();
    };
    if label.drawing != NetLabelDrawing::Native {
        return Vec::new();
    }
    // Drawn along the stem from the pin and across it, then turned the way
    // the symbol points.
    let (x, y) = (label.pos.x as f32, label.pos.y as f32);
    let (dx, dy) = direction.step();
    let point = |along: f32, across: f32| {
        LayoutPoint::new(x + along * dx - across * dy, y + along * dy + across * dx)
    };
    let end = SUPPLY_STEM_WORLD;
    let mut marks = vec![[point(0.0, 0.0), point(end, 0.0)]];
    match glyph {
        SupplyGlyph::Bar | SupplyGlyph::Down => marks.push([
            point(end, -SUPPLY_BAR_HALF_WORLD),
            point(end, SUPPLY_BAR_HALF_WORLD),
        ]),
        SupplyGlyph::Arrow => {
            let base = end - SUPPLY_ARROW_DEPTH_WORLD;
            marks.push([point(base, -SUPPLY_ARROW_HALF_WORLD), point(end, 0.0)]);
            marks.push([point(end, 0.0), point(base, SUPPLY_ARROW_HALF_WORLD)]);
        }
    }
    marks
}

/// How far KiCad's outline reaches past a global label's name on each side,
/// as a share of the name's height.
const KICAD_FLAG_MARGIN_EM: f32 = 0.375;
/// How far an off-sheet connector's flag reaches over and under its name so,
/// close round its capitals, and how far past the name's ends.
const FLAG_ACROSS_EM: f32 = 0.15;
const FLAG_ALONG_EM: f32 = 0.25;
/// How far past an arrow at the point the name starts, as a share of the
/// name's height.
const FLAG_ARROW_EM: f32 = 0.6;

/// A name inside an outline on the end of its wire: what an off-sheet
/// connector and a drawing's global label draw.
#[derive(Debug, Clone, PartialEq)]
pub struct LabelFlag {
    /// The outline's corners in order from the label's point. It is convex.
    pub corners: [LayoutPoint; 6],
    /// The middle of the end away from the wire.
    pub far_end: LayoutPoint,
}

impl LabelFlag {
    pub fn bounds(&self) -> LayoutRect {
        let [first, rest @ ..] = &self.corners;
        rest.iter().fold(
            LayoutRect {
                min: *first,
                max: *first,
            },
            |rect, at| LayoutRect {
                min: LayoutPoint::new(rect.min.x.min(at.x), rect.min.y.min(at.y)),
                max: LayoutPoint::new(rect.max.x.max(at.x), rect.max.y.max(at.y)),
            },
        )
    }
}

/// A flag's measures along its run from the label's point, in world units.
struct FlagShape {
    /// Half its height.
    half: f32,
    /// How long the arrow at the point is, and the one at the far end: 0
    /// where that end is flat.
    near: f32,
    far: f32,
    /// Where the name starts, how long it is and its type size.
    name: f32,
    width: f32,
    size: f32,
    /// Where the box behind an arrow at the far end stops.
    end: f32,
}

impl FlagShape {
    /// The flag `label` draws: a connector's, whose arrows say which way its
    /// signal goes, or the one a drawing gives its global label. Any other
    /// label draws none.
    fn of(label: &NetLabel) -> Option<Self> {
        let (outline, across, along) = match (label.kind.off_sheet_direction(), &label.drawing) {
            (Some(direction), _) => {
                let outline = match direction {
                    CrossSheetPortDirection::Input => LabelOutline::Input,
                    CrossSheetPortDirection::Output => LabelOutline::Output,
                    CrossSheetPortDirection::InOut => LabelOutline::Bidirectional,
                    CrossSheetPortDirection::Supply => LabelOutline::Passive,
                };
                (outline, FLAG_ACROSS_EM, FLAG_ALONG_EM)
            }
            (None, NetLabelDrawing::Outlined { outline, .. }) => {
                (*outline, KICAD_FLAG_MARGIN_EM, KICAD_FLAG_MARGIN_EM)
            }
            (None, _) => return None,
        };
        let size = net_label_font_world(label);
        let width = net_label_display_name(label).chars().count() as f32
            * NET_LABEL_GLYPH_WIDTH_WORLD
            / NET_LABEL_FONT_WORLD
            * size;
        let margin = size * along;
        let half = size * (0.5 + across);
        let (near, far) = match outline {
            LabelOutline::Input => (half, 0.0),
            LabelOutline::Output => (0.0, half),
            LabelOutline::Bidirectional | LabelOutline::TriState => (half, half),
            LabelOutline::Passive => (0.0, 0.0),
        };
        let arrow = if near > 0.0 {
            size * FLAG_ARROW_EM
        } else {
            0.0
        };
        Some(Self {
            half,
            near,
            far,
            name: margin + arrow,
            width,
            size,
            end: near + width + 2.0 * margin,
        })
    }

    /// The bottom-left corner of the name, its capitals centred on the
    /// wire's line.
    fn name_corner(&self, label: &NetLabel) -> LayoutPoint {
        let (x, y) = (label.pos.x as f32, label.pos.y as f32);
        let centred = self.size * (CAP_HEIGHT_EM * 0.5 + DESCENT_EM);
        match label.side.along_wire() {
            NetLabelSide::Left => LayoutPoint::new(x - self.name - self.width, y + centred),
            NetLabelSide::Above => LayoutPoint::new(x + centred, y - self.name),
            NetLabelSide::Below => LayoutPoint::new(x + centred, y + self.name + self.width),
            _ => LayoutPoint::new(x + self.name, y + centred),
        }
    }
}

/// The flag round a net label's name, in world units, starting at the
/// label's point and running the way its side says. A label that is no flag
/// draws none.
pub fn net_label_flag(label: &NetLabel) -> Option<LabelFlag> {
    let shape = FlagShape::of(label)?;
    let (x, y) = (label.pos.x as f32, label.pos.y as f32);
    let at = |along: f32, across: f32| match label.side.along_wire() {
        NetLabelSide::Left => LayoutPoint::new(x - along, y + across),
        NetLabelSide::Above => LayoutPoint::new(x + across, y - along),
        NetLabelSide::Below => LayoutPoint::new(x + across, y + along),
        _ => LayoutPoint::new(x + along, y + across),
    };
    let FlagShape {
        half,
        near,
        far,
        end,
        ..
    } = shape;
    let far_end = at(end + far, 0.0);
    Some(LabelFlag {
        corners: [
            at(0.0, 0.0),
            at(near, -half),
            at(end, -half),
            far_end,
            at(end, half),
            at(near, half),
        ],
        far_end,
    })
}

/// Where by its flag a connector letters its partners' places. Beside the
/// flag, the edge is the one of the text's own two ends that stands level
/// with the flag's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PartnerReferencePlace {
    /// Past the far end of the flag and on its line.
    Behind,
    /// Over a level flag, left of one that stands up.
    Over(TextEdge),
    /// Under a level flag, right of one that stands up.
    Under(TextEdge),
}

/// The places a connector's reference is offered, the usual one first. Beside
/// the flag it stands on the flag's middle, else level with its point, so a
/// long one runs on past the far end, else level with that end.
pub(super) fn partner_reference_places(label: &NetLabel) -> [PartnerReferencePlace; 7] {
    use PartnerReferencePlace::{Behind, Over, Under};
    let [point, far] = match label.side.along_wire() {
        NetLabelSide::Left | NetLabelSide::Below => [TextEdge::End, TextEdge::Start],
        _ => [TextEdge::Start, TextEdge::End],
    };
    [
        Behind,
        Over(TextEdge::Center),
        Over(point),
        Over(far),
        Under(TextEdge::Center),
        Under(point),
        Under(far),
    ]
}

/// Where a connector letters its partners' places, in world units, at
/// [`partner_reference_size`] and read as its name is. `None` for any label
/// that is no connector.
pub fn partner_reference_placement(
    label: &NetLabel,
    place: PartnerReferencePlace,
) -> Option<PlacedText> {
    label.kind.off_sheet_direction()?;
    let flag = net_label_flag(label)?;
    let upward = label.side.is_up_or_down();
    let (edge, vertical) = match place {
        PartnerReferencePlace::Behind => {
            let end = flag.far_end;
            let gap = PARTNER_REFERENCE_GAP_WORLD;
            let (anchor, horizontal) = match label.side.along_wire() {
                NetLabelSide::Left => (LayoutPoint::new(end.x - gap, end.y), TextEdge::End),
                NetLabelSide::Above => (LayoutPoint::new(end.x, end.y - gap), TextEdge::Start),
                NetLabelSide::Below => (LayoutPoint::new(end.x, end.y + gap), TextEdge::End),
                _ => (LayoutPoint::new(end.x + gap, end.y), TextEdge::Start),
            };
            return Some(PlacedText {
                anchor,
                horizontal,
                vertical: TextEdge::Center,
                upward,
            });
        }
        PartnerReferencePlace::Over(edge) => (edge, TextEdge::End),
        PartnerReferencePlace::Under(edge) => (edge, TextEdge::Start),
    };
    let LayoutRect { min, max } = flag.bounds();
    let gap = PARTNER_REFERENCE_BESIDE_WORLD;
    let across = |low: f32, high: f32| match vertical {
        TextEdge::Start => high + gap,
        _ => low - gap,
    };
    let along = |start: f32, end: f32| match edge {
        TextEdge::Start => start,
        TextEdge::Center => (start + end) * 0.5,
        TextEdge::End => end,
    };
    Some(PlacedText {
        // Read upward, a run starts at the flag's foot.
        anchor: if upward {
            LayoutPoint::new(across(min.x, max.x), along(max.y, min.y))
        } else {
            LayoutPoint::new(along(min.x, max.x), across(min.y, max.y))
        },
        horizontal: edge,
        vertical,
        upward,
    })
}

/// The box a connector's `reference` takes at `place`, in world units.
pub fn partner_reference_box(
    label: &NetLabel,
    reference: &str,
    place: PartnerReferencePlace,
) -> Option<LayoutRect> {
    let placed = partner_reference_placement(label, place)?;
    Some(text_box(placed, reference, partner_reference_size(label)))
}

/// The type size of a connector's partners' places, in world units.
pub fn partner_reference_size(label: &NetLabel) -> f32 {
    net_label_font_world(label) * PARTNER_REFERENCE_WORLD / CONNECTOR_NAME_WORLD
}

/// The box a supply symbol's strokes stand in, or `None` for any other label.
pub fn supply_glyph_rect(label: &NetLabel) -> Option<LayoutRect> {
    let marks = supply_glyph_marks(label);
    let mut points = marks.iter().flatten();
    let first = *points.next()?;
    Some(points.fold(
        LayoutRect {
            min: first,
            max: first,
        },
        |rect, point| LayoutRect {
            min: LayoutPoint::new(rect.min.x.min(point.x), rect.min.y.min(point.y)),
            max: LayoutPoint::new(rect.max.x.max(point.x), rect.max.y.max(point.y)),
        },
    ))
}

/// A net label in world units, as a zoomless drawing places it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NetLabelLayout<'a> {
    pub name: &'a str,
    pub font_size: f32,
    /// The bottom-left corner of the name's text box.
    pub corner: LayoutPoint,
    /// The name reads upward, turned a quarter counter-clockwise about
    /// `corner`.
    pub upward: bool,
    /// Half the diagonal of the attachment diamond, 0 when it draws none.
    pub diamond_half: f32,
    /// Half the side of the open-pin square, 0 when it draws none.
    pub open_pin_half: f32,
}

pub fn net_label_layout(label: &NetLabel) -> NetLabelLayout<'_> {
    let name = net_label_display_name(label);
    let corner = net_label_name_corner(label);
    let flag = FlagShape::of(label).is_some();
    NetLabelLayout {
        name,
        font_size: net_label_font_world(label),
        corner,
        upward: match &label.drawing {
            _ if flag => label.side.is_up_or_down(),
            NetLabelDrawing::Native => false,
            NetLabelDrawing::Artwork(artwork) => artwork.name.is_some_and(|name| name.upward),
            NetLabelDrawing::Lettered { .. }
            | NetLabelDrawing::Outlined { .. }
            | NetLabelDrawing::OpenPin => label.side.reads_upward(),
        },
        diamond_half: match label.drawing {
            NetLabelDrawing::Native if !flag => NET_LABEL_DIAMOND_HALF_WORLD,
            NetLabelDrawing::Native
            | NetLabelDrawing::Lettered { .. }
            | NetLabelDrawing::Outlined { .. }
            | NetLabelDrawing::OpenPin
            | NetLabelDrawing::Artwork(_) => 0.0,
        },
        open_pin_half: match label.drawing {
            NetLabelDrawing::OpenPin => OPEN_PIN_HALF_WORLD,
            NetLabelDrawing::Native
            | NetLabelDrawing::Lettered { .. }
            | NetLabelDrawing::Outlined { .. }
            | NetLabelDrawing::Artwork(_) => 0.0,
        },
    }
}
