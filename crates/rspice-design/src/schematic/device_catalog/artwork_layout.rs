//! Where a catalog code model's terminals sit on the artwork it draws.
//!
//! Most code models draw a lead for every terminal in their artwork, drawn
//! at its own size centred on the symbol origin, and each terminal sits on
//! the end of the lead the artwork draws for it, mapped here by name, never
//! by order. The few terminals such artwork leaves out (a flip-flop's
//! asynchronous set and reset, an adder's supply pins) take a lead of their
//! own straight to the body, lettered with the terminal's name.
//!
//! A code model with a vector port, whose terminals can outnumber the leads
//! any one drawing has, draws only an icon from its artwork. Its body box,
//! every lead and the pin names are drawn here, at every width: the box
//! grows to hold each terminal on its own edge, one per grid step, each on a
//! lead as long as the artwork's own leads on that edge; the icon keeps its
//! drawn size, centred in the box; and the box widens until the names
//! lettered inside it, every terminal of a port with more than one, clear
//! the icon. At one element per port the box and leads are the ones the
//! artwork drew.
//!
//! Nothing is stretched, and no lead stands for more than one terminal.

use rspice_design_model::Point;
use rspice_design_model::symbol_pin::SymbolPinSide::{self, Bottom, Left, Right, Top};

use crate::schematic::component::LibraryCellInstance;
use crate::schematic::generated_veriloga_catalog::GlyphName;
use crate::schematic::port::PortSpec;
use crate::symbol_generation::{
    GENERATED_LABEL_GUTTER, GENERATED_PIN_LABEL_SIZE, GeneratedPin, GeneratedSymbol,
};

/// The routing grid every terminal sits on.
const GRID: i32 = 10;

// ---------------------------------------------------------------------------
// Artwork that draws its own leads
// ---------------------------------------------------------------------------

/// The terminals of one side of a port, in element order.
#[derive(Debug, Clone, Copy)]
struct Column {
    side: SymbolPinSide,
    at: &'static [(i32, i32)],
    /// Whether the artwork draws the leads; otherwise each runs straight to
    /// the body, lettered.
    drawn: bool,
}

/// Terminals on the artwork's own leads.
const fn lead(side: SymbolPinSide, at: &'static [(i32, i32)]) -> Column {
    Column {
        side,
        at,
        drawn: true,
    }
}

/// Terminals the artwork does not draw, each on a lead run to the body.
const fn body(side: SymbolPinSide, at: &'static [(i32, i32)]) -> Column {
    Column {
        side,
        at,
        drawn: false,
    }
}

/// One port: its terminals, or for a differential port its `+` and `-`
/// terminals, element by element.
#[derive(Debug, Clone, Copy)]
struct PortLayout {
    name: &'static str,
    plus: Column,
    minus: Option<Column>,
}

const fn port(name: &'static str, terminals: Column) -> PortLayout {
    PortLayout {
        name,
        plus: terminals,
        minus: None,
    }
}

const fn pair(name: &'static str, plus: Column, minus: Column) -> PortLayout {
    PortLayout {
        name,
        plus,
        minus: Some(minus),
    }
}

/// Artwork that draws its own leads, in its own coordinates (origin at its
/// box's top left).
#[derive(Debug)]
struct Drawn {
    stable_id: &'static str,
    /// The size the artwork is drawn at.
    size: (i32, i32),
    /// The body the leads it leaves out run to: left, top, right, bottom.
    body: (i32, i32, i32, i32),
    ports: &'static [PortLayout],
}

const fn drawn(
    stable_id: &'static str,
    size: (i32, i32),
    body: (i32, i32, i32, i32),
    ports: &'static [PortLayout],
) -> Drawn {
    Drawn {
        stable_id,
        size,
        body,
        ports,
    }
}

/// Flip-flop and latch boxes: the asynchronous set on top, reset below.
const FLIP_FLOP_BODY: (i32, i32, i32, i32) = (10, 4, 30, 36);
const SET: PortLayout = port("set", body(Top, &[(20, 0)]));
const RESET: PortLayout = port("reset", body(Bottom, &[(20, 40)]));
const Q: PortLayout = port("out", lead(Right, &[(40, 10)]));
const Q_BAR: PortLayout = port("Nout", lead(Right, &[(40, 30)]));

