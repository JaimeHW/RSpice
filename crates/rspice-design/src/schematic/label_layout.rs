//! Where a schematic's text stands, in world units.
//!
//! The canvas and the printed page each place an instance's
//! name and value, a net label's name and connector tab, a bus declaration,
//! a tap's bit slice and a probe's reference through this one layout, so a
//! reviewer finds every label in the same place on screen, in an export and
//! on paper. It is pure geometry: a renderer scales and offsets it into its
//! own space and sets the type itself.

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

/// An instance name's type size, in world units.
pub const INSTANCE_NAME_WORLD: f32 = 10.0;
/// An instance value's type size, in world units.
pub const INSTANCE_VALUE_WORLD: f32 = 9.0;
/// The small electrical text: bus declarations, tap slices, probe
/// references.
pub const SMALL_TEXT_WORLD: f32 = 9.0;

/// A bus declaration's bottom-left corner, from the bus's last point.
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
/// A connector tab's stroke, as a fraction of its height.
pub const CONNECTOR_TAB_STROKE_PER_HEIGHT: f32 = 0.085;

const NET_LABEL_OFFSET: LayoutPoint = LayoutPoint::new(7.0, -5.0);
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
/// Gap between a connector's name and its tab.
pub const CONNECTOR_TAB_GAP_WORLD: f32 = 3.0;
/// Width of a connector tab. Its height follows the name, so the pair reads
/// as one object.
pub const CONNECTOR_TAB_WIDTH_WORLD: f32 = 12.0;
/// One em of a line box: Plex's ascent plus descent.
pub const LINE_BOX_EM: f32 = 1.3;
/// Plex's ascent, in em: a line's baseline sits this far below its top.
pub const TEXT_ASCENT_EM: f32 = 1.025;
/// A run's estimated advance per glyph, in em: wide enough for Plex Sans and
/// Plex Mono alike, so a box built on it holds the text it stands for.
pub const GLYPH_ADVANCE_EM: f32 = 0.62;

/// A point in whatever linear space the caller evaluates the layout in:
/// world units, screen points or page units.
#[derive(Debug, Clone, Copy, PartialEq)]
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

/// Where an instance's name and value stand, clear of its turned body: above
/// and below when its pins run across, left and right when they run up and
/// down, and name above with value beside the body for a tall device.
///
/// A tall device's value reads away from its gate (or base): it stands on
/// the side its unturned body's right-hand side faces, so an instance
/// mirrored or turned end for end letters its value on the left, ending at
/// the body, instead of across the gate lead and the wire that leaves it.
/// Unless the device is turned a quarter, the value hangs just off the
/// body's middle on its drain's (or collector's) side, clear of the bulk (or
/// substrate) lead that runs out along the middle on that side and of the
/// tie that turns from it toward the source. The text itself stays upright.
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
    let mut layout = automatic_instance_label_layout(origin, scale, component);
    if let Some(name) = component.name_label_pos.placed_text(origin, scale) {
        layout.name = name;
    }
    if let Some(value) = component.value_label_pos.placed_text(origin, scale) {
        layout.value = value;
    }
    layout
}

