//! Role-aware generated symbols for hierarchical cell instances.
//!
//! The schematic-from-ports analog of Virtuoso's "Create Cellview From
//! Cellview": a cell's interface ports produce a symbol whose pins land by
//! electrical role — inputs on the left edge, outputs and bidirectional pins
//! on the right, positive supplies on top, negative supplies and grounds
//! below, a thermal node on the bottom edge right of the rails. An amplifier
//! pin set draws the amplifier triangle, and a transistor's drain, gate,
//! source and bulk draw the four-terminal MOSFET. Every pin sits on the routing grid,
//! and the pin sequence stays in interface order so terminal index N is
//! always `.SUBCKT` port N.
//!
//! The block is sized to its own contents: the body is wide enough to print
//! every pin name inside it at the one pin-text size without the two name
//! columns meeting, and tall enough to keep the busier edge on the pin
//! pitch. Everything a renderer needs to draw one — body outline, which edge
//! a pin belongs to, where its lead ends, where and whether its name goes —
//! is published here, so the canvas and the printed sheet cannot drift
//! apart.

use rspice_design_model::symbol_geometry::{
    SymbolFill, SymbolShape, SymbolStyle, rectangle_corners,
};
use rspice_design_model::symbol_pin::SymbolPinSide;

use rspice_design_model::Point;
use rspice_design_model::port::{PinRole, PortDirection, PortSpec};

use crate::pin_roles::interface_pin;

/// Full width of the block catalog artwork is drawn against (terminals at
/// ±width/2).
pub const GENERATED_WIDTH: i32 = 60;
/// Lead length between a terminal and the body outline: one grid.
pub const GENERATED_STUB: i32 = 10;
/// Pin-name type size in symbol units: 8 pt at 100% zoom, which every
/// display draws above the legibility floor.
pub const GENERATED_PIN_LABEL_SIZE: f32 = 8.0;
/// Clear space between the body outline and a pin name.
pub const GENERATED_LABEL_GUTTER: i32 = 4;
/// Half the letter height of an instance's name and value, which are set
/// centred on their anchors.
const INSTANCE_LABEL_HALF_HEIGHT: i32 = 4;
/// Longest pin name printed in full. Imported interfaces may carry names far
/// past anything readable; the block stops growing for them and the renderer
/// elides instead, so one pathological port cannot produce a symbol nobody
/// can place.
pub const GENERATED_PIN_LABEL_MAX_CHARS: usize = 24;
/// Narrowest body a generated block draws.
const MIN_BODY_WIDTH: i32 = 60;
/// Vertical pitch between side pins, one routing-grid pair.
const PIN_PITCH: i32 = 20;

/// Spacing for generated rectangular symbols, in schematic units. A pitch
/// spans an even number of grid steps so an even row count stays on-grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockSpacing {
    pub pitch: i32,
    pub padding: i32,
}

impl Default for BlockSpacing {
    fn default() -> Self {
        Self {
            pitch: PIN_PITCH,
            padding: 0,
        }
    }
}

impl BlockSpacing {
    pub fn normalized(self) -> Self {
        Self {
            pitch: match self.pitch {
                40 | 60 => self.pitch,
                _ => PIN_PITCH,
            },
            padding: match self.padding {
                10 | 20 => self.padding,
                _ => 0,
            },
        }
    }
}
/// Horizontal pitch between pins sharing the top or bottom edge.
const RAIL_PITCH: i32 = 20;
/// Height and depth of a clock input's dynamic-input wedge.
const CLOCK_WEDGE_HALF: i32 = 3;
const CLOCK_WEDGE_DEPTH: i32 = 4;
/// Half-width of a thermal tap's bar and its distance from the body.
const THERMAL_BAR_HALF: i32 = 3;
/// A current output's arrow: its half width and its length along the lead.
const CURRENT_ARROW_HALF: i32 = 3;
const CURRENT_ARROW_LENGTH: i32 = 6;
const THERMAL_BAR_INSET: i32 = 4;

/// How wide a column of pin names is, in symbol units.
#[derive(Debug, Clone, Copy)]
struct NameMetrics {
    /// Monospace advance per character. IBM Plex Mono advances 600/1000 em.
    advance: f32,
    gutter: i32,
    column_gap: i32,
}

/// Names at [`GENERATED_PIN_LABEL_SIZE`].
const PRINTED_NAMES: NameMetrics = NameMetrics {
    advance: GENERATED_PIN_LABEL_SIZE * 0.6,
    gutter: GENERATED_LABEL_GUTTER,
    column_gap: 8,
};

/// The 5-unit names the block catalog artwork was drawn against. Catalog
/// artwork prints no names, but its terminals sit where this block put them.
const ARTWORK_NAMES: NameMetrics = NameMetrics {
    advance: 3.0,
    gutter: 3,
    column_gap: 4,
};

/// One pin of a generated symbol, in interface order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedPin {
    /// Port name (drawn inside the body, beside its lead).
    pub name: String,
    /// Declared direction.
    pub direction: PortDirection,
    /// Body edge this pin belongs to.
    pub side: SymbolPinSide,
    /// Terminal offset from the symbol origin, unrotated grid units.
    pub offset: Point,
}

/// What a generated symbol draws at a pin besides its lead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PinMark {
    #[default]
    Plain,
    /// The dynamic-input wedge inside the body at the lead.
    Clock,
    /// A thermal tap: the bar across the lead of a temperature node.
    Thermal,
    /// A current output: a filled arrow on the lead, pointing out of the
    /// body.
    CurrentOut,
}

/// What a generated symbol knows about one port besides its name and
/// direction: its role and its mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterfacePin {
    pub role: PinRole,
    pub mark: PinMark,
}

impl InterfacePin {
    pub const fn new(role: PinRole) -> Self {
        Self {
            role,
            mark: PinMark::Plain,
        }
    }