const DRAWN: &[Drawn] = &[
    drawn(
        "rspice.xspice.climit",
        (40, 40),
        (8, 8, 32, 32),
        &[
            port("in", lead(Left, &[(0, 20)])),
            port("cntl_upper", lead(Top, &[(20, 0)])),
            port("cntl_lower", lead(Bottom, &[(20, 40)])),
            port("out", lead(Right, &[(40, 20)])),
        ],
    ),
    drawn(
        "rspice.xspice.core",
        (40, 20),
        (8, 2, 32, 18),
        &[pair("mc", lead(Left, &[(0, 10)]), lead(Right, &[(40, 10)]))],
    ),
    drawn(
        "rspice.xspice.cpmlin",
        (60, 40),
        (17, 8, 43, 32),
        &[
            pair("p1", lead(Left, &[(0, 10)]), lead(Bottom, &[(10, 40)])),
            pair("p2", lead(Right, &[(60, 10)]), lead(Bottom, &[(50, 40)])),
            pair("p3", lead(Right, &[(60, 30)]), lead(Bottom, &[(40, 40)])),
            pair("p4", lead(Left, &[(0, 30)]), lead(Bottom, &[(20, 40)])),
            // Each sense input reads its line's own port.
            pair("p1s", lead(Left, &[(0, 10)]), lead(Bottom, &[(10, 40)])),
            pair("p2s", lead(Right, &[(60, 10)]), lead(Bottom, &[(50, 40)])),
            pair("p3s", lead(Right, &[(60, 30)]), lead(Bottom, &[(40, 40)])),
            pair("p4s", lead(Left, &[(0, 30)]), lead(Bottom, &[(20, 40)])),
        ],
    ),
    drawn(
        "rspice.xspice.d_dlatch",
        (40, 40),
        FLIP_FLOP_BODY,
        &[
            port("data", lead(Left, &[(0, 10)])),
            port("enable", lead(Left, &[(0, 30)])),
            SET,
            RESET,
            Q,
            Q_BAR,
        ],
    ),
    drawn(
        "rspice.xspice.d_pulldown",
        (20, 40),
        (4, 9, 16, 40),
        &[port("out", lead(Top, &[(10, 0)]))],
    ),
    drawn(
        "rspice.xspice.d_pullup",
        (20, 40),
        (5, 0, 15, 31),
        &[port("out", lead(Bottom, &[(10, 40)]))],
    ),
    drawn(
        "rspice.xspice.d_srff",
        (40, 40),
        FLIP_FLOP_BODY,
        &[
            port("s", lead(Left, &[(0, 10)])),
            port("r", lead(Left, &[(0, 30)])),
            port("clk", lead(Left, &[(0, 20)])),
            SET,
            RESET,
            Q,
            Q_BAR,
        ],
    ),
    drawn(
        "rspice.xspice.d_tff",
        (40, 40),
        FLIP_FLOP_BODY,
        &[
            port("t", lead(Left, &[(0, 10)])),
            port("clk", lead(Left, &[(0, 30)])),
            SET,
            RESET,
            Q,
            Q_BAR,
        ],
    ),
    drawn(
        "rspice.xspice.delay",
        (40, 20),
        (8, 2, 32, 16),
        &[
            port("in", lead(Left, &[(0, 10)])),
            port("out", lead(Right, &[(40, 10)])),
            port("cntrl", lead(Bottom, &[(20, 20)])),
        ],
    ),
    drawn(
        "rspice.xspice.ilimit",
        (40, 40),
        (8, 8, 32, 32),
        &[
            port("in", lead(Left, &[(0, 20)])),
            port("pos_pwr", lead(Top, &[(20, 0)])),
            port("neg_pwr", lead(Bottom, &[(20, 40)])),
            port("out", lead(Right, &[(40, 20)])),
        ],
    ),
    drawn(
        "rspice.xspice.lcouple",
        (40, 40),
        (12, 10, 30, 30),
        &[
            pair("l", lead(Left, &[(0, 10)]), lead(Left, &[(0, 30)])),
            pair(
                "mmf_out",
                lead(Right, &[(40, 10)]),
                lead(Right, &[(40, 30)]),
            ),
        ],
    ),
    drawn(
        "rspice.xspice.mlin",
        (60, 40),
        (17, 8, 43, 30),
        &[
            pair("port1", lead(Left, &[(0, 10)]), lead(Left, &[(0, 30)])),
            pair("port2", lead(Right, &[(60, 10)]), lead(Right, &[(60, 30)])),
            // Each sense input reads its line's own port.
            pair("V1sens", lead(Left, &[(0, 10)]), lead(Left, &[(0, 30)])),
            pair("V2sens", lead(Right, &[(60, 10)]), lead(Right, &[(60, 30)])),
        ],
    ),
    drawn(
        "rspice.xspice.msopen",
        (40, 20),
        (8, 8, 26, 12),
        &[pair(
            "p1",
            lead(Left, &[(0, 10)]),
            lead(Bottom, &[(20, 20)]),
        )],
    ),
    drawn(
        "rspice.xspice.nco",
        (40, 80),
        (8, 4, 32, 76),
        &[
            port(
                "in",
                lead(
                    Left,
                    &[
                        (0, 10),
                        (0, 20),
                        (0, 30),
                        (0, 40),
                        (0, 50),
                        (0, 60),
                        (0, 70),
                    ],
                ),
            ),
            port("out", lead(Right, &[(40, 40)])),
        ],
    ),
    drawn(
        "rspice.xspice.oneshot",
        (40, 40),
        (8, 8, 32, 32),
        &[
            port("clk", lead(Left, &[(0, 20)])),
            port("cntl_in", lead(Bottom, &[(20, 40)])),
            port("clear", lead(Top, &[(20, 0)])),
            port("out", lead(Right, &[(40, 20)])),
        ],
    ),
    drawn(
        "rspice.xspice.potentiometer",
        (40, 20),
        (6, 4, 34, 16),
        &[
            port("r0", lead(Left, &[(0, 10)])),
            port("wiper", lead(Top, &[(20, 0)])),
            port("r1", lead(Right, &[(40, 10)])),
        ],
    ),
    drawn(
        "rspice.xspice.sidiode",
        (40, 20),
        (12, 4, 28, 16),
        &[pair("ds", lead(Left, &[(0, 10)]), lead(Right, &[(40, 10)]))],
    ),
    drawn(
        "rspice.xspice.table3d",
        (40, 40),
        (8, 4, 32, 36),
        &[
            port("inx", lead(Left, &[(0, 10)])),
            port("iny", lead(Left, &[(0, 20)])),
            port("inz", lead(Left, &[(0, 30)])),
            port("out", lead(Right, &[(40, 20)])),
        ],
    ),
    drawn(
        "rspice.xspice.xyce_d_add",
        (40, 40),
        (10, 4, 30, 36),
        &[
            port("dpwr", body(Top, &[(20, 0)])),
            port("dgnd", body(Bottom, &[(20, 40)])),
            port("in", lead(Left, &[(0, 10), (0, 20), (0, 30)])),
            port("sum", lead(Right, &[(40, 10)])),
            port("carry", lead(Right, &[(40, 30)])),
        ],
    ),
];