fn automatic_instance_label_layout(
    origin: LayoutPoint,
    scale: f32,
    component: &Component,
) -> InstanceLabelLayout {
    use TextEdge::{Center, End, Start};

    let (width, height) = component.symbol_dimensions();
    let (eff_w, eff_h) = if component.rotation.is_vertical() {
        (height as f32, width as f32)
    } else {
        (width as f32, height as f32)
    };

    let is_tall_device = matches!(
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

    let margin = 4.0 * scale;
    let half_w = (eff_w / 2.0) * scale;
    let half_h = (eff_h / 2.0) * scale;
    let (x, y) = (origin.x, origin.y);
    let above = PlacedText::new(LayoutPoint::new(x, y - half_h - margin), Center, End);

    if is_tall_device {
        let faces_left = component.transform_point(Point::new(1, 0)).x < 0;
        let (value_x, horizontal) = if faces_left {
            (x - half_w - margin, End)
        } else {
            (x + half_w + margin, Start)
        };
        // Unturned, the gate (or base) and the bulk run their leads across
        // the body's middle, so the value hangs just off that axis rather
        // than across a wire leaving either one. A bulk is tied toward its
        // source (its own, or the rail beside it), so the value takes the
        // drain's side, where no tie runs. Turned a quarter, those leads run
        // up and down and the middle is clear.
        let source_below = component
            .kind
            .terminal_offsets()
            .iter()
            .find(|(terminal, _)| matches!(*terminal, "S" | "E"))
            .is_some_and(|(_, at)| component.transform_point(*at).y > 0);
        let (value_y, vertical) = if component.rotation.is_vertical() {
            (y, Center)
        } else if source_below {
            (y - margin, End)
        } else {
            (y + margin, Start)
        };
        return InstanceLabelLayout {
            name: above,
            value: PlacedText::new(LayoutPoint::new(value_x, value_y), horizontal, vertical),
        };
    }
    // A mixed axis falls back to the turned body's aspect ratio.
    let use_left_right = match infer_terminal_axis(component) {
        TerminalAxis::Vertical => true,
        TerminalAxis::Mixed => eff_h > eff_w,
        TerminalAxis::Horizontal => false,
    };
    // A text that would stand on a lead leaving the middle of its side (an
    // amplifier's supply pins, a potentiometer's wiper) steps off the lead:
    // beside it to the right above or below the body, and above it on
    // either side of the body.
    let leads = middle_leads(component, eff_w / 2.0, eff_h / 2.0);
    if use_left_right {
        let beside = |side: bool, x: f32, horizontal: TextEdge| {
            if side {
                PlacedText::new(LayoutPoint::new(x, y - margin), horizontal, End)
            } else {
                PlacedText::new(LayoutPoint::new(x, y), horizontal, Center)
            }
        };
        InstanceLabelLayout {
            name: beside(leads.left, x - half_w - margin, End),
            value: beside(leads.right, x + half_w + margin, Start),
        }
    } else {
        let off_axis = |side: bool, y: f32, vertical: TextEdge| {
            if side {
                PlacedText::new(LayoutPoint::new(x + margin, y), Start, vertical)
            } else {
                PlacedText::new(LayoutPoint::new(x, y), Center, vertical)
            }
        };
        // A value read off to one side below the body looks astray where the
        // body has a side no lead leaves: it stands beside that side instead.
        let value = if leads.bottom && !leads.any_right {
            PlacedText::new(LayoutPoint::new(x + half_w + margin, y), Start, Center)
        } else if leads.bottom && !leads.any_left {
            PlacedText::new(LayoutPoint::new(x - half_w - margin, y), End, Center)
        } else {
            off_axis(leads.bottom, y + half_h + margin, Start)
        };
        InstanceLabelLayout {
            name: off_axis(leads.top, y - half_h - margin, End),
            value,
        }
    }
}

/// The sides of a turned body whose middle a lead leaves from, and whether
/// one leaves the left or the right side anywhere.
#[derive(Debug, Clone, Copy, Default)]
struct MiddleLeads {
    top: bool,
    bottom: bool,
    left: bool,
    right: bool,
    any_left: bool,
    any_right: bool,
}

/// Which sides of `component`'s turned body a lead leaves from the middle
/// of, given the body's half extents in world units. A terminal counts when
/// it lies on or past that side within half a grid of its middle.
fn middle_leads(component: &Component, half_w: f32, half_h: f32) -> MiddleLeads {
    const NEAR_MIDDLE: f32 = 5.0;
    const ON_SIDE: f32 = 0.5;
    let mut leads = MiddleLeads::default();
    let mut mark = |local: Point| {
        let turned = component.transform_point(local);
        let (x, y) = (turned.x as f32, turned.y as f32);
        if x.abs() <= NEAR_MIDDLE {
            leads.top |= y <= -half_h + ON_SIDE;
            leads.bottom |= y >= half_h - ON_SIDE;
        }
        leads.any_left |= x <= -half_w + ON_SIDE;
        leads.any_right |= x >= half_w - ON_SIDE;
        if y.abs() <= NEAR_MIDDLE {
            leads.left |= x <= -half_w + ON_SIDE;
            leads.right |= x >= half_w - ON_SIDE;
        }
    };
    if component.library_cell.is_some() {
        for (_, local) in component.instance_pin_layout() {
            mark(local);
        }
    } else {
        for (_, local) in component.kind.terminal_offsets() {
            mark(*local);
        }
    }
    leads
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::functional_catalog::{functional_library_binding, functional_part};
    use crate::schematic::rotation::Rotation;

    fn op_amp(rotation: Rotation) -> Component {
        let descriptor = functional_part("rspice.functional.opamp").expect("the shipped op-amp");
        let mut part = Component::new(1, ComponentType::CellInstance, Point::new(0, 0));
        part.name = "U1".to_owned();
        part.value = "Op-Amp".to_owned();
        part.rotation = rotation;
        part.library_cell = Some(functional_library_binding(descriptor));
        part
    }

    fn crosses(rect: LayoutRect, from: Point, to: Point) -> bool {
        let (x0, x1) = (from.x.min(to.x) as f32, from.x.max(to.x) as f32);
        let (y0, y1) = (from.y.min(to.y) as f32, from.y.max(to.y) as f32);
        rect.min.x <= x1 && rect.max.x >= x0 && rect.min.y <= y1 && rect.max.y >= y0
    }

    /// The wire a lead takes on from its pin, a grid outward from the body.
    fn wire_from(part: &Component, pin: Point) -> (Point, Point) {
        let local = Point::new(pin.x - part.pos.x, pin.y - part.pos.y);
        let out = Point::new(local.x.signum() * 20, local.y.signum() * 20);
        let along = if local.x.abs() > local.y.abs() {
            Point::new(out.x, 0)
        } else {
            Point::new(0, out.y)
        };
        (pin, Point::new(pin.x + along.x, pin.y + along.y))
    }

    /// A connector whose name reads left of its point stands its tab at the
    /// far end of the name, clear of the point and the pin or wire there,
    /// and turns its arrow so an arriving signal still points at the name.
    #[test]
    fn a_connector_read_left_stands_its_tab_before_its_name() {
        let point = 100.0;
        let mut connector = NetLabel::off_sheet(
            1,
            Point::new(100, 100),
            "BIAS",
            CrossSheetPortDirection::Input,
        );
        connector.side = NetLabelSide::Left;
        let layout = net_label_layout(&connector);
        let (tab, direction) = layout.tab.expect("a connector has a tab");
        let name_end = layout.corner.x + 4.0 * NET_LABEL_GLYPH_WIDTH_WORLD;
        assert!(
            tab.max.x < layout.corner.x,
            "the tab {tab:?} leads the name"
        );
        assert!(name_end < point, "the name ends short of its point");

        // The two strokes of the arrowhead meet at its tip.
        let tip = |leads: bool| {
            let marks = connector_tab_marks(tab, direction, leads);
            marks[1][0]
        };
        assert!(
            tip(false).x < tab.center().x,
            "after its name, it points back"
        );
        assert!(
            tip(true).x > tab.center().x,
            "before its name, it points on"
        );

        connector.side = NetLabelSide::Right;
        let layout = net_label_layout(&connector);
        let (tab, _) = layout.tab.expect("a connector has a tab");
        assert!(
            tab.min.x > layout.corner.x,
            "read right, the tab follows the name"
        );
    }

    #[test]
    fn an_amplifiers_name_and_value_stand_clear_of_its_supply_leads() {
        for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
            let part = op_amp(rotation);
            let name = instance_text_placement(&part, None, InstanceText::Name);
            let value = instance_text_placement(&part, None, InstanceText::Value);
            let name = text_box(name, &part.name, INSTANCE_NAME_WORLD);
            let value = text_box(value, &part.value, INSTANCE_VALUE_WORLD);
            for (pin, at) in part.terminal_positions_resolved(None) {
                let (from, to) = wire_from(&part, at);
                assert!(
                    !crosses(name, from, to),
                    "{rotation:?}: the name {name:?} stands on pin {pin}'s lead {from:?}-{to:?}"
                );
                assert!(
                    !crosses(value, from, to),
                    "{rotation:?}: the value {value:?} stands on pin {pin}'s lead {from:?}-{to:?}"
                );
            }
        }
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

/// Where a bus's declaration (`DATA[7:0]`) stands: its bottom-left corner
/// off the bus's last point. A bus with no declaration letters nothing.
pub fn bus_declaration_placement(bus: &Bus) -> Option<PlacedText> {
    bus.declaration.as_ref()?;
    let end = bus.points.last()?;
    Some(PlacedText::new(
        LayoutPoint::new(
            end.x as f32 + BUS_DECLARATION_OFFSET.x,
            end.y as f32 + BUS_DECLARATION_OFFSET.y,
        ),
        TextEdge::Start,
        TextEdge::End,
    ))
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
/// whichever side that is. A supply symbol's name stands level past its
/// bar or arrow, whichever way the symbol points: centred on its pin above
/// or below it, or beside it, centred on the stem.
pub fn net_label_name_corner(label: &NetLabel) -> LayoutPoint {
    let (x, y) = (label.pos.x as f32, label.pos.y as f32);
    if label.drawing != NetLabelDrawing::Native {
        return lettered_name_corner(label);
    }
    let width = net_label_display_name(label).chars().count() as f32 * NET_LABEL_GLYPH_WIDTH_WORLD;
    let Some(direction) = label.kind.supply_direction() else {
        let (across, down) = (NET_LABEL_OFFSET.x, -NET_LABEL_OFFSET.y);
        return match label.side {
            NetLabelSide::Right => LayoutPoint::new(x + across, y - down),
            NetLabelSide::Left => LayoutPoint::new(x - across - width, y - down),
            NetLabelSide::Above
            | NetLabelSide::RisingAbove
            | NetLabelSide::RisingBelow
            | NetLabelSide::RisingBeside => LayoutPoint::new(x - width * 0.5, y - down),
            NetLabelSide::Below => LayoutPoint::new(
                x - width * 0.5,
                y + down + NET_LABEL_FONT_WORLD * LINE_BOX_EM,
            ),
            NetLabelSide::BelowRight => {
                LayoutPoint::new(x + across, y + down + NET_LABEL_FONT_WORLD * LINE_BOX_EM)
            }
        };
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
    if let NetLabelDrawing::Outlined { outline, .. } = label.drawing {
        // KiCad centres the capitals on the label's point, the name starting
        // inside its outline's near end.
        let across = outlined_name_start(size, outline);
        let centred = size * (CAP_HEIGHT_EM * 0.5 + DESCENT_EM);
        return match label.side {
            NetLabelSide::Left => LayoutPoint::new(x - across - width, y + centred),
            NetLabelSide::RisingAbove | NetLabelSide::RisingBeside => {
                LayoutPoint::new(x + centred, y - across)
            }
            NetLabelSide::RisingBelow => LayoutPoint::new(x + centred, y + across + width),
            NetLabelSide::Right
            | NetLabelSide::BelowRight
            | NetLabelSide::Above
            | NetLabelSide::Below => LayoutPoint::new(x + across, y + centred),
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
            NetLabelSide::Left => LayoutPoint::new(x - width, y - clear),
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
        NetLabelSide::Left => {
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
const OUTLINE_MARGIN_EM: f32 = 0.375;

/// How far along its run from the point a global label's name starts:
/// KiCad's margin, and three quarters of the name's height past an arrow at
/// the point.
fn outlined_name_start(size: f32, outline: LabelOutline) -> f32 {
    let arrow = match outline {
        LabelOutline::Input | LabelOutline::Bidirectional | LabelOutline::TriState => 0.75,
        LabelOutline::Output | LabelOutline::Passive => 0.0,
    };
    size * (OUTLINE_MARGIN_EM + arrow)
}

/// The outline KiCad draws round a global label's name, as strokes in world
/// units: a box the name's height and two margins high, its length the
/// name's and two margins, with an arrow half that height long at the point,
/// at the far end, at both or at neither. Any other label draws none.
pub fn net_label_outline(label: &NetLabel) -> Vec<[LayoutPoint; 2]> {
    let NetLabelDrawing::Outlined { outline, .. } = label.drawing else {
        return Vec::new();
    };
    let size = net_label_font_world(label);
    let width = net_label_display_name(label).chars().count() as f32 * NET_LABEL_GLYPH_WIDTH_WORLD
        / NET_LABEL_FONT_WORLD
        * size;
    let margin = size * OUTLINE_MARGIN_EM;
    let half = size * 0.5 + margin;
    let (near, far) = match outline {
        LabelOutline::Input => (half, 0.0),
        LabelOutline::Output => (0.0, half),
        LabelOutline::Bidirectional | LabelOutline::TriState => (half, half),
        LabelOutline::Passive => (0.0, 0.0),
    };
    let end = near + width + 2.0 * margin;
    // Along the label's run from its point, and across it.
    let run = [
        (0.0, 0.0),
        (near, -half),
        (end, -half),
        (end + far, 0.0),
        (end, half),
        (near, half),
        (0.0, 0.0),
    ];
    let (x, y) = (label.pos.x as f32, label.pos.y as f32);
    let at = |(along, across): (f32, f32)| match label.side {
        NetLabelSide::Left => LayoutPoint::new(x - along, y + across),
        NetLabelSide::RisingAbove | NetLabelSide::RisingBeside => {
            LayoutPoint::new(x + across, y - along)
        }
        NetLabelSide::RisingBelow => LayoutPoint::new(x + across, y + along),
        NetLabelSide::Right
        | NetLabelSide::BelowRight
        | NetLabelSide::Above
        | NetLabelSide::Below => LayoutPoint::new(x + along, y + across),
    };
    run.windows(2)
        .map(|pair| [at(pair[0]), at(pair[1])])
        .collect()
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
    /// An off-sheet connector's tab beside a name of the estimated width:
    /// after it, or before it when [`connector_tab_leads`] says so.
    pub tab: Option<(LayoutRect, CrossSheetPortDirection)>,
}

/// Whether an off-sheet connector's tab stands before its name rather than
/// after it. A name read to the left of its point ends just short of the
/// point, so its tab stands at the far end of it, clear of the point and of
/// the pin or wire the label names; the tab's arrow turns with it.
pub fn connector_tab_leads(label: &NetLabel) -> bool {
    label.side == NetLabelSide::Left
}

pub fn net_label_layout(label: &NetLabel) -> NetLabelLayout<'_> {
    let name = net_label_display_name(label);
    let corner = net_label_name_corner(label);
    let height = NET_LABEL_FONT_WORLD * LINE_BOX_EM;
    let tab = label.kind.off_sheet_direction().map(|direction| {
        let left = if connector_tab_leads(label) {
            corner.x - CONNECTOR_TAB_GAP_WORLD - CONNECTOR_TAB_WIDTH_WORLD
        } else {
            corner.x
                + name.chars().count() as f32 * NET_LABEL_GLYPH_WIDTH_WORLD
                + CONNECTOR_TAB_GAP_WORLD
        };
        let min = LayoutPoint::new(left, corner.y - height);
        (
            LayoutRect {
                min,
                max: LayoutPoint::new(min.x + CONNECTOR_TAB_WIDTH_WORLD, min.y + height),
            },
            direction,
        )
    });
    NetLabelLayout {
        name,
        font_size: net_label_font_world(label),
        corner,
        upward: match &label.drawing {
            NetLabelDrawing::Native => false,
            NetLabelDrawing::Artwork(artwork) => artwork.name.is_some_and(|name| name.upward),
            NetLabelDrawing::Lettered { .. }
            | NetLabelDrawing::Outlined { .. }
            | NetLabelDrawing::OpenPin => label.side.reads_upward(),
        },
        diamond_half: match label.drawing {
            NetLabelDrawing::Native => NET_LABEL_DIAMOND_HALF_WORLD,
            NetLabelDrawing::Lettered { .. }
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
        tab,
    }
}

/// The marks inside a connector tab, in whatever space `rect` is in: the
/// schematic port glyph's arrow with its head at the end the signal travels
/// toward, both heads when the net is bidirectional, and a barred stem for
/// a supply. The arrow of a tab that `leads` its name is turned end for
/// end, so an arriving signal still points at the name.
pub fn connector_tab_marks(
    rect: LayoutRect,
    direction: CrossSheetPortDirection,
    leads: bool,
) -> Vec<[LayoutPoint; 2]> {
    let marks = tab_marks_after_name(rect, direction);
    if !leads {
        return marks;
    }
    let mirror = |point: LayoutPoint| LayoutPoint::new(rect.min.x + rect.max.x - point.x, point.y);
    marks
        .into_iter()
        .map(|[start, end]| [mirror(start), mirror(end)])
        .collect()
}

fn tab_marks_after_name(
    rect: LayoutRect,
    direction: CrossSheetPortDirection,
) -> Vec<[LayoutPoint; 2]> {
    let center = rect.center();
    let reach = rect.width() * 0.28;
    let head = rect.width() * 0.16;
    let rise = rect.height() * 0.20;
    let left = LayoutPoint::new(center.x - reach, center.y);
    let right = LayoutPoint::new(center.x + reach, center.y);

    if matches!(direction, CrossSheetPortDirection::Supply) {
        return vec![
            [
                LayoutPoint::new(left.x, center.y - rise),
                LayoutPoint::new(right.x, center.y - rise),
            ],
            [
                LayoutPoint::new(center.x, center.y - rise),
                LayoutPoint::new(center.x, center.y + rise),
            ],
        ];
    }

    let mut marks = vec![[left, right]];
    if matches!(
        direction,
        CrossSheetPortDirection::Input | CrossSheetPortDirection::InOut
    ) {
        marks.push([left, LayoutPoint::new(left.x + head, center.y - rise)]);
        marks.push([left, LayoutPoint::new(left.x + head, center.y + rise)]);
    }
    if matches!(
        direction,
        CrossSheetPortDirection::Output | CrossSheetPortDirection::InOut
    ) {
        marks.push([right, LayoutPoint::new(right.x - head, center.y - rise)]);
        marks.push([right, LayoutPoint::new(right.x - head, center.y + rise)]);
    }
    marks
}