    /// The edge the generation rules give this pin on a block.
    pub const fn inferred_side(self) -> SymbolPinSide {
        if matches!(self.mark, PinMark::Thermal) {
            return SymbolPinSide::Bottom;
        }
        match self.role {
            PinRole::NonInvertingInput
            | PinRole::InvertingInput
            | PinRole::Input
            | PinRole::Gate => SymbolPinSide::Left,
            PinRole::Output | PinRole::Bidirectional | PinRole::Bulk => SymbolPinSide::Right,
            PinRole::PositiveSupply | PinRole::Drain => SymbolPinSide::Top,
            PinRole::NegativeSupply | PinRole::Ground | PinRole::Source => SymbolPinSide::Bottom,
        }
    }

    /// This pin standing on `side` of a block: as it is where its role
    /// already puts it there, otherwise with the role that edge takes, an
    /// input on the left, a bidirectional pin on the right, a rail on top or
    /// below. A thermal tap's bar is drawn only below.
    pub fn on_side(self, side: SymbolPinSide) -> Self {
        if self.inferred_side() == side {
            return self;
        }
        let role = match side {
            SymbolPinSide::Left => PinRole::Input,
            SymbolPinSide::Right => PinRole::Bidirectional,
            SymbolPinSide::Top => PinRole::PositiveSupply,
            SymbolPinSide::Bottom => PinRole::NegativeSupply,
        };
        let mark = match self.mark {
            PinMark::Thermal => PinMark::Plain,
            mark => mark,
        };
        Self { role, mark }
    }
}

/// How a generated symbol letters one pin's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinLabel {
    /// Inside the body, the standard gutter in from the outline.
    Inside,
    /// Inside the body, starting this far in from the terminal: past a mark
    /// drawn at the lead.
    InsideFrom(i32),
    /// Inside the body and level, centred over the lead of a pin on the
    /// bottom edge, where [`Self::Inside`] turns the name along the lead.
    Level,
    /// Not lettered; the body's drawing names the pin.
    Hidden,
}

/// A name a body letters, and where it is centred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedTitle {
    pub text: String,
    pub at: Point,
}

/// The body a generated symbol draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedBody {
    /// A rectangle sized to the pin names.
    Block,
    /// The amplifier triangle: non-inverting input upper left, inverting
    /// lower left, output at the apex, positive supply on top and negative
    /// supply or ground below.
    Amplifier,
    /// The four-terminal MOSFET: gate on the left, drain on top, source
    /// below and bulk on the right, the arrow on the source pointing away
    /// from an N channel and to a P channel.
    Mosfet(Channel),
}

/// A transistor's channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    N,
    P,
}

/// A complete generated symbol: pins plus body extents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedSymbol {
    /// Pins in interface order (terminal index == port index).
    pub pins: Vec<GeneratedPin>,
    /// Full symbol width (terminal to terminal).
    pub width: i32,
    /// Full symbol height, centred on the origin, holding every terminal.
    pub height: i32,
    pub body: GeneratedBody,
    /// Corner-to-corner extents of the drawn body.
    pub body_extent: (Point, Point),
    /// How each pin's name is lettered, parallel to `pins`.
    pub labels: Vec<PinLabel>,
    /// What each pin draws besides its lead, parallel to `pins`.
    pub marks: Vec<PinMark>,
    /// What the body letters, as a converter's "ADC".
    pub title: Option<GeneratedTitle>,
}

impl GeneratedSymbol {
    /// A block whose pins a catalog places itself: the body one stub inside
    /// the side terminals, every name lettered inside it.
    pub fn fixed_block(pins: Vec<GeneratedPin>, width: i32, height: i32) -> Self {
        let (half_width, half_height) = (body_half_width(width), body_half_height(height));
        let count = pins.len();
        Self {
            pins,
            width,
            height,
            body: GeneratedBody::Block,
            body_extent: (
                Point::new(-half_width, -half_height),
                Point::new(half_width, half_height),
            ),
            labels: vec![PinLabel::Inside; count],
            marks: vec![PinMark::Plain; count],
            title: None,
        }
    }