/// How far a lettered name stands off its terminal along the lead, and off
/// the lead's axis: a device glyph's spacing.
const NAME_GAP: i32 = 3;
const NAME_LIFT: i32 = 1;

/// The placement of artwork that draws its own leads; `None` when the
/// binding's interface is not the one the artwork draws.
fn place(layout: &Drawn, binding: &LibraryCellInstance) -> Option<CatalogArtwork> {
    let contract = binding.builtin_xspice.as_ref()?;
    let (width, height) = layout.size;
    let centred = |(x, y): (i32, i32)| Point::new(x - width / 2, y - height / 2);
    let mut terminals = vec![None; binding.terminal_order.len()];
    for port in &contract.ports {
        let spec = layout
            .ports
            .iter()
            .find(|spec| spec.name.eq_ignore_ascii_case(&port.name))?;
        let columns = [Some(spec.plus), spec.minus];
        if port.terminals.len() != port.vector_width * columns.iter().flatten().count()
            || columns
                .iter()
                .flatten()
                .any(|column| column.at.len() != port.vector_width)
        {
            return None;
        }
        for (index, &terminal) in port.terminals.iter().enumerate() {
            let (column, element) = match spec.minus {
                Some(minus) if index % 2 == 1 => (minus, index / 2),
                Some(_) => (spec.plus, index / 2),
                None => (spec.plus, index),
            };
            *terminals.get_mut(terminal)? = Some(Placed {
                at: centred(*column.at.get(element)?),
                side: column.side,
                drawn: column.drawn,
            });
        }
    }
    let terminals = terminals.into_iter().collect::<Option<Vec<_>>>()?;
    let (left, top, right, bottom) = layout.body;
    let (low, high) = (centred((left, top)), centred((right, bottom)));
    let mut segments = Vec::new();
    let mut names = Vec::new();
    for (terminal, placed) in terminals.iter().enumerate() {
        if placed.drawn {
            continue;
        }
        let at = placed.at;
        let (end, step, reach) = match placed.side {
            Left => (
                Point::new(low.x, at.y),
                (-NAME_GAP, -NAME_LIFT),
                Point::new(-1, -1),
            ),
            Right => (
                Point::new(high.x, at.y),
                (NAME_GAP, -NAME_LIFT),
                Point::new(1, -1),
            ),
            Top => (
                Point::new(at.x, low.y),
                (NAME_GAP, -NAME_GAP),
                Point::new(1, -1),
            ),
            Bottom => (
                Point::new(at.x, high.y),
                (NAME_GAP, NAME_GAP),
                Point::new(1, 1),
            ),
        };
        segments.push((at, end));
        names.push(GlyphName {
            text: binding.terminal_order.get(terminal)?.clone(),
            at: Point::new(at.x + step.0, at.y + step.1),
            reach,
        });
    }
    Some(CatalogArtwork {
        size: layout.size,
        icon: None,
        icon_at: (0.0, 0.0),
        body: (low, high),
        terminals,
        segments,
        strokes: Vec::new(),
        names,
        leads: None,
    })
}

// ---------------------------------------------------------------------------
// A box that grows with its vector ports
// ---------------------------------------------------------------------------

/// What a grown box draws on a terminal's lead besides the lead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Plain,
    /// A bus slash across the lead while the box letters nothing, as the
    /// artwork drew it.
    Bus,
    /// A dynamic-input wedge inside the box, as the artwork drew it; the
    /// wedge names the terminal, so it is never lettered.
    Clock,
}

/// One place along an edge of a grown box.
#[derive(Debug, Clone, Copy)]
enum Slot {
    /// Every terminal of a port, element by element, a differential
    /// element's `+` before its `-`.
    Port(&'static str, Mark),
    /// One grid step kept empty between two ports.
    Gap,
}

const fn pin(name: &'static str) -> Slot {
    Slot::Port(name, Mark::Plain)
}

const fn bus(name: &'static str) -> Slot {
    Slot::Port(name, Mark::Bus)
}

const fn clock(name: &'static str) -> Slot {
    Slot::Port(name, Mark::Clock)
}

const GAP: Slot = Slot::Gap;

/// One edge of a grown box: its terminals in order, left to right or top to
/// bottom, each on a lead `lead` long.
#[derive(Debug, Clone, Copy)]
struct Edge {
    lead: i32,
    slots: &'static [Slot],
}

const fn edge(lead: i32, slots: &'static [Slot]) -> Edge {
    Edge { lead, slots }
}

const BARE: Edge = edge(0, &[]);

/// The outline of a grown box.
#[derive(Debug, Clone, Copy)]
enum Outline {
    Rectangle,
    /// A document: a rectangle whose top right corner is folded over,
    /// `fold` wide and high.
    Document {
        fold: (f32, f32),
    },
}

/// A code model drawn as its icon in a box that grows with its ports, in
/// symbol coordinates: the box is centred on its terminals, the origin on
/// the grid line nearest that centre.
#[derive(Debug)]
struct Grown {
    stable_id: &'static str,
    /// The icon-only artwork, drawn at `size` with its ink centred in the
    /// box.
    icon: &'static str,
    size: (i32, i32),
    /// The icon's ink about the centre it is drawn on: left, top, right,
    /// bottom. The ink is centred in the box.
    ink: (f32, f32, f32, f32),
    /// Half the box's width and height at one element per port.
    half: (i32, i32),
    /// How far the box reaches past the outermost terminal along an edge, as
    /// at one element per port.
    margin: i32,
    outline: Outline,
    /// The left, right, top and bottom edges.
    edges: [Edge; 4],
    /// Port widths at which the device draws its whole artwork instead,
    /// leads and all: the widths that artwork was drawn for. Empty when the
    /// box is drawn at every width.
    drawn_whole: &'static [(&'static str, usize)],
}

