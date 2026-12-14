//! Where a catalog code model's terminals sit on the artwork it draws.
//!
//! The artwork is drawn at its own size, centred on the symbol origin, and
//! every terminal sits on the end of a lead. A terminal the artwork draws a
//! lead for sits on that lead's end, mapped here by name, never by order.
//! Every other terminal gets a lead of its own: an optional pin the artwork
//! leaves out, the reference side of a differential port, and each element of
//! a vector port past those the artwork draws, which continue the port's
//! column or row at the grid pitch. Such a lead runs straight to the
//! artwork's body, the body's edge drawn on past its corner where the
//! terminal lies beyond it, as IEEE Std 91 extends an input side. Where the
//! body is itself a conductor, as a microstrip's strip is, the lead stands
//! free and ends in a contact bar instead, as a device glyph's extras do.
//! A lead the artwork does not draw is lettered with its terminal's name.
//!
//! Nothing is stretched, and no lead stands for more than one terminal: a
//! vector port takes as many leads as it has elements.

use rspice_design_model::Point;
use rspice_design_model::symbol_pin::SymbolPinSide::{self, Bottom, Left, Right, Top};

use crate::schematic::component::LibraryCellInstance;
use crate::schematic::generated_veriloga_catalog::GlyphName;
use crate::schematic::port::PortSpec;
use crate::symbol_generation::{GeneratedPin, GeneratedSymbol};

/// How a terminal's lead reaches the artwork.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// The artwork draws the lead.
    Lead,
    /// A lead of its own, run to the body's edge.
    Body,
    /// A free lead ending in a contact bar.
    Bar,
}

/// The terminals of one side of a port, in element order: on the artwork's
/// leads first, then carried at `next`, `next + step`, and so on.
#[derive(Debug, Clone, Copy)]
struct Column {
    side: SymbolPinSide,
    leads: &'static [(i32, i32)],
    next: (i32, i32),
    step: (i32, i32),
    reach: Reach,
}

/// Terminals on the artwork's own leads.
const fn lead(side: SymbolPinSide, leads: &'static [(i32, i32)]) -> Column {
    Column {
        side,
        leads,
        next: (0, 0),
        step: (0, 0),
        reach: Reach::Lead,
    }
}

/// A vector's first elements on the artwork's leads, the rest carried to
/// the body from `next` on, one grid step apart.
const fn bus(
    side: SymbolPinSide,
    leads: &'static [(i32, i32)],
    next: (i32, i32),
    step: (i32, i32),
) -> Column {
    Column {
        side,
        leads,
        next,
        step,
        reach: Reach::Body,
    }
}

/// A terminal the artwork does not draw, its lead run to the body.
const fn body(side: SymbolPinSide, at: (i32, i32)) -> Column {
    bus(side, &[], at, (0, 0))
}

/// Terminals the artwork does not draw, carried to the body from `next` on.
const fn body_run(side: SymbolPinSide, next: (i32, i32), step: (i32, i32)) -> Column {
    bus(side, &[], next, step)
}