    /// Symbol extents as `(width, height)` grid units.
    pub fn dimensions(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    /// Half-width of the drawn body.
    pub fn body_half_width(&self) -> i32 {
        let (min, max) = self.body_extent;
        (max.x - min.x) / 2
    }

    /// Corner-to-corner extents of the drawn body.
    pub fn body_bounds(&self) -> (Point, Point) {
        self.body_extent
    }

    /// The body as polylines, each with whether it closes, clock wedges
    /// included: what a placed block draws, on the canvas and on the printed
    /// sheet alike.
    pub fn body_outline(&self) -> Vec<(Vec<Point>, bool)> {
        self.outline(true)
    }

    /// The body as a symbol document stores it: the outline without the
    /// clock wedges, which the clock pins draw as their style.
    pub fn artwork_outline(&self) -> Vec<(Vec<Point>, bool)> {
        self.outline(false)
    }

    fn outline(&self, clock_wedges: bool) -> Vec<(Vec<Point>, bool)> {
        let (min, max) = self.body_extent;
        let mut outline = match self.body {
            GeneratedBody::Block => vec![(rectangle_corners(min, max).to_vec(), true)],
            GeneratedBody::Amplifier => amplifier_outline(&self.pins, min, max),
            GeneratedBody::Mosfet(channel) => mosfet_strokes(self.pins.len())
                .into_iter()
                .map(|points| (points, false))
                .chain([(mosfet_arrow(channel).to_vec(), true)])
                .collect(),
        };
        outline.extend(
            self.mark_outlines(clock_wedges)
                .into_iter()
                .map(|(points, closed, _)| (points, closed)),
        );
        outline
    }

    /// The body as symbol shapes: a block's box is a rectangle, so editing
    /// it keeps it one; the triangle and the pin marks are lines.
    pub fn body_shapes(&self) -> Vec<SymbolShape> {
        let (min, max) = self.body_extent;
        let body = match self.body {
            GeneratedBody::Block => vec![SymbolShape::Rectangle {
                min,
                max,
                style: Default::default(),
            }],
            GeneratedBody::Amplifier => amplifier_outline(&self.pins, min, max)
                .into_iter()
                .map(|(points, closed)| SymbolShape::Polyline {
                    points,
                    closed,
                    style: Default::default(),
                })
                .collect(),
            GeneratedBody::Mosfet(channel) => mosfet_strokes(self.pins.len())
                .into_iter()
                .map(|points| SymbolShape::Polyline {
                    points,
                    closed: false,
                    style: Default::default(),
                })
                .chain([SymbolShape::Polyline {
                    points: mosfet_arrow(channel).to_vec(),
                    closed: true,
                    style: SymbolStyle {
                        fill: SymbolFill::Solid,
                        ..Default::default()
                    },
                }])
                .collect(),
        };
        let title = self.title.iter().map(|title| SymbolShape::Text {
            anchor: title.at,
            text: title.text.clone(),
            size: rspice_design_model::symbol_geometry::SymbolTextSize::Normal,
            align: rspice_design_model::symbol_geometry::SymbolTextAlign::Center,
            rotation: Default::default(),
        });
        body.into_iter()
            .chain(
                self.mark_outlines(false)
                    .into_iter()
                    .map(|(points, closed, filled)| SymbolShape::Polyline {
                        points,
                        closed,
                        style: if filled {
                            SymbolStyle {
                                fill: SymbolFill::Solid,
                                ..Default::default()
                            }
                        } else {
                            Default::default()
                        },
                    }),
            )
            .chain(title)
            .collect()
    }

    /// The thermal bars the pins carry, and their clock wedges when
    /// `clock_wedges` asks for them.
    /// Each mark's points, whether they close and whether they fill.
    fn mark_outlines(&self, clock_wedges: bool) -> Vec<(Vec<Point>, bool, bool)> {
        let mut outline = Vec::new();
        for (pin, mark) in self.pins.iter().zip(&self.marks) {
            let at = lead_inner(pin.offset, pin.side, Some(self.body_extent));
            let step = inward_step(pin.side);
            let across = Point::new(step.y, step.x);
            let point = |along: i32, side: i32| {
                Point::new(
                    at.x + step.x * along + across.x * side,
                    at.y + step.y * along + across.y * side,
                )
            };
            match mark {
                PinMark::Plain => {}
                PinMark::Clock if !clock_wedges => {}
                PinMark::Clock => outline.push((
                    vec![
                        point(0, CLOCK_WEDGE_HALF),
                        point(CLOCK_WEDGE_DEPTH, 0),
                        point(0, -CLOCK_WEDGE_HALF),
                    ],
                    false,
                    false,
                )),
                PinMark::Thermal => outline.push((
                    vec![
                        point(-THERMAL_BAR_INSET, THERMAL_BAR_HALF),
                        point(-THERMAL_BAR_INSET, -THERMAL_BAR_HALF),
                    ],
                    false,
                    false,
                )),
                PinMark::CurrentOut => outline.push((
                    vec![
                        point(0, CURRENT_ARROW_HALF),
                        point(-CURRENT_ARROW_LENGTH, 0),
                        point(0, -CURRENT_ARROW_HALF),
                    ],
                    true,
                    true,
                )),
            }
        }
        outline
    }

    /// Where the instance name goes: on the body's left edge, the line it is
    /// centred on far enough up that its letters end a gutter above the
    /// topmost thing the symbol draws. Where leads leave the block above, a
    /// long name would run across them and the wires that go on from them, so
    /// it stands right of the last, just above the body. An amplifier and a
    /// MOSFET letter it beside their bodies instead, as
    /// [`Self::amplifier_label_anchors`] and [`Self::mosfet_label_anchors`]
    /// say.
    pub fn name_anchor(&self) -> Point {
        match self.body {
            GeneratedBody::Block => {}
            GeneratedBody::Amplifier => return self.amplifier_label_anchors().0,
            GeneratedBody::Mosfet(_) => return self.mosfet_label_anchors().0,
        }
        let (min, _) = self.body_extent;
        if let Some(x) = self.right_of_leads(SymbolPinSide::Top) {
            return Point::new(
                x,
                min.y - GENERATED_LABEL_GUTTER - INSTANCE_LABEL_HALF_HEIGHT,
            );
        }
        let top = self
            .pins
            .iter()
            .map(|pin| pin.offset.y)
            .chain([min.y])
            .min()
            .unwrap_or(min.y);
        Point::new(
            min.x,
            top - GENERATED_LABEL_GUTTER - INSTANCE_LABEL_HALF_HEIGHT,
        )
    }

    /// Where the cell name goes: on the body's left edge, its letters
    /// starting a gutter below the lowest terminal or body edge. A block with
    /// leads below letters it right of the last, just under the body, where
    /// the wires that leave its pins run past it. An amplifier
    /// and a MOSFET letter it beside their bodies instead, as
    /// [`Self::amplifier_label_anchors`] and [`Self::mosfet_label_anchors`]
    /// say.
    pub fn value_anchor(&self) -> Point {
        match self.body {
            GeneratedBody::Block => {}
            GeneratedBody::Amplifier => return self.amplifier_label_anchors().1,
            GeneratedBody::Mosfet(_) => return self.mosfet_label_anchors().1,
        }
        let (min, max) = self.body_extent;
        if let Some(x) = self.right_of_leads(SymbolPinSide::Bottom) {
            return Point::new(
                x,
                max.y + GENERATED_LABEL_GUTTER + INSTANCE_LABEL_HALF_HEIGHT,
            );
        }
        let bottom = self
            .pins
            .iter()
            .map(|pin| pin.offset.y)
            .chain([max.y])
            .max()
            .unwrap_or(max.y);
        Point::new(
            min.x,
            bottom + GENERATED_LABEL_GUTTER + INSTANCE_LABEL_HALF_HEIGHT,
        )
    }

    /// The first place right of every lead that leaves the body by `side`;
    /// `None` where none does.
    fn right_of_leads(&self, side: SymbolPinSide) -> Option<i32> {
        self.pins
            .iter()
            .filter(|pin| pin.side == side)
            .map(|pin| pin.offset.x + GENERATED_LABEL_GUTTER)
            .max()
    }

    /// Where an amplifier letters its name and its value: right of the two
    /// rail leads, the name between the upper sloped edge and the line of the
    /// positive rail's terminal, the value between the lower edge and the
    /// negative rail's. Lettered on the body's left edge above and below, as
    /// a block is, a cell name of a few letters ran across the negative rail
    /// and what it ties to; here a rail's wire or ground leaves away from
    /// both lines.
    fn amplifier_label_anchors(&self) -> (Point, Point) {
        let (min, max) = self.body_extent;
        let inset = GENERATED_LABEL_GUTTER + INSTANCE_LABEL_HALF_HEIGHT;
        (
            Point::new(GENERATED_LABEL_GUTTER, min.y + inset),
            Point::new(GENERATED_LABEL_GUTTER, max.y - inset),
        )
    }

    /// Where a MOSFET letters its name and its value, as the built-in
    /// transistors do: beside the body a gutter past the drain lead, on the
    /// drain's side of the bulk lead, the value nearer it and the name above
    /// the value. Lettered on the body's left edge above and below, as a
    /// block is, a cell name of a few letters ran across the drain lead and
    /// the wire leaving it; here nothing the drawing draws stands in the
    /// way, and the bulk's tie to the source runs on the lead's other side.
    fn mosfet_label_anchors(&self) -> (Point, Point) {
        let (_, max) = self.body_extent;
        let x = max.x + GENERATED_LABEL_GUTTER;
        let line = 2 * INSTANCE_LABEL_HALF_HEIGHT + GENERATED_LABEL_GUTTER;
        // The value's descenders end clear of the bulk lead along y = 0.
        let value = -(GENERATED_LABEL_GUTTER + 2 * INSTANCE_LABEL_HALF_HEIGHT);
        (Point::new(x, value - line), Point::new(x, value))
    }
}

/// Full width and height of the amplifier template: terminals at ±40.
const AMPLIFIER_SIZE: i32 = 80;
/// Inputs sit one pin pitch apart, centred on the output.
const AMPLIFIER_INPUT_Y: i32 = PIN_PITCH;
/// The `+` and `-` marks: 8 units long, 4 in from the left edge.
const AMPLIFIER_MARK_INSET: i32 = 4;
const AMPLIFIER_MARK_LENGTH: i32 = 8;

fn amplifier_outline(pins: &[GeneratedPin], min: Point, max: Point) -> Vec<(Vec<Point>, bool)> {
    // Rail terminals sit on the body box; their leads continue inside it to
    // the sloped edges, which cross x = 0 halfway.
    let edge = max.y / 2;
    let left = min.x + AMPLIFIER_MARK_INSET;
    let right = left + AMPLIFIER_MARK_LENGTH;
    let centre = (left + right) / 2;
    let half = AMPLIFIER_MARK_LENGTH / 2;
    let mut outline = vec![(
        vec![min, Point::new(max.x, 0), Point::new(min.x, max.y)],
        true,
    )];
    for pin in pins {
        match pin.side {
            SymbolPinSide::Top => outline.push((vec![pin.offset, Point::new(0, -edge)], false)),
            SymbolPinSide::Bottom => outline.push((vec![pin.offset, Point::new(0, edge)], false)),
            SymbolPinSide::Left | SymbolPinSide::Right => {}
        }
    }
    outline.extend([
        (
            vec![
                Point::new(left, -AMPLIFIER_INPUT_Y),
                Point::new(right, -AMPLIFIER_INPUT_Y),
            ],
            false,
        ),
        (
            vec![
                Point::new(centre, -AMPLIFIER_INPUT_Y - half),
                Point::new(centre, -AMPLIFIER_INPUT_Y + half),
            ],
            false,
        ),
        (
            vec![
                Point::new(left, AMPLIFIER_INPUT_Y),
                Point::new(right, AMPLIFIER_INPUT_Y),
            ],
            false,
        ),
    ]);
    outline
}

/// Interface indices of an amplifier pin set: one input of each polarity,
/// one output, at most one positive supply and at most one negative supply
/// or ground, and nothing else. Comparators share the set.
struct AmplifierPins {
    non_inverting: usize,
    inverting: usize,
    output: usize,
    positive: Option<usize>,
    negative: Option<usize>,
}

fn amplifier_pins(roles: &[PinRole]) -> Option<AmplifierPins> {
    let at_most_one = |wanted: &[PinRole]| {
        let mut found = roles
            .iter()
            .enumerate()
            .filter(|(_, role)| wanted.contains(role));
        match (found.next(), found.next()) {
            (first, None) => Some(first.map(|(index, _)| index)),
            _ => None,
        }
    };
    let pins = AmplifierPins {
        non_inverting: at_most_one(&[PinRole::NonInvertingInput])??,
        inverting: at_most_one(&[PinRole::InvertingInput])??,
        output: at_most_one(&[PinRole::Output])??,
        positive: at_most_one(&[PinRole::PositiveSupply])?,
        negative: at_most_one(&[PinRole::NegativeSupply, PinRole::Ground])?,
    };
    let counted = 3 + usize::from(pins.positive.is_some()) + usize::from(pins.negative.is_some());
    (counted == roles.len()).then_some(pins)
}

/// Whether `roles` are an amplifier's pin set, the set a generated symbol
/// draws as the amplifier triangle.
pub fn is_amplifier_pin_set(roles: &[PinRole]) -> bool {
    amplifier_pins(roles).is_some()
}

/// The amplifier triangle for `ports`. Its drawing names every pin, so none
/// is lettered: `+` and `-` mark the inputs, the apex is the output, and the
/// rails are known by where they stand, positive on top.
fn generate_amplifier(ports: &[PortSpec], pins: &AmplifierPins) -> GeneratedSymbol {
    let half = AMPLIFIER_SIZE / 2;
    let mut placement = vec![
        (
            SymbolPinSide::Bottom,
            Point::new(0, half),
            PinRole::Bidirectional
        );
        ports.len()
    ];
    placement[pins.non_inverting] = (
        SymbolPinSide::Left,
        Point::new(-half, -AMPLIFIER_INPUT_Y),
        PinRole::NonInvertingInput,
    );
    placement[pins.inverting] = (
        SymbolPinSide::Left,
        Point::new(-half, AMPLIFIER_INPUT_Y),
        PinRole::InvertingInput,
    );
    placement[pins.output] = (SymbolPinSide::Right, Point::new(half, 0), PinRole::Output);
    if let Some(positive) = pins.positive {
        placement[positive] = (
            SymbolPinSide::Top,
            Point::new(0, -half),
            PinRole::PositiveSupply,
        );
    }
    if let Some(negative) = pins.negative {
        placement[negative] = (
            SymbolPinSide::Bottom,
            Point::new(0, half),
            PinRole::NegativeSupply,
        );
    }
    let half_body = half - GENERATED_STUB;
    GeneratedSymbol {
        pins: ports
            .iter()
            .zip(&placement)
            .map(|(port, (side, offset, role))| GeneratedPin {
                name: port.name.clone(),
                direction: pin_direction(port.direction, *role),
                side: *side,
                offset: *offset,
            })
            .collect(),
        width: AMPLIFIER_SIZE,
        height: AMPLIFIER_SIZE,
        body: GeneratedBody::Amplifier,
        body_extent: (Point::new(-half_body, -half), Point::new(half_body, half)),
        labels: vec![PinLabel::Hidden; ports.len()],
        marks: vec![PinMark::Plain; ports.len()],
        title: None,
    }
}

/// Full width and height of the MOSFET template: the house four-terminal
/// MOSFET's 40 by 80, terminals at the drawing's edges.
const MOSFET_WIDTH: i32 = 40;
const MOSFET_HEIGHT: i32 = 80;

/// The MOSFET's strokes, the house four-terminal drawing's: the gate lead
/// and plate, the channel broken in three for an enhancement device, and
/// the drain, source and bulk leads meeting it. A three-terminal one, a
/// power MOSFET, has its bulk tied to its source inside the drawing.
fn mosfet_strokes(terminals: usize) -> Vec<Vec<Point>> {
    let points = |list: &[(i32, i32)]| list.iter().map(|&(x, y)| Point::new(x, y)).collect();
    vec![
        points(&[(-20, 0), (-7, 0)]),
        points(&[(-7, -28), (-7, 28)]),
        points(&[(-3, -28), (-3, -10)]),
        points(&[(-3, -4), (-3, 4)]),
        points(&[(-3, 10), (-3, 28)]),
        points(&[(20, -40), (20, -28), (-3, -28)]),
        points(&[(20, 40), (20, 28), (-3, 28)]),
        if terminals == 3 {
            points(&[(-3, 0), (20, 0), (20, 28)])
        } else {
            points(&[(20, 0), (-3, 0)])
        },
    ]
}

/// The arrow that marks the source: away from the channel for N, to it for P.
fn mosfet_arrow(channel: Channel) -> [Point; 3] {
    match channel {
        Channel::N => [Point::new(13, 28), Point::new(6, 25), Point::new(6, 31)],
        Channel::P => [Point::new(0, 28), Point::new(7, 25), Point::new(7, 31)],
    }
}

/// Whether `roles` are a power MOSFET's pin set: a drain, a gate and a
/// source, each once, the bulk tied to the source inside.
fn is_power_mosfet_pin_set(roles: &[PinRole]) -> bool {
    let power = [PinRole::Drain, PinRole::Gate, PinRole::Source];
    roles.len() == power.len()
        && power
            .iter()
            .all(|role| roles.iter().filter(|named| *named == role).count() == 1)
}

/// Whether `roles` are a transistor's pin set: a drain, a gate, a source and
/// a bulk, each once, the set a generated symbol draws as the MOSFET.
pub fn is_transistor_pin_set(roles: &[PinRole]) -> bool {
    let transistor = [
        PinRole::Drain,
        PinRole::Gate,
        PinRole::Source,
        PinRole::Bulk,
    ];
    roles.len() == transistor.len()
        && transistor
            .iter()
            .all(|role| roles.iter().filter(|named| *named == role).count() == 1)
}

/// The four-terminal MOSFET of `channel` for `ports` whose `roles` are a
/// transistor's pin set, or `None` when they are not. Its drawing names
/// every pin, so none is lettered: the gate is on the left, the drain on
/// top, the source below and the bulk on the right, where the house MOSFET
/// and the built-in transistors put them.
pub fn generate_transistor(
    ports: &[PortSpec],
    roles: &[PinRole],
    channel: Channel,
) -> Option<GeneratedSymbol> {
    if ports.len() != roles.len()
        || !(is_transistor_pin_set(roles) || is_power_mosfet_pin_set(roles))
    {
        return None;
    }
    let (half_width, half_height) = (MOSFET_WIDTH / 2, MOSFET_HEIGHT / 2);
    let pins = ports
        .iter()
        .zip(roles)
        .map(|(port, role)| {
            let (side, offset) = match role {
                PinRole::Drain => (SymbolPinSide::Top, Point::new(half_width, -half_height)),
                PinRole::Gate => (SymbolPinSide::Left, Point::new(-half_width, 0)),
                PinRole::Source => (SymbolPinSide::Bottom, Point::new(half_width, half_height)),
                _ => (SymbolPinSide::Right, Point::new(half_width, 0)),
            };
            GeneratedPin {
                name: port.name.clone(),
                direction: port.direction,
                side,
                offset,
            }
        })
        .collect();
    Some(GeneratedSymbol {
        pins,
        width: MOSFET_WIDTH,
        height: MOSFET_HEIGHT,
        body: GeneratedBody::Mosfet(channel),
        body_extent: (
            Point::new(-half_width, -half_height),
            Point::new(half_width, half_height),
        ),
        labels: vec![PinLabel::Hidden; ports.len()],
        marks: vec![PinMark::Plain; ports.len()],
        title: None,
    })
}

/// Half-width of the body drawn inside a block of the given full width.
pub fn body_half_width(width: i32) -> i32 {
    (width / 2 - GENERATED_STUB).max(GENERATED_STUB)
}

/// Half-height of the body drawn inside a block of the given full height.
pub fn body_half_height(height: i32) -> i32 {
    (height / 2).max(GENERATED_STUB * 2)
}

/// Unit step from a terminal toward the body interior.
///
/// Renderers transform this through the instance orientation to decide how
/// a pin name is aligned, so a rotated block still reads outward-in.
pub fn inward_step(side: SymbolPinSide) -> Point {
    match side {
        SymbolPinSide::Left => Point::new(1, 0),
        SymbolPinSide::Right => Point::new(-1, 0),
        SymbolPinSide::Top => Point::new(0, 1),
        SymbolPinSide::Bottom => Point::new(0, -1),
    }
}

/// Inner end of a generated pin's lead: the point on the generated body box
/// that the pin's own edge puts it against.
///
/// The generator knows its own body box, so the lead it draws lands on the
/// outline. A symbol document stores each pin's lead length instead, and
/// its renderers read that; this is for a generated block drawn without one.
/// Without a body to reach, the lead falls back to one stub length.
pub fn lead_inner(terminal: Point, side: SymbolPinSide, body: Option<(Point, Point)>) -> Point {
    let step = inward_step(side);
    let Some((min, max)) = body else {
        return Point::new(
            terminal.x + step.x * GENERATED_STUB,
            terminal.y + step.y * GENERATED_STUB,
        );
    };
    match side {
        SymbolPinSide::Left => Point::new(min.x.max(terminal.x), terminal.y),
        SymbolPinSide::Right => Point::new(max.x.min(terminal.x), terminal.y),
        SymbolPinSide::Top => Point::new(terminal.x, min.y.max(terminal.y)),
        SymbolPinSide::Bottom => Point::new(terminal.x, max.y.min(terminal.y)),
    }
}

/// Where a generated pin's name is drawn: just inside the generated body
/// box, on the pin's own lead axis. The renderer aligns the text away from
/// this point, so the name reads into the body and never crosses the outline
/// it belongs to.
pub fn pin_label_anchor(
    terminal: Point,
    side: SymbolPinSide,
    body: Option<(Point, Point)>,
) -> Point {
    let inner = lead_inner(terminal, side, body);
    let step = inward_step(side);
    Point::new(
        inner.x + step.x * GENERATED_LABEL_GUTTER,
        inner.y + step.y * GENERATED_LABEL_GUTTER,
    )
}

/// The row centred in a bank of `n` evenly spaced side pins.
fn side_axis(n: usize, slot: usize, pitch: i32) -> i32 {
    slot as i32 * pitch - (n as i32 - 1) * (pitch / 2)
}

/// X coordinate of the `k`-th pin sharing the top or bottom edge: 0, then
/// fanning out by `RAIL_PITCH` alternating right/left of centre.
fn rail_x(k: usize) -> i32 {
    rail_slot(k) * RAIL_PITCH
}

/// Which pitch from the centre of its edge the `k`-th pin sharing the top
/// or bottom edge takes: 0, 1, -1, 2, -2, and so on.
fn rail_slot(k: usize) -> i32 {
    let step = k.div_ceil(2) as i32;
    if k % 2 == 1 { step } else { -step }
}

/// The pitch pins at `slots` along one edge stand apart, each slot paired
/// with the interface index whose name `span` measures: neighbours are at
/// least their two half names and a column gap apart, never closer than
/// [`RAIL_PITCH`], and the pitch is a whole number of grid steps.
fn rail_pitch(slots: &[(i32, usize)], span: impl Fn(usize) -> i32) -> i32 {
    let mut ordered = slots.to_vec();
    ordered.sort_unstable();
    let needed = ordered
        .windows(2)
        .map(|pair| {
            let apart = (pair[1].0 - pair[0].0).max(1);
            let reach = ceil_div(span(pair[0].1) + span(pair[1].1), 2) + PRINTED_NAMES.column_gap;
            ceil_div(reach, apart)
        })
        .max()
        .unwrap_or(0);
    (ceil_div(needed, GENERATED_STUB) * GENERATED_STUB).max(RAIL_PITCH)
}

/// `value / by` rounded up, for a `value` of zero or more and a positive `by`.
const fn ceil_div(value: i32, by: i32) -> i32 {
    (value + by - 1) / by
}

/// The pin name as it is printed: the name itself, or an elided form that
/// fits the width the block reserved for it.
pub fn fit_pin_name(name: &str) -> String {
    if name.chars().count() <= GENERATED_PIN_LABEL_MAX_CHARS {
        return name.to_owned();
    }
    let mut fitted: String = name
        .chars()
        .take(GENERATED_PIN_LABEL_MAX_CHARS - 1)
        .collect();
    fitted.push('…');
    fitted
}

/// Width of a printed pin name in symbol units, rounded up.
fn name_span(name: &str, metrics: NameMetrics) -> i32 {
    let chars = name.chars().count().min(GENERATED_PIN_LABEL_MAX_CHARS) as f32;
    (chars * metrics.advance).ceil() as i32
}

/// Round `width` up so half of it — where the terminals land — stays on the
/// routing grid.
fn onto_grid(width: i32) -> i32 {
    let step = 2 * GENERATED_STUB;
    width.saturating_add(step - 1) / step * step
}

/// The block catalog artwork is drawn against: pins by declared direction
/// alone, inputs left, outputs and bidirectional pins right, supply rails
/// alternating top and bottom on the body edge, the width fitted to 5-unit
/// names. Catalog artwork matches its terminals here, so this geometry is
/// frozen.
pub fn generate_artwork_block(ports: &[PortSpec]) -> GeneratedSymbol {
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut rails = Vec::new();
    for (index, port) in ports.iter().enumerate() {
        match port.direction {
            PortDirection::In => left.push(index),
            PortDirection::Out | PortDirection::InOut => right.push(index),
            PortDirection::Supply => rails.push(index),
        }
    }
    let rows = left.len().max(right.len()).max(1);
    let height = (rows as i32 * PIN_PITCH).max(40);
    let rail_reach = (0..rails.len())
        .map(|slot| rail_x(slot / 2).abs())
        .max()
        .unwrap_or(0);
    let span = |slots: &[usize]| {
        slots
            .iter()
            .map(|&index| name_span(&ports[index].name, ARTWORK_NAMES))
            .max()
            .unwrap_or(0)
    };
    let (left_span, right_span) = (span(&left), span(&right));
    let gap = if left_span > 0 && right_span > 0 {
        ARTWORK_NAMES.column_gap
    } else {
        0
    };
    let names = 2 * ARTWORK_NAMES.gutter + left_span + right_span + gap;
    let width = onto_grid(
        names
            .max(2 * (rail_reach + RAIL_PITCH / 2))
            .saturating_add(2 * GENERATED_STUB)
            .max(GENERATED_WIDTH),
    );
    let (hw, hh) = (width / 2, body_half_height(height));
    let mut placement = vec![(SymbolPinSide::Left, Point::origin()); ports.len()];
    for (slot, &index) in left.iter().enumerate() {
        placement[index] = (
            SymbolPinSide::Left,
            Point::new(-hw, side_axis(left.len(), slot, PIN_PITCH)),
        );
    }
    for (slot, &index) in right.iter().enumerate() {
        placement[index] = (
            SymbolPinSide::Right,
            Point::new(hw, side_axis(right.len(), slot, PIN_PITCH)),
        );
    }
    for (slot, &index) in rails.iter().enumerate() {
        let (side, edge) = if slot % 2 == 0 {
            (SymbolPinSide::Top, -hh)
        } else {
            (SymbolPinSide::Bottom, hh)
        };
        placement[index] = (side, Point::new(rail_x(slot / 2), edge));
    }
    let pins = ports
        .iter()
        .zip(placement)
        .map(|(port, (side, offset))| GeneratedPin {
            name: port.name.clone(),
            direction: port.direction,
            side,
            offset,
        })
        .collect();
    GeneratedSymbol::fixed_block(pins, width, height)
}

/// Generate the symbol for an interface by the generation rules: each
/// port's role read from its name and declared direction.
///
/// Empty interfaces produce an empty pin list with the minimum body —
/// callers treat that as "nothing to place yet".
#[cfg(test)]
pub fn generate_symbol(ports: &[PortSpec]) -> GeneratedSymbol {
    generate_symbol_with_roles(ports, &[])
}

/// Generate the symbol for an interface whose pin roles are known, parallel
/// to `ports`. Roles that do not cover the interface are read from the
/// ports' names and directions instead.
pub fn generate_symbol_with_roles(ports: &[PortSpec], roles: &[PinRole]) -> GeneratedSymbol {
    let pins = if roles.len() == ports.len() {
        ports
            .iter()
            .zip(roles)
            .map(|(port, &role)| InterfacePin {
                mark: interface_pin(&port.name, port.direction, false).mark,
                role,
            })
            .collect::<Vec<_>>()
    } else {
        ports
            .iter()
            .map(|port| interface_pin(&port.name, port.direction, false))
            .collect()
    };
    generate_interface_symbol(ports, &pins)
}

/// Generate the symbol for cell `cell_name`'s interface whose pin roles are
/// known: a transistor's drain, gate, source and bulk draw the MOSFET of the
/// channel the cell's name states, and any other set is drawn as
/// [`generate_symbol_with_roles`] draws it.
pub fn generate_cell_symbol(
    ports: &[PortSpec],
    roles: &[PinRole],
    cell_name: &str,
) -> GeneratedSymbol {
    generate_transistor(
        ports,
        roles,
        crate::pin_roles::transistor_channel(cell_name),
    )
    .unwrap_or_else(|| generate_symbol_with_roles(ports, roles))
}

/// Generate the symbol for an interface whose pins are described, parallel
/// to `ports`. An amplifier pin set draws the triangle; any other draws a
/// block with each pin on the edge its role takes.
pub fn generate_interface_symbol(ports: &[PortSpec], pins: &[InterfacePin]) -> GeneratedSymbol {
    generate_interface_block(ports, pins, None, BlockSpacing::default())
}

/// [`generate_interface_symbol`] for a block that letters `title` at its
/// centre, as a converter's "ADC": the body is wide enough for the title
/// between the two columns of names.
pub fn generate_titled_interface_symbol(
    ports: &[PortSpec],
    pins: &[InterfacePin],
    title: &str,
) -> GeneratedSymbol {
    generate_interface_block(ports, pins, Some(title), BlockSpacing::default())
}

pub(crate) fn generate_interface_block(
    ports: &[PortSpec],
    pins: &[InterfacePin],
    title: Option<&str>,
    spacing: BlockSpacing,
) -> GeneratedSymbol {
    let BlockSpacing { pitch, padding } = spacing.normalized();
    let described = pins.len() == ports.len();
    let pin = |index: usize| {
        if described {
            pins[index]
        } else {
            interface_pin(&ports[index].name, ports[index].direction, false)
        }
    };
    let roles = (0..ports.len())
        .map(|index| pin(index).role)
        .collect::<Vec<_>>();
    if let Some(amplifier) = amplifier_pins(&roles) {
        return generate_amplifier(ports, &amplifier);
    }

    // Bucket by edge, in interface order within each edge; on the right,
    // outputs come before bidirectional pins, and on the bottom, rails
    // before thermal nodes.
    let mut edges: [Vec<usize>; 4] = Default::default();
    for index in 0..ports.len() {
        edges[side_slot(pin(index).inferred_side())].push(index);
    }
    edges[side_slot(SymbolPinSide::Right)]
        .sort_by_key(|&index| (pin(index).role == PinRole::Bidirectional, index));
    edges[side_slot(SymbolPinSide::Bottom)]
        .sort_by_key(|&index| (pin(index).mark == PinMark::Thermal, index));
    let [left, right, top, bottom] = &edges;

    // Top and bottom pins fan out from the centre of their edge, far enough
    // apart that the names they letter across it never meet; thermal nodes
    // continue right of the last rail.
    let mut x_of = vec![0; ports.len()];
    for edge in [top, bottom] {
        let mut slots = Vec::with_capacity(edge.len());
        let mut fanned = 0;
        let mut rightmost: Option<i32> = None;
        for &index in edge {
            let slot = if pin(index).mark == PinMark::Thermal && edge == bottom {
                rightmost.map_or(1, |slot| slot + 1)
            } else {
                let slot = rail_slot(fanned);
                fanned += 1;
                slot
            };
            rightmost = Some(rightmost.map_or(slot, |most| most.max(slot)));
            slots.push((slot, index));
        }
        let pitch =
            rail_pitch(&slots, |index| name_span(&ports[index].name, PRINTED_NAMES)).max(pitch);
        for (slot, index) in slots {
            x_of[index] = slot * pitch;
        }
    }

    let rows = left.len().max(right.len()).max(2) as i32;
    let half_side = rows * pitch / 2 + padding;
    let top_edge = -half_side - if top.is_empty() { 0 } else { GENERATED_STUB };
    let bottom_edge = half_side + if bottom.is_empty() { 0 } else { GENERATED_STUB };
    let column = |slots: &[usize]| {
        slots
            .iter()
            .map(|&index| {
                let mark = if pin(index).mark == PinMark::Clock {
                    CLOCK_WEDGE_DEPTH
                } else {
                    0
                };
                name_span(&ports[index].name, PRINTED_NAMES) + mark
            })
            .max()
            .unwrap_or(0)
    };
    let (left_span, right_span) = (column(left), column(right));
    let gap = if left_span > 0 && right_span > 0 {
        PRINTED_NAMES.column_gap
    } else {
        0
    };
    // A title letters the middle of the body, a column gap clear of the
    // names on either side.
    let middle = title.map_or(gap, |title| {
        let advance = rspice_design_model::symbol_geometry::SymbolTextSize::Normal.height() as f32
            * PRINTED_NAMES.advance
            / GENERATED_PIN_LABEL_SIZE;
        (title.chars().count() as f32 * advance).ceil() as i32 + 2 * PRINTED_NAMES.column_gap
    });
    let names = 2 * PRINTED_NAMES.gutter + left_span + right_span + middle;
    // A rail's name is centred on its lead, so the body reaches past the
    // outermost one by half its name and a gutter.
    let rail_reach = top
        .iter()
        .chain(bottom)
        .map(|&index| {
            let half_name =
                ceil_div(name_span(&ports[index].name, PRINTED_NAMES), 2) + GENERATED_LABEL_GUTTER;
            x_of[index].abs() + half_name.max(GENERATED_STUB)
        })
        .max()
        .unwrap_or(0);
    let body_width = onto_grid(names.max(2 * rail_reach).max(MIN_BODY_WIDTH)) + 2 * padding;
    let half_body = body_width / 2;
    let terminal_x = half_body + GENERATED_STUB;

    let mut placement = vec![(SymbolPinSide::Left, Point::origin()); ports.len()];
    for (slot, &index) in left.iter().enumerate() {
        let axis = side_axis(left.len(), slot, pitch);
        placement[index] = (SymbolPinSide::Left, Point::new(-terminal_x, axis));
    }
    for (slot, &index) in right.iter().enumerate() {
        let axis = side_axis(right.len(), slot, pitch);
        placement[index] = (SymbolPinSide::Right, Point::new(terminal_x, axis));
    }
    for &index in top {
        placement[index] = (
            SymbolPinSide::Top,
            Point::new(x_of[index], top_edge - GENERATED_STUB),
        );
    }
    for &index in bottom {
        placement[index] = (
            SymbolPinSide::Bottom,
            Point::new(x_of[index], bottom_edge + GENERATED_STUB),
        );
    }
    let reach = placement
        .iter()
        .map(|(_, offset)| offset.y.abs())
        .chain([top_edge.abs(), bottom_edge.abs()])
        .max()
        .unwrap_or(half_side);
    let marks = (0..ports.len())
        .map(|index| match (pin(index).mark, placement[index].0) {
            // A wedge marks a clock where it enters the body from the side.
            (PinMark::Clock, SymbolPinSide::Left | SymbolPinSide::Right) => PinMark::Clock,
            (PinMark::Thermal, _) => PinMark::Thermal,
            (PinMark::CurrentOut, _) => PinMark::CurrentOut,
            _ => PinMark::Plain,
        })
        .collect::<Vec<_>>();
    let labels = marks
        .iter()
        .map(|mark| match mark {
            PinMark::Clock => {
                PinLabel::InsideFrom(GENERATED_STUB + CLOCK_WEDGE_DEPTH + GENERATED_LABEL_GUTTER)
            }
            PinMark::Plain | PinMark::Thermal | PinMark::CurrentOut => PinLabel::Inside,
        })
        .collect();
    GeneratedSymbol {
        pins: ports
            .iter()
            .zip(placement)
            .enumerate()
            .map(|(index, (port, (side, offset)))| GeneratedPin {
                name: port.name.clone(),
                direction: pin_direction(port.direction, pin(index).role),
                side,
                offset,
            })
            .collect(),
        width: 2 * terminal_x,
        height: 2 * reach,
        body: GeneratedBody::Block,
        body_extent: (
            Point::new(-half_body, top_edge),
            Point::new(half_body, bottom_edge),
        ),
        labels,
        marks,
        title: title.map(|title| GeneratedTitle {
            text: title.to_owned(),
            at: Point::new(0, (top_edge + bottom_edge) / 2),
        }),
    }
}

/// The direction a generated pin states: the declared one, except that a
/// bidirectional port playing a supply's role is drawn as the rail it is.
const fn pin_direction(declared: PortDirection, role: PinRole) -> PortDirection {
    match (declared, role) {
        (
            PortDirection::InOut,
            PinRole::PositiveSupply | PinRole::NegativeSupply | PinRole::Ground,
        ) => PortDirection::Supply,
        _ => declared,
    }
}

const fn side_slot(side: SymbolPinSide) -> usize {
    match side {
        SymbolPinSide::Left => 0,
        SymbolPinSide::Right => 1,
        SymbolPinSide::Top => 2,
        SymbolPinSide::Bottom => 3,
    }
}

#[cfg(test)]
mod tests;