const SIDES: [SymbolPinSide; 4] = [Left, Right, Top, Bottom];

const GROWN: &[Grown] = &[
    Grown {
        stable_id: "rspice.xspice.bidi_bridge",
        icon: "xspice_bidi_bridge.svg",
        size: (40, 20),
        ink: (-9.5, -3.0, 9.5, 3.0),
        half: (12, 8),
        margin: 8,
        outline: Outline::Rectangle,
        edges: [
            edge(8, &[bus("a")]),
            edge(8, &[bus("d")]),
            edge(2, &[pin("dir")]),
            BARE,
        ],
        drawn_whole: &[],
    },
    Grown {
        stable_id: "rspice.xspice.d_lut",
        icon: "xspice_lut.svg",
        size: (40, 20),
        ink: (-6.0, -6.0, 6.0, 6.0),
        half: (12, 8),
        margin: 8,
        outline: Outline::Rectangle,
        edges: [edge(8, &[pin("in")]), edge(8, &[bus("out")]), BARE, BARE],
        drawn_whole: &[],
    },
    Grown {
        stable_id: "rspice.xspice.d_ram",
        icon: "xspice_ram.svg",
        size: (40, 40),
        ink: (-7.0, -7.0, 7.0, 7.0),
        half: (10, 16),
        margin: 6,
        outline: Outline::Rectangle,
        edges: [
            edge(10, &[bus("address"), GAP, bus("data_in")]),
            edge(10, &[bus("data_out")]),
            edge(4, &[bus("select")]),
            edge(4, &[pin("write_en")]),
        ],
        drawn_whole: &[],
    },
    Grown {
        stable_id: "rspice.xspice.d_state",
        icon: "xspice_state_machine.svg",
        size: (40, 40),
        ink: (-7.0, -3.85, 7.0, 3.85),
        half: (10, 16),
        margin: 6,
        outline: Outline::Rectangle,
        edges: [
            edge(10, &[pin("in"), clock("clk")]),
            edge(10, &[pin("out")]),
            BARE,
            edge(4, &[pin("reset")]),
        ],
        drawn_whole: &[],
    },
    Grown {
        stable_id: "rspice.xspice.multi_input_pwl",
        icon: "xspice_multi_input_pwl.svg",
        size: (40, 20),
        ink: (-9.0, -5.0, 9.0, 5.0),
        half: (12, 8),
        margin: 8,
        outline: Outline::Rectangle,
        edges: [edge(8, &[pin("in")]), edge(8, &[pin("out")]), BARE, BARE],
        drawn_whole: &[],
    },
    Grown {
        stable_id: "rspice.xspice.seegenerator",
        icon: "xspice_see_generator.svg",
        size: (40, 40),
        ink: (-9.1, -9.7, 9.1, 9.7),
        half: (12, 12),
        margin: 2,
        outline: Outline::Rectangle,
        edges: [
            edge(8, &[pin("ctrl")]),
            edge(8, &[bus("out"), pin("mon")]),
            BARE,
            BARE,
        ],
        drawn_whole: &[],
    },
    // Drawn whole on the frozen artwork block at their catalog widths,
    // scaled to its 60 by 40 box; past those widths the icon keeps that
    // drawn size in a box of its own.
    Grown {
        stable_id: "rspice.xspice.d_xnor",
        icon: "xspice_xnor_icon.svg",
        size: (60, 40),
        ink: (-16.5, -16.0, 20.1, 16.0),
        half: (20, 20),
        margin: 6,
        outline: Outline::Rectangle,
        edges: [edge(10, &[pin("in")]), edge(10, &[pin("out")]), BARE, BARE],
        drawn_whole: &[("in", 2)],
    },
    Grown {
        stable_id: "rspice.xspice.d_source",
        icon: "xspice_digital_source_icon.svg",
        size: (60, 40),
        ink: (-13.5, -4.0, 6.75, 7.0),
        half: (18, 16),
        margin: 16,
        outline: Outline::Document { fold: (7.5, 10.0) },
        edges: [BARE, edge(12, &[pin("out")]), BARE, BARE],
        drawn_whole: &[("out", 1)],
    },
    Grown {
        stable_id: "rspice.xspice.file_source",
        icon: "xspice_file_source_icon.svg",
        size: (60, 40),
        ink: (-13.5, -1.0, 6.0, 11.0),
        half: (18, 16),
        margin: 16,
        outline: Outline::Document { fold: (7.5, 10.0) },
        edges: [BARE, edge(12, &[pin("out")]), BARE, BARE],
        drawn_whole: &[("out", 1)],
    },
];

/// Half the height of a name's letters, and the advance of each, at
/// [`GENERATED_PIN_LABEL_SIZE`] in the monospace face.
const HALF_LETTER: i32 = 4;
const ADVANCE: f32 = GENERATED_PIN_LABEL_SIZE * 0.6;
/// The space between two rows of names one grid step apart, kept between
/// any two names that stand one above the other and between the outermost
/// row and the box.
const ROW_GAP: i32 = GRID - 2 * HALF_LETTER;