/// A terminal the artwork does not draw, on a free lead ending in a bar.
const fn bar(side: SymbolPinSide, at: (i32, i32)) -> Column {
    Column {
        side,
        leads: &[],
        next: at,
        step: (0, 0),
        reach: Reach::Bar,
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

/// One catalog device's artwork, in the artwork's own coordinates (origin
/// at its box's top left).
#[derive(Debug)]
struct Layout {
    stable_id: &'static str,
    /// The size the artwork is drawn at.
    size: (i32, i32),
    /// The body carried leads run to: left, top, right, bottom.
    body: (i32, i32, i32, i32),
    ports: &'static [PortLayout],
    /// Artwork drawn against the frozen artwork block at its catalog widths:
    /// the layout takes over only at the widths that block does not fit.
    frozen: bool,
}

const fn layout(
    stable_id: &'static str,
    size: (i32, i32),
    body: (i32, i32, i32, i32),
    ports: &'static [PortLayout],
) -> Layout {
    Layout {
        stable_id,
        size,
        body,
        ports,
        frozen: false,
    }
}

const fn frozen(
    stable_id: &'static str,
    size: (i32, i32),
    body: (i32, i32, i32, i32),
    ports: &'static [PortLayout],
) -> Layout {
    Layout {
        frozen: true,
        ..layout(stable_id, size, body, ports)
    }
}

/// Flip-flop and latch boxes: the asynchronous set on top, reset below.
const FLIP_FLOP_BODY: (i32, i32, i32, i32) = (10, 4, 30, 36);
const SET: PortLayout = port("set", body(Top, (20, 0)));
const RESET: PortLayout = port("reset", body(Bottom, (20, 40)));
const Q: PortLayout = port("out", lead(Right, &[(40, 10)]));
const Q_BAR: PortLayout = port("Nout", lead(Right, &[(40, 30)]));

const LAYOUTS: &[Layout] = &[
    layout(
        "rspice.xspice.bidi_bridge",
        (40, 20),
        (8, 2, 32, 18),
        &[
            port("a", bus(Left, &[(0, 10)], (0, 20), (0, 10))),
            port("d", bus(Right, &[(40, 10)], (40, 20), (0, 10))),
            port("dir", bus(Top, &[(20, 0)], (30, 0), (10, 0))),
        ],
    ),
    layout(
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
    layout(
        "rspice.xspice.core",
        (40, 20),
        (8, 2, 32, 18),
        &[pair("mc", lead(Left, &[(0, 10)]), lead(Right, &[(40, 10)]))],
    ),
    layout(
        "rspice.xspice.cpmlin",
        (60, 40),
        (17, 8, 43, 32),
        &[
            pair("p1", lead(Left, &[(0, 10)]), bar(Left, (0, 20))),
            pair("p2", lead(Right, &[(60, 10)]), bar(Right, (60, 20))),
            pair("p3", lead(Right, &[(60, 30)]), bar(Right, (60, 40))),
            pair("p4", lead(Left, &[(0, 30)]), bar(Left, (0, 40))),
            // Each sense input reads its line's own port.
            pair("p1s", lead(Left, &[(0, 10)]), bar(Left, (0, 20))),
            pair("p2s", lead(Right, &[(60, 10)]), bar(Right, (60, 20))),
            pair("p3s", lead(Right, &[(60, 30)]), bar(Right, (60, 40))),
            pair("p4s", lead(Left, &[(0, 30)]), bar(Left, (0, 40))),
        ],
    ),
    layout(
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
    layout(
        "rspice.xspice.d_lut",
        (40, 20),
        (8, 2, 32, 18),
        &[
            port("in", bus(Left, &[(0, 10)], (0, 20), (0, 10))),
            port("out", lead(Right, &[(40, 10)])),
        ],
    ),
    layout(
        "rspice.xspice.d_pulldown",
        (20, 40),
        (4, 9, 16, 40),
        &[port("out", lead(Top, &[(10, 0)]))],
    ),
    layout(
        "rspice.xspice.d_pullup",
        (20, 40),
        (5, 0, 15, 31),
        &[port("out", lead(Bottom, &[(10, 40)]))],
    ),
    layout(
        "rspice.xspice.d_ram",
        (40, 40),
        (10, 4, 30, 36),
        &[
            port("data_in", bus(Left, &[(0, 30)], (0, 40), (0, 10))),
            port("data_out", bus(Right, &[(40, 20)], (40, 30), (0, 10))),
            port("address", bus(Left, &[(0, 10)], (0, 0), (0, -10))),
            port("write_en", lead(Bottom, &[(20, 40)])),
            port("select", bus(Top, &[(20, 0)], (30, 0), (10, 0))),
        ],
    ),
    layout(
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
    layout(
        "rspice.xspice.d_state",
        (40, 40),
        (10, 4, 30, 36),
        &[
            port("in", bus(Left, &[(0, 20)], (0, 10), (0, -10))),
            port("clk", lead(Left, &[(0, 30)])),
            port("reset", lead(Bottom, &[(20, 40)])),
            port("out", bus(Right, &[(40, 20)], (40, 10), (0, -10))),
        ],
    ),
    layout(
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
    layout(
        "rspice.xspice.delay",
        (40, 20),
        (8, 2, 32, 16),
        &[
            port("in", lead(Left, &[(0, 10)])),
            port("out", lead(Right, &[(40, 10)])),
            port("cntrl", lead(Bottom, &[(20, 20)])),
        ],
    ),
    layout(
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
    layout(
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
    layout(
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
    layout(
        "rspice.xspice.msopen",
        (40, 20),
        (8, 8, 26, 12),
        &[pair("p1", lead(Left, &[(0, 10)]), bar(Left, (0, 20)))],
    ),
    layout(
        "rspice.xspice.multi_input_pwl",
        (40, 20),
        (8, 2, 32, 18),
        &[
            pair(
                "in",
                bus(Left, &[(0, 10)], (0, 30), (0, 20)),
                body_run(Left, (0, 20), (0, 20)),
            ),
            pair("out", lead(Right, &[(40, 10)]), body(Right, (40, 20))),
        ],
    ),
    layout(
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
    layout(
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
    layout(
        "rspice.xspice.potentiometer",
        (40, 20),
        (6, 4, 34, 16),
        &[
            port("r0", lead(Left, &[(0, 10)])),
            port("wiper", lead(Top, &[(20, 0)])),
            port("r1", lead(Right, &[(40, 10)])),
        ],
    ),
    layout(
        "rspice.xspice.seegenerator",
        (40, 40),
        (8, 8, 32, 32),
        &[
            port("ctrl", lead(Left, &[(0, 20)])),
            port("mon", lead(Right, &[(40, 30)])),
            port("out", bus(Right, &[(40, 20)], (40, 10), (0, -10))),
        ],
    ),
    layout(
        "rspice.xspice.sidiode",
        (40, 20),
        (12, 4, 28, 16),
        &[pair("ds", lead(Left, &[(0, 10)]), lead(Right, &[(40, 10)]))],
    ),
    layout(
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
    layout(
        "rspice.xspice.xyce_d_add",
        (40, 40),
        (10, 4, 30, 36),
        &[
            port("dpwr", body(Top, (20, 0))),
            port("dgnd", body(Bottom, (20, 40))),
            port("in", lead(Left, &[(0, 10), (0, 20), (0, 30)])),
            port("sum", lead(Right, &[(40, 10)])),
            port("carry", lead(Right, &[(40, 30)])),
        ],
    ),
    // Drawn on the frozen artwork block at their catalog widths, scaled to
    // its 60 by 40 box; past those widths the further elements are carried.
    frozen(
        "rspice.xspice.d_xnor",
        (60, 40),
        (14, 4, 50, 36),
        &[
            port("in", bus(Left, &[(0, 10), (0, 30)], (0, 40), (0, 10))),
            port("out", lead(Right, &[(60, 20)])),
        ],
    ),
    frozen(
        "rspice.xspice.d_source",
        (60, 40),
        (12, 4, 48, 36),
        &[port("out", bus(Right, &[(60, 20)], (60, 30), (0, 10)))],
    ),
    frozen(
        "rspice.xspice.file_source",
        (60, 40),
        (12, 4, 48, 36),
        &[port("out", bus(Right, &[(60, 20)], (60, 30), (0, 10)))],
    ),
];

/// A carried lead's run, and the half-length of a free lead's contact bar.
const BAR_LEAD: i32 = 10;
const BAR_HALF: i32 = 5;
/// How far a lettered name stands off its terminal along the lead, and off
/// the lead's axis: a device glyph's spacing.
const NAME_GAP: i32 = 3;
const NAME_LIFT: i32 = 1;

/// The fewest elements a vector port of `stable_id` takes: one per lead its
/// artwork draws for it. A nullable port is never narrower, since its
/// artwork draws the lead whatever its width; left open, it is written as
/// `null` all the same.
pub(super) fn drawn_elements(stable_id: &str, port: &str) -> usize {
    LAYOUTS
        .iter()
        .find(|layout| layout.stable_id == stable_id)
        .and_then(|layout| {
            layout
                .ports
                .iter()
                .find(|spec| spec.name.eq_ignore_ascii_case(port))
        })
        .map_or(0, |spec| spec.plus.leads.len())
}

/// One terminal as the artwork places it, in symbol coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Placed {
    at: Point,
    side: SymbolPinSide,
    reach: Reach,
    /// Whether its name is lettered: a carried terminal, except inside a
    /// run along the top or bottom edge, which letters its last element only,
    /// its names reading along the run.
    lettered: bool,
}

/// The artwork a catalog code model's placement draws, with each of its
/// terminals placed on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogArtwork {
    size: (i32, i32),
    /// The body carried leads run to, in symbol coordinates.
    body: (Point, Point),
    /// Parallel to the binding's terminal order.
    terminals: Vec<Placed>,
}

/// The artwork placement of a catalog code model's binding; `None` for a
/// binding the catalog sets no layout for, or whose interface the layout
/// cannot place: a port it does not name, or a vector narrower than the
/// leads its artwork draws.
pub fn catalog_artwork(binding: &LibraryCellInstance) -> Option<CatalogArtwork> {
    let contract = binding.builtin_xspice.as_ref()?;
    let layout = LAYOUTS
        .iter()
        .find(|layout| layout.stable_id == contract.stable_id)?;
    let (width, height) = layout.size;
    let centred = |(x, y): (i32, i32)| Point::new(x - width / 2, y - height / 2);
    let mut terminals = vec![None; binding.terminal_order.len()];
    let mut as_drawn = true;
    for port in &contract.ports {
        let spec = layout
            .ports
            .iter()
            .find(|spec| spec.name.eq_ignore_ascii_case(&port.name))?;
        let elements = port.vector_width;
        let differential = spec.minus.is_some();
        if port.terminals.len() != elements * if differential { 2 } else { 1 } {
            return None;
        }
        let drawn = [Some(spec.plus), spec.minus]
            .into_iter()
            .flatten()
            .map(|column| column.leads.len())
            .collect::<Vec<_>>();
        if drawn.iter().any(|&leads| leads > elements) {
            return None;
        }
        as_drawn &= drawn.iter().all(|&leads| leads == elements);
        for (index, &terminal) in port.terminals.iter().enumerate() {
            let (column, element) = match spec.minus {
                Some(minus) if index % 2 == 1 => (minus, index / 2),
                Some(_) => (spec.plus, index / 2),
                None => (spec.plus, index),
            };
            let (at, reach) = match column.leads.get(element) {
                Some(&at) => (at, Reach::Lead),
                None => {
                    let k = (element - column.leads.len()) as i32;
                    let (x, y) = column.next;
                    let (dx, dy) = column.step;
                    ((x + k * dx, y + k * dy), column.reach)
                }
            };
            let along_edge = matches!(column.side, Top | Bottom) && column.step != (0, 0);
            let placed = Placed {
                at: centred(at),
                side: column.side,
                reach,
                lettered: reach != Reach::Lead && (!along_edge || element + 1 == elements),
            };
            *terminals.get_mut(terminal)? = Some(placed);
        }
    }
    if layout.frozen && as_drawn {
        return None;
    }
    let (left, top, right, bottom) = layout.body;
    Some(CatalogArtwork {
        size: layout.size,
        body: (centred((left, top)), centred((right, bottom))),
        terminals: terminals.into_iter().collect::<Option<Vec<_>>>()?,
    })
}

impl CatalogArtwork {
    /// The size the artwork is drawn at, centred on the symbol origin.
    pub fn artwork_size(&self) -> (i32, i32) {
        self.size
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

    /// The box holding the artwork, every terminal and every lead drawn
    /// beside the artwork.
    fn frame(&self) -> (Point, Point) {
        let (width, height) = self.size;
        let corners = [
            Point::new(-width / 2, -height / 2),
            Point::new(width / 2, height / 2),
        ];
        let points = corners
            .into_iter()
            .chain(self.terminals.iter().map(|placed| placed.at))
            .chain(
                self.extra_segments()
                    .into_iter()
                    .flat_map(|(from, to)| [from, to]),
            );
        points.fold((corners[0], corners[1]), |(min, max), point| {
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
            if placed.reach == Reach::Lead && !offsets.contains(&placed.at) {
                offsets.push(placed.at);
            }
        }
        offsets
    }

    /// The carried terminals, each point once.
    fn carried(&self) -> impl Iterator<Item = (usize, &Placed)> {
        self.terminals
            .iter()
            .enumerate()
            .filter(|(_, placed)| placed.reach != Reach::Lead)
            .filter(|(index, placed)| {
                !self.terminals[..*index]
                    .iter()
                    .any(|earlier| earlier.at == placed.at)
            })
    }

    /// The leads drawn beside the artwork, as line segments in symbol
    /// coordinates: each carried terminal's lead, each body edge drawn on
    /// past its corner to the terminals beyond it, and each contact bar.
    pub fn extra_segments(&self) -> Vec<(Point, Point)> {
        let (low, high) = self.body;
        let mut segments = Vec::new();
        // How far past each corner every body edge is drawn on: the first
        // and last reach along the edge's axis, per side.
        let mut reach_past = [(0, 0); 4];
        for (_, placed) in self.carried() {
            let at = placed.at;
            if placed.reach == Reach::Bar {
                let inward = inward(placed.side);
                let end = Point::new(at.x + inward.0 * BAR_LEAD, at.y + inward.1 * BAR_LEAD);
                let across = (inward.1 * BAR_HALF, inward.0 * BAR_HALF);
                segments.push((at, end));
                segments.push((
                    Point::new(end.x - across.0, end.y - across.1),
                    Point::new(end.x + across.0, end.y + across.1),
                ));
                continue;
            }
            let (end, along, span) = match placed.side {
                Left => (Point::new(low.x, at.y), at.y, (low.y, high.y)),
                Right => (Point::new(high.x, at.y), at.y, (low.y, high.y)),
                Top => (Point::new(at.x, low.y), at.x, (low.x, high.x)),
                Bottom => (Point::new(at.x, high.y), at.x, (low.x, high.x)),
            };
            segments.push((at, end));
            let past = &mut reach_past[side_index(placed.side)];
            past.0 = past.0.min(along - span.0);
            past.1 = past.1.max(along - span.1);
        }
        for side in [Left, Right, Top, Bottom] {
            let (before, after) = reach_past[side_index(side)];
            let edge = |along: i32| match side {
                Left => Point::new(low.x, along),
                Right => Point::new(high.x, along),
                Top => Point::new(along, low.y),
                Bottom => Point::new(along, high.y),
            };
            let span = match side {
                Left | Right => (low.y, high.y),
                Top | Bottom => (low.x, high.x),
            };
            if before < 0 {
                segments.push((edge(span.0), edge(span.0 + before)));
            }
            if after > 0 {
                segments.push((edge(span.1), edge(span.1 + after)));
            }
        }
        segments
    }

    /// The names lettered beside the leads the artwork does not draw, each
    /// just outside its terminal and clear of the lead, as a device glyph
    /// letters its extras.
    pub fn names(&self, ports: &[PortSpec]) -> Vec<GlyphName> {
        self.carried()
            .filter(|(_, placed)| placed.lettered)
            .filter_map(|(index, placed)| {
                let port = ports.get(index)?;
                let at = placed.at;
                let (step, reach) = match placed.side {
                    Left => ((-NAME_GAP, -NAME_LIFT), Point::new(-1, -1)),
                    Right => ((NAME_GAP, -NAME_LIFT), Point::new(1, -1)),
                    Top => ((NAME_GAP, -NAME_GAP), Point::new(1, -1)),
                    Bottom => ((NAME_GAP, NAME_GAP), Point::new(1, 1)),
                };
                Some(GlyphName {
                    text: port.name.clone(),
                    at: Point::new(at.x + step.0, at.y + step.1),
                    reach,
                })
            })
            .collect()
    }
}

/// The way into the artwork from a terminal on `side`.
const fn inward(side: SymbolPinSide) -> (i32, i32) {
    match side {
        Left => (1, 0),
        Right => (-1, 0),
        Top => (0, 1),
        Bottom => (0, -1),
    }
}

const fn side_index(side: SymbolPinSide) -> usize {
    match side {
        Left => 0,
        Right => 1,
        Top => 2,
        Bottom => 3,
    }
}