/// A bus slash's reach from the middle of its lead in x and y, on a level
/// lead and on an upright one, as the artwork draws it.
const SLASH_LEVEL: (f32, f32) = (1.6, 2.2);
const SLASH_UPRIGHT: (f32, f32) = (2.0, 1.4);
/// A clock wedge's half height and depth into the box.
const WEDGE: (f32, f32) = (3.0, 3.6);

/// A terminal on an edge of a grown box.
#[derive(Debug, Clone, Copy)]
struct OnEdge {
    terminal: usize,
    mark: Mark,
    lettered: bool,
}

/// `value` rounded up to a whole number of `step`s.
const fn up_to(value: i32, step: i32) -> i32 {
    (value + step - 1).div_euclid(step) * step
}

/// The width of `text` lettered at [`GENERATED_PIN_LABEL_SIZE`].
fn letters(text: &str) -> i32 {
    (text.chars().count() as f32 * ADVANCE).ceil() as i32
}

/// The least half-extent from `value` up whose edge puts the end of each of
/// `leads` on the grid; `None` when no one edge can.
fn onto_grid(value: i32, leads: &[i32]) -> Option<i32> {
    let Some(&first) = leads.first() else {
        return Some(value);
    };
    if leads
        .iter()
        .any(|lead| (lead - first).rem_euclid(GRID) != 0)
    {
        return None;
    }
    Some((value + first + GRID - 1).div_euclid(GRID) * GRID - first)
}

/// The way into the box from a terminal on `side`.
const fn inward(side: SymbolPinSide) -> (i32, i32) {
    match side {
        Left => (1, 0),
        Right => (-1, 0),
        Top => (0, 1),
        Bottom => (0, -1),
    }
}

fn xy(point: Point) -> (f32, f32) {
    (point.x as f32, point.y as f32)
}

/// The terminals of one edge of a grown box, each with where it stands
/// along the edge.
type Placing = Vec<(i32, OnEdge)>;

/// Where the terminals of two facing edges stand along them, `pitch` apart,
/// and the centre line both are symmetric about. Edges of one parity centre
/// on one line, halfway between two places for an even count; an even edge
/// facing an odd one leaves its middle place empty, as an amplifier's
/// inputs flank its output. A gap between two ports stays only where its
/// edge stays symmetric.
fn facing_edges(a: &[Option<OnEdge>], b: &[Option<OnEdge>], pitch: i32) -> (i32, Placing, Placing) {
    let variants = |run: &[Option<OnEdge>]| {
        let mut variants = vec![run.to_vec()];
        if run.iter().any(Option::is_none) {
            variants.push(run.iter().flatten().copied().map(Some).collect());
        }
        variants
    };
    let place = |run: &[Option<OnEdge>], at: &[i32]| {
        run.iter()
            .zip(at)
            .filter_map(|(entry, &along)| entry.map(|entry| (along, entry)))
            .collect::<Vec<_>>()
    };
    let mut layouts = Vec::new();
    for a in variants(a) {
        for b in variants(b) {
            let (centre, at_a, at_b) = facing(a.len(), b.len(), pitch);
            layouts.push((centre, place(&a, &at_a), place(&b, &at_b)));
        }
    }
    let symmetric = |edge: &[(i32, OnEdge)], centre: i32| {
        let along = edge.iter().map(|&(along, _)| along).collect::<Vec<_>>();
        along
            .iter()
            .zip(along.iter().rev())
            .all(|(first, last)| first + last == 2 * centre)
    };
    let last = layouts.len() - 1;
    let chosen = layouts
        .iter()
        .position(|(centre, a, b)| symmetric(a, *centre) && symmetric(b, *centre))
        .unwrap_or(last);
    layouts.swap_remove(chosen)
}

/// Where `a` and `b` places `pitch` apart on two facing edges stand along
/// them, and the centre line both are symmetric about.
fn facing(a: usize, b: usize, pitch: i32) -> (i32, Vec<i32>, Vec<i32>) {
    let odd = |count: usize| count % 2 == 1;
    let centred = |count: usize, centre: i32| {
        (0..count as i32)
            .map(|k| centre + pitch * k - pitch / 2 * (count as i32 - 1))
            .collect::<Vec<_>>()
    };
    if a > 0 && b > 0 && odd(a) != odd(b) {
        let flank = |count: usize| {
            if odd(count) {
                return centred(count, 0);
            }
            let half = count as i32 / 2;
            (0..count as i32)
                .map(|k| pitch * if k < half { k - half } else { k - half + 1 })
                .collect()
        };
        return (0, flank(a), flank(b));
    }
    let count = a.max(b);
    let centre = if count > 0 && !odd(count) {
        pitch / 2
    } else {
        0
    };
    (centre, centred(a, centre), centred(b, centre))
}

/// The grown box of a binding; `None` at the widths the device's whole
/// artwork draws, or for an interface the layout cannot place.
fn grow(layout: &Grown, binding: &LibraryCellInstance) -> Option<CatalogArtwork> {
    let contract = binding.builtin_xspice.as_ref()?;
    let whole = !layout.drawn_whole.is_empty()
        && layout.drawn_whole.iter().all(|&(name, width)| {
            contract
                .ports
                .iter()
                .any(|port| port.name.eq_ignore_ascii_case(name) && port.vector_width == width)
        });
    if whole {
        return None;
    }
    let count = binding.terminal_order.len();
    let mut placed = vec![false; count];
    let mut runs: [Vec<Option<OnEdge>>; 4] = Default::default();
    // A box with a port of more than one terminal letters every terminal
    // but a clock, whose wedge names it; any other box letters none.
    let mut lettered = false;
    for (run, edge) in runs.iter_mut().zip(&layout.edges) {
        for slot in edge.slots {
            match *slot {
                Slot::Gap => run.push(None),
                Slot::Port(name, mark) => {
                    let port = contract
                        .ports
                        .iter()
                        .find(|port| port.name.eq_ignore_ascii_case(name))?;
                    lettered |= port.terminals.len() > 1;
                    for &terminal in &port.terminals {
                        let seen = placed.get_mut(terminal)?;
                        if *seen {
                            return None;
                        }
                        *seen = true;
                        run.push(Some(OnEdge {
                            terminal,
                            mark,
                            lettered: false,
                        }));
                    }
                }
            }
        }
        // A gap stands only between two terminals.
        let mut tidy: Vec<Option<OnEdge>> = Vec::with_capacity(run.len());
        for entry in run.drain(..) {
            if entry.is_some() || tidy.last().is_some_and(Option::is_some) {
                tidy.push(entry);
            }
        }
        while tidy.last().is_some_and(Option::is_none) {
            tidy.pop();
        }
        *run = tidy;
    }
    if placed.contains(&false) {
        return None;
    }
    for entry in runs.iter_mut().flatten().flatten() {
        entry.lettered = lettered && entry.mark != Mark::Clock;
    }
    let text = |terminal: usize| {
        binding
            .terminal_order
            .get(terminal)
            .map_or("", String::as_str)
    };
    let gutter = GENERATED_LABEL_GUTTER;
    // Each pair of facing edges stands its terminals symmetric about one
    // centre line: down the sides one grid step apart, along the top and
    // bottom, whose names are lettered level and centred on their
    // terminals, far enough apart for the longest name and a gutter.
    let [left_run, right_run, top_run, bottom_run] = &runs;
    let pitch = top_run
        .iter()
        .chain(bottom_run)
        .flatten()
        .filter(|entry| entry.lettered)
        .map(|entry| up_to(letters(text(entry.terminal)) + gutter, GRID))
        .fold(GRID, i32::max);
    let (cy, left, right) = facing_edges(left_run, right_run, GRID);
    let (cx, top, bottom) = facing_edges(top_run, bottom_run, pitch);
    // How far an edge's terminals, or its lettered ones, reach either way
    // from the centre line.
    let reach = |edge: &[(i32, OnEdge)], centre: i32, lettered: bool| {
        edge.iter()
            .filter(|(_, entry)| entry.lettered || !lettered)
            .map(|(along, _)| (along - centre).abs())
            .max()
    };
    let width = |entry: &OnEdge| letters(text(entry.terminal));
    let span = |edge: &[(i32, OnEdge)]| {
        edge.iter()
            .filter(|(_, entry)| entry.lettered)
            .map(|(_, entry)| width(entry))
            .max()
            .unwrap_or(0)
    };
    let (ink_left, ink_top, ink_right, ink_bottom) = layout.ink;
    let ink_half = (
        ((ink_right - ink_left) / 2.0).ceil() as i32,
        ((ink_bottom - ink_top) / 2.0).ceil() as i32,
    );
    // Where each edge's terminals end up on the grid: its lead, less the
    // centre line on the low side and plus it on the high side.
    let leads = |low: usize, high: usize, edges: [&Vec<(i32, OnEdge)>; 2], centre: i32| {
        let mut leads = Vec::new();
        if !edges[0].is_empty() {
            leads.push(layout.edges[low].lead - centre);
        }
        if !edges[1].is_empty() {
            leads.push(layout.edges[high].lead + centre);
        }
        leads
    };

    // The box is centred on its terminals and its icon, as small as the
    // terminals, with the margin the artwork gives its own, and the names
    // lettered inside it allow. Across it first: the names along the top
    // and bottom inside its sides, those down the sides clear of the icon.
    let (mut half_width, mut half_height) = layout.half;
    for &(along, entry) in top.iter().chain(&bottom) {
        let from_centre = (along - cx).abs();
        half_width = half_width.max(from_centre + layout.margin);
        if entry.lettered {
            half_width = half_width.max(from_centre + up_to(width(&entry), 2) / 2 + gutter);
        }
    }
    for span in [span(&left), span(&right)] {
        if span > 0 {
            half_width = half_width.max(ink_half.0 + 2 * gutter + span);
        }
    }
    let w = onto_grid(half_width, &leads(0, 1, [&left, &right], cx))?;

    // Then down it: the rows of names down the sides, and one row of names
    // under the top and over the bottom, each clear of the icon by a gutter
    // and of any name beside it by the gap between two rows.
    for edge in [&left, &right] {
        if let Some(most) = reach(edge.as_slice(), cy, false) {
            half_height = half_height.max(most + layout.margin);
        }
        if let Some(most) = reach(edge.as_slice(), cy, true) {
            half_height = half_height.max(most + HALF_LETTER + ROW_GAP);
        }
    }
    // Boxes about the box's centre: left, top, right, bottom.
    let mut beside = vec![((-ink_half.0, -ink_half.1, ink_half.0, ink_half.1), gutter)];
    for (edge, inner) in [(&left, -w + gutter), (&right, w - gutter)] {
        for &(along, entry) in edge.iter().filter(|(_, entry)| entry.lettered) {
            let (from, to) = if inner < 0 {
                (inner, inner + width(&entry))
            } else {
                (inner - width(&entry), inner)
            };
            let row = along - cy;
            beside.push(((from, row - HALF_LETTER, to, row + HALF_LETTER), ROW_GAP));
        }
    }
    let row_depth = gutter + 2 * HALF_LETTER;
    let level = |edge: &[(i32, OnEdge)]| {
        edge.iter()
            .filter(|(_, entry)| entry.lettered)
            .map(|&(along, entry)| {
                let half = up_to(width(&entry), 2) / 2;
                (along - cx - half, along - cx + half)
            })
            .collect::<Vec<_>>()
    };
    // Whether two names or boxes stand across one another, within a gutter.
    let across = |(from, to): (i32, i32), (start, end): (i32, i32)| {
        from < end + gutter && start < to + gutter
    };
    let (under_top, over_bottom) = (level(&top), level(&bottom));
    for &name in &under_top {
        for &((x0, y0, x1, _), gap) in &beside {
            if across(name, (x0, x1)) {
                half_height = half_height.max(row_depth + gap - y0);
            }
        }
    }
    for &name in &over_bottom {
        for &((x0, _, x1, y1), gap) in &beside {
            if across(name, (x0, x1)) {
                half_height = half_height.max(row_depth + gap + y1);
            }
        }
        if under_top.iter().any(|&other| across(name, other)) {
            half_height = half_height.max(row_depth + up_to(ROW_GAP, 2) / 2);
        }
    }
    let h = onto_grid(half_height, &leads(2, 3, [&top, &bottom], cy))?;
    let along = [left, right, top, bottom];
    let (low, high) = (Point::new(cx - w, cy - h), Point::new(cx + w, cy + h));

    let mut strokes = match layout.outline {
        Outline::Rectangle => vec![ArtworkStroke::closed(&[
            (low.x, low.y),
            (high.x, low.y),
            (high.x, high.y),
            (low.x, high.y),
        ])],
        Outline::Document { fold: (fx, fy) } => {
            let ((x0, y0), (x1, y1)) = (xy(low), xy(high));
            vec![
                ArtworkStroke {
                    points: vec![(x0, y0), (x1 - fx, y0), (x1, y0 + fy), (x1, y1), (x0, y1)],
                    closed: true,
                },
                ArtworkStroke {
                    points: vec![(x1 - fx, y0), (x1 - fx, y0 + fy), (x1, y0 + fy)],
                    closed: false,
                },
            ]
        }
    };
    let mut terminals = vec![None; count];
    let mut names = Vec::new();
    for ((side, edge), run) in SIDES.into_iter().zip(&layout.edges).zip(&along) {
        for &(along, entry) in run {
            let (inner, at) = match side {
                Left => (
                    Point::new(low.x, along),
                    Point::new(low.x - edge.lead, along),
                ),
                Right => (
                    Point::new(high.x, along),
                    Point::new(high.x + edge.lead, along),
                ),
                Top => (
                    Point::new(along, low.y),
                    Point::new(along, low.y - edge.lead),
                ),
                Bottom => (
                    Point::new(along, high.y),
                    Point::new(along, high.y + edge.lead),
                ),
            };
            terminals[entry.terminal] = Some(Placed {
                at,
                side,
                drawn: false,
            });
            strokes.push(ArtworkStroke {
                points: vec![xy(at), xy(inner)],
                closed: false,
            });
            let (into_x, into_y) = inward(side);
            match entry.mark {
                Mark::Bus if !entry.lettered => {
                    let middle = ((at.x + inner.x) as f32 / 2.0, (at.y + inner.y) as f32 / 2.0);
                    let (dx, dy) = if into_y == 0 {
                        SLASH_LEVEL
                    } else {
                        SLASH_UPRIGHT
                    };
                    strokes.push(ArtworkStroke {
                        points: vec![
                            (middle.0 - dx, middle.1 + dy),
                            (middle.0 + dx, middle.1 - dy),
                        ],
                        closed: false,
                    });
                }
                Mark::Clock => {
                    let (half, depth) = WEDGE;
                    let (x, y) = xy(inner);
                    let (ix, iy) = (into_x as f32, into_y as f32);
                    strokes.push(ArtworkStroke {
                        points: vec![
                            (x - iy * half, y - ix * half),
                            (x + ix * depth, y + iy * depth),
                            (x + iy * half, y + ix * half),
                        ],
                        closed: false,
                    });
                }
                Mark::Bus | Mark::Plain => {}
            }
            if entry.lettered {
                names.push(GlyphName {
                    text: text(entry.terminal).to_owned(),
                    at: Point::new(inner.x + into_x * gutter, inner.y + into_y * gutter),
                    reach: Point::new(into_x, into_y),
                });
            }
        }
    }
    Some(CatalogArtwork {
        size: layout.size,
        icon: Some(layout.icon),
        icon_at: (
            cx as f32 - (ink_left + ink_right) / 2.0,
            cy as f32 - (ink_top + ink_bottom) / 2.0,
        ),
        body: (low, high),
        terminals: terminals.into_iter().collect::<Option<Vec<_>>>()?,
        segments: Vec::new(),
        strokes,
        names,
        leads: Some(layout.edges.map(|edge| edge.lead)),
    })
}

// ---------------------------------------------------------------------------
// The placement
// ---------------------------------------------------------------------------

/// One terminal as the artwork places it, in symbol coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Placed {
    at: Point,
    side: SymbolPinSide,
    /// Whether the artwork itself draws its lead.
    drawn: bool,
}

/// A line drawn in code beside or instead of a catalog artwork's own
/// leads, in symbol coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtworkStroke {
    pub points: Vec<(f32, f32)>,
    /// Whether the last point joins back to the first.
    pub closed: bool,
}

impl ArtworkStroke {
    fn closed(corners: &[(i32, i32)]) -> Self {
        Self {
            points: corners.iter().map(|&(x, y)| (x as f32, y as f32)).collect(),
            closed: true,
        }
    }
}

/// The artwork a catalog code model's placement draws, with each of its
/// terminals placed on it.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogArtwork {
    size: (i32, i32),
    /// The icon-only artwork a grown box draws in place of the device's own.
    icon: Option<&'static str>,
    /// Where the centre of the artwork is drawn: the origin, or for a grown
    /// box's icon wherever centres its ink in the box.
    icon_at: (f32, f32),
    body: (Point, Point),
    /// Parallel to the binding's terminal order.
    terminals: Vec<Placed>,
    /// Leads run to the body for terminals artwork leaves out.
    segments: Vec<(Point, Point)>,
    /// A grown box's outline, leads and marks.
    strokes: Vec<ArtworkStroke>,
    names: Vec<GlyphName>,
    /// A grown box's lead lengths: left, right, top, bottom.
    leads: Option<[i32; 4]>,
}

/// The artwork placement of a catalog code model's binding; `None` for a
/// binding the catalog sets no layout for, or whose interface the layout
/// cannot place, and for a device at the widths its whole artwork is drawn
/// against the frozen artwork block.
pub fn catalog_artwork(binding: &LibraryCellInstance) -> Option<CatalogArtwork> {
    let stable_id = binding.builtin_xspice.as_ref()?.stable_id.as_str();
    if let Some(layout) = GROWN.iter().find(|layout| layout.stable_id == stable_id) {
        return grow(layout, binding);
    }
    DRAWN
        .iter()
        .find(|layout| layout.stable_id == stable_id)
        .and_then(|layout| place(layout, binding))
}

impl CatalogArtwork {
    /// The size the artwork is drawn at, centred on the symbol origin.
    pub fn artwork_size(&self) -> (i32, i32) {
        self.size
    }

    /// The icon-only artwork a grown box draws in place of the device's own
    /// artwork; `None` where the device's artwork is drawn whole.
    pub fn icon(&self) -> Option<&'static str> {
        self.icon
    }

    /// Where the centre of the artwork is drawn, in symbol coordinates: the
    /// origin, or for a grown box's icon wherever centres its ink in the box.
    pub fn icon_offset(&self) -> (f32, f32) {
        self.icon_at
    }

    /// How many terminals the placement has.
    pub fn terminal_count(&self) -> usize {
        self.terminals.len()
    }

    /// The artwork's terminals as a block: pins in interface order, the
    /// frame round the artwork and every terminal as the body.
    pub fn block(&self, ports: &[PortSpec]) -> GeneratedSymbol {
        let pins = ports
            .iter()
            .zip(&self.terminals)
            .map(|(port, placed)| GeneratedPin {
                name: port.name.clone(),
                direction: port.direction,
                side: placed.side,
                offset: placed.at,
            })
            .collect();
        let (min, max) = self.frame();
        let width = 2 * min.x.abs().max(max.x.abs());
        let height = 2 * min.y.abs().max(max.y.abs());
        GeneratedSymbol {
            body_extent: (min, max),
            ..GeneratedSymbol::fixed_block(pins, width, height)
        }
    }

    /// The box holding the artwork, the body and every terminal; a grown
    /// box holds its icon.
    fn frame(&self) -> (Point, Point) {
        let (width, height) = self.size;
        let corners = if self.icon.is_some() {
            [self.body.0, self.body.1]
        } else {
            [
                Point::new(-width / 2, -height / 2),
                Point::new(width / 2, height / 2),
            ]
        };
        corners
            .into_iter()
            .chain([self.body.0, self.body.1])
            .chain(self.terminals.iter().map(|placed| placed.at))
            .fold((corners[0], corners[1]), |(min, max), point| {
                (
                    Point::new(min.x.min(point.x), min.y.min(point.y)),
                    Point::new(max.x.max(point.x), max.y.max(point.y)),
                )
            })
    }

    /// The terminals the artwork's own leads reach, each point once.
    pub fn lead_offsets(&self) -> Vec<Point> {
        let mut offsets = Vec::new();
        for placed in &self.terminals {
            if placed.drawn && !offsets.contains(&placed.at) {
                offsets.push(placed.at);
            }
        }
        offsets
    }

    /// The leads run to the body for terminals the artwork leaves out, as
    /// `(terminal, body edge)` pairs.
    pub fn extra_segments(&self) -> Vec<(Point, Point)> {
        self.segments.clone()
    }

    /// A grown box's outline, its leads and their marks.
    pub fn strokes(&self) -> &[ArtworkStroke] {
        &self.strokes
    }

    /// The names lettered: inside a grown box, beside their leads; beside
    /// the leads run to the body of artwork that leaves them out.
    pub fn names(&self) -> Vec<GlyphName> {
        self.names.clone()
    }

    /// A grown box, as its corners, and its lead lengths on the left, right,
    /// top and bottom edges; `None` for artwork that draws its own leads.
    pub fn grown_box(&self) -> Option<((Point, Point), [i32; 4])> {
        self.leads.map(|leads| (self.body, leads))
    }
}
