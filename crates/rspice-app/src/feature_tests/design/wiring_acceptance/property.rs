//! Random edit sequences on a cell view whose two sheets are drawn alike,
//! checked after every edit against six invariants:
//!
//! - **Sheet isolation.** An edit on one sheet leaves the other sheet's
//!   objects of every kind -- parts, wires, dots, buses, taps, labels,
//!   probes, notes and shapes -- and its nets exactly as they were, although
//!   both sheets draw on the very same coordinates.
//! - **A dot pasted alone reads its own sheet.** A paste of dots alone lands
//!   exactly when the open sheet's own wires and dots, with the other
//!   sheet's left out, give it a crossing to go to.
//! - **Dots are junctions.** The dots painted are the points the junction
//!   rule marks on the design a run reads, and each is where the netlister
//!   joins three conductor ends or the crossing the dot itself joins.
//! - **Undo is exact.** Undo puts back the objects and the connectivity the
//!   edit found, to the bit, and redo what it left, each showing the sheet
//!   the edit was made on. Opening the other sheet is navigation: it changes
//!   nothing else and leaves both histories as they were.
//! - **No wire doubles back.** No wire reverses onto itself at a vertex or
//!   holds a zero-length segment.
//! - **A move keeps the nets.** Moving, dragging or turning parts with their
//!   connections leaves every net that joins two pins or more whole and apart
//!   from every other such net. A pin nothing was connected to may land on
//!   one, and a loose part set into a wire stands in series in it.
//!
//! The default run checks [`DEFAULT_SEQUENCES`] seeded sequences. The full
//! eight thousand are ignored by default and run with
//! `cargo test -p rspice-app --lib -- --ignored eight_thousand_random_edit_sequences`.
//! A failure is shrunk to the fewest steps that still fail the same way and
//! reported with its seed and those steps, written as the Rust a regression
//! test replays from the annotated drawing. Each different way of failing is
//! reported once.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::Bench;
use crate::workbench::app_state::AppState;
use rspice_app_design::schematic::view::selection_transform::SelectionTransform;
use rspice_app_state::state::{
    Component, ComponentType, Junction, MoveSelectionMode, Point, Rotation, Wire,
};
use rspice_design::schematic::bus::{Bus, BusTap};
use rspice_design::schematic::clipboard::ClipboardData;
use rspice_design::schematic::design_note::DesignNote;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::documentation_shape::DocumentationShape;
use rspice_design::schematic::junction_edit::JunctionRule;
use rspice_design::schematic::net_label::NetLabel;
use rspice_design::schematic::owned::Schematic;
use rspice_design::schematic::probe::SchematicProbe;

/// Sequences the default test run checks, about 27 s alone in the dev
/// profile. The full eight thousand take about nine minutes.
const DEFAULT_SEQUENCES: u64 = 400;
/// Edits in one sequence.
const STEPS: usize = 12;
/// Every coordinate an edit names is a multiple of this.
const PITCH: i32 = 20;

pub(super) fn p(x: i32, y: i32) -> Point {
    Point::new(x, y)
}

/// One object an edit selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pick {
    Part(u64),
    Wire(u64),
    Bus(u64),
    Tap(u64),
    Label(u64),
}

impl Pick {
    const fn id(self) -> u64 {
        match self {
            Self::Part(id) | Self::Wire(id) | Self::Bus(id) | Self::Tap(id) | Self::Label(id) => id,
        }
    }
}

/// One way to turn or flip a selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Turn {
    Clockwise,
    CounterClockwise,
    MirrorHorizontal,
    MirrorVertical,
}

impl Turn {
    fn transform(self) -> SelectionTransform {
        match self {
            Self::Clockwise => SelectionTransform::RotateClockwise,
            Self::CounterClockwise => SelectionTransform::RotateCounterClockwise,
            Self::MirrorHorizontal => SelectionTransform::MirrorHorizontal,
            Self::MirrorVertical => SelectionTransform::MirrorVertical,
        }
    }
}

/// One edit, named the way a user would make it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Step {
    /// Wire-tool clicks; two points off one line route an L.
    Draw(Vec<Point>),
    /// Select one object and delete it.
    Delete(Pick),
    /// Move the selection by a delta, breaking its connections or not.
    Move(Vec<Pick>, Point, bool),
    /// Drag a part through offsets from where it stands.
    Drag(u64, Vec<Point>),
    /// Stretch one wire segment by a delta.
    Stretch(u64, usize, Point),
    /// Turn or flip the selection.
    Transform(Vec<Pick>, Turn),
    /// Drop a resistor whose `+` pin lands on the point, turned so.
    Place(Point, Rotation),
    /// Drop an amplifier, two of whose pins stand on one side, with its
    /// first pin on the point, turned so.
    PlaceAmplifier(Point, Rotation),
    /// A junction-tool click.
    Junction(Point),
    /// Copy the selection.
    Copy(Vec<Pick>),
    /// Paste the clipboard with its middle at the point.
    Paste(Point),
    /// Copy one dot alone and paste it at the point.
    PasteDot(u64, Point),
    /// Open the other sheet.
    Sheet,
    Undo,
    Redo,
    /// A net-label click at the point; the number tells the label's name
    /// apart from the others the sheet holds.
    Label(Point, u32),
    /// Bus-tool clicks, the bus declared four wide under a name its number
    /// makes.
    Bus(Vec<Point>, u32),
    /// A tap from the bus at the first point out to the second, for the
    /// bus member numbered.
    Tap(u64, Point, Point, u32),
}

impl Step {
    /// The step as Rust, for a regression test to replay.
    fn rust(&self) -> String {
        let point = |point: &Point| format!("p({}, {})", point.x, point.y);
        let points = |points: &[Point]| {
            let listed = points.iter().map(point).collect::<Vec<_>>();
            format!("vec![{}]", listed.join(", "))
        };
        let picks = |picks: &[Pick]| {
            let listed = picks
                .iter()
                .map(|pick| format!("Pick::{pick:?}"))
                .collect::<Vec<_>>();
            format!("vec![{}]", listed.join(", "))
        };
        match self {
            Self::Draw(clicks) => format!("Draw({})", points(clicks)),
            Self::Delete(pick) => format!("Delete(Pick::{pick:?})"),
            Self::Move(selection, delta, broken) => {
                format!("Move({}, {}, {broken})", picks(selection), point(delta))
            }
            Self::Drag(part, offsets) => format!("Drag({part}, {})", points(offsets)),
            Self::Stretch(wire, segment, delta) => {
                format!("Stretch({wire}, {segment}, {})", point(delta))
            }
            Self::Transform(selection, turn) => {
                format!("Transform({}, Turn::{turn:?})", picks(selection))
            }
            Self::Place(pin, rotation) => format!("Place({}, Rotation::{rotation:?})", point(pin)),
            Self::PlaceAmplifier(pin, rotation) => {
                format!("PlaceAmplifier({}, Rotation::{rotation:?})", point(pin))
            }
            Self::Junction(at) => format!("Junction({})", point(at)),
            Self::Copy(selection) => format!("Copy({})", picks(selection)),
            Self::Paste(at) => format!("Paste({})", point(at)),
            Self::PasteDot(dot, at) => format!("PasteDot({dot}, {})", point(at)),
            Self::Sheet => "Sheet".to_owned(),
            Self::Undo => "Undo".to_owned(),
            Self::Redo => "Redo".to_owned(),
            Self::Label(at, name) => format!("Label({}, {name})", point(at)),
            Self::Bus(clicks, name) => format!("Bus({}, {name})", points(clicks)),
            Self::Tap(bus, from, to, member) => {
                format!("Tap({bus}, {}, {}, {member})", point(from), point(to))
            }
        }
    }

    /// Whether the step edits the active sheet, as opposed to navigating,
    /// copying or stepping through history.
    fn edits_a_sheet(&self) -> bool {
        !matches!(self, Self::Undo | Self::Redo | Self::Sheet | Self::Copy(_))
    }
}

/// A small xorshift generator: the sequences are a function of the seed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(
            seed.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                .wrapping_add(0xD1B5_4A32_D192_ED03)
                | 1,
        )
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(bound.max(1)).unwrap_or(1)).unwrap_or(0)
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> Option<T> {
        (!items.is_empty()).then(|| items[self.below(items.len())].clone())
    }

    /// A multiple of the pitch in `-reach..=reach` pitches, never zero.
    fn step(&mut self, reach: usize) -> i32 {
        let magnitude = i32::try_from(self.below(reach) + 1).unwrap_or(1) * PITCH;
        if self.chance(50) {
            magnitude
        } else {
            -magnitude
        }
    }

    /// A pitch point in the window both fixture sheets draw in.
    fn point(&mut self) -> Point {
        let x = i32::try_from(self.below(21)).unwrap_or(0) * PITCH;
        let y = i32::try_from(self.below(16)).unwrap_or(0) * PITCH;
        p(x, y)
    }
}

/// The active sheet's objects, as a generator reads them.
struct ActiveSheet {
    parts: Vec<Component>,
    wires: Vec<Wire>,
    junctions: Vec<Point>,
    /// The same dots, by identity.
    dots: Vec<u64>,
    buses: Vec<Bus>,
    taps: Vec<u64>,
    labels: Vec<u64>,
    /// The other sheet's wires and dots, which share these coordinates.
    other_wires: Vec<Wire>,
    other_junctions: Vec<Point>,
}

impl ActiveSheet {
    fn read(bench: &Bench) -> Self {
        let active = bench.active_sheet();
        let document = bench.state().model.schematic.document();
        let on_sheet = |id: u64| bench.sheet_of(id) == active;
        Self {
            parts: document
                .components
                .iter()
                .filter(|part| on_sheet(part.id))
                .cloned()
                .collect(),
            wires: document
                .wires
                .iter()
                .filter(|wire| on_sheet(wire.id))
                .cloned()
                .collect(),
            junctions: document
                .junctions
                .iter()
                .filter(|junction| on_sheet(junction.id))
                .map(|junction| junction.pos)
                .collect(),
            dots: document
                .junctions
                .iter()
                .map(|junction| junction.id)
                .filter(|id| on_sheet(*id))
                .collect(),
            buses: document
                .buses
                .iter()
                .filter(|bus| on_sheet(bus.id))
                .cloned()
                .collect(),
            taps: document
                .bus_taps
                .iter()
                .map(|tap| tap.id)
                .filter(|id| on_sheet(*id))
                .collect(),
            labels: document
                .net_labels
                .iter()
                .map(|label| label.id)
                .filter(|id| on_sheet(*id))
                .collect(),
            other_wires: document
                .wires
                .iter()
                .filter(|wire| !on_sheet(wire.id))
                .cloned()
                .collect(),
            other_junctions: document
                .junctions
                .iter()
                .filter(|junction| !on_sheet(junction.id))
                .map(|junction| junction.pos)
                .collect(),
        }
    }

    /// Up to three objects, mostly parts and wires.
    fn picks(&self, rng: &mut Rng) -> Vec<Pick> {
        let mut picks = Vec::new();
        for _ in 0..=rng.below(3) {
            let pick = match rng.below(100) {
                0..=54 => None,
                55..=89 => rng.pick(&self.wires).map(|wire| Pick::Wire(wire.id)),
                90..=93 => rng.pick(&self.buses).map(|bus| Pick::Bus(bus.id)),
                94..=96 => rng.pick(&self.taps).map(Pick::Tap),
                _ => rng.pick(&self.labels).map(Pick::Label),
            }
            .or_else(|| rng.pick(&self.parts).map(|part| Pick::Part(part.id)));
            if let Some(pick) = pick.filter(|pick| !picks.contains(pick)) {
                picks.push(pick);
            }
        }
        picks
    }

    /// A pitch point on one of the active buses.
    fn on_bus(&self, rng: &mut Rng) -> Option<(u64, Point)> {
        let bus = rng.pick(&self.buses)?;
        let segment = rng.below(bus.points.len().saturating_sub(1));
        let (a, b) = (*bus.points.get(segment)?, *bus.points.get(segment + 1)?);
        let span = ((b.x - a.x).abs() + (b.y - a.y).abs()) / PITCH;
        let along =
            i32::try_from(rng.below(usize::try_from(span + 1).unwrap_or(1))).unwrap_or(0) * PITCH;
        Some((
            bus.id,
            p(
                a.x + (b.x - a.x).signum() * along,
                a.y + (b.y - a.y).signum() * along,
            ),
        ))
    }

    fn pins(&self) -> Vec<Point> {
        self.parts
            .iter()
            .flat_map(|part| part.terminal_positions())
            .map(|(_, point)| point)
            .collect()
    }

    fn vertices(&self) -> Vec<Point> {
        vertices(&self.wires)
    }

    /// A pitch point strictly inside one of the active wires' segments.
    fn interior(&self, rng: &mut Rng) -> Option<Point> {
        let segments = self
            .wires
            .iter()
            .flat_map(|wire| wire.points.windows(2))
            .filter(|segment| {
                let (a, b) = (segment[0], segment[1]);
                (a.x == b.x && (a.y - b.y).abs() >= 2 * PITCH)
                    || (a.y == b.y && (a.x - b.x).abs() >= 2 * PITCH)
            })
            .collect::<Vec<_>>();
        let segment = rng.pick(&segments)?;
        let (a, b) = (segment[0], segment[1]);
        let span = ((b.x - a.x).abs() + (b.y - a.y).abs()) / PITCH;
        let along = i32::try_from(rng.below(usize::try_from(span - 1).unwrap_or(1)) + 1)
            .unwrap_or(1)
            * PITCH;
        Some(p(
            a.x + (b.x - a.x).signum() * along,
            a.y + (b.y - a.y).signum() * along,
        ))
    }

    /// Where an orthogonal segment of one active wire crosses another's.
    fn crossings(&self) -> Vec<Point> {
        crossings(&self.wires)
    }

    /// The crossings and dots of either sheet, where a dot copied alone can
    /// go.
    fn meetings(&self) -> Vec<Point> {
        let mut points = crossings(&self.wires);
        points.extend(crossings(&self.other_wires));
        points.extend(self.junctions.iter().copied());
        points.extend(self.other_junctions.iter().copied());
        points
    }

    /// Where a paste lands: as often as not a crossing, a dot or a vertex
    /// of either sheet, and otherwise anywhere on the canvas.
    fn landing(&self, rng: &mut Rng) -> Point {
        let mut points = self.meetings();
        points.extend(vertices(&self.wires));
        points.extend(vertices(&self.other_wires));
        if rng.chance(50)
            && let Some(point) = rng.pick(&points)
        {
            return point;
        }
        rng.point()
    }

    /// A point a click would aim for: a pin, a vertex, a wire's inside or
    /// open canvas.
    fn target(&self, rng: &mut Rng) -> Point {
        match rng.below(4) {
            0 => rng.pick(&self.pins()),
            1 => rng.pick(&self.vertices()),
            2 => self.interior(rng),
            _ => None,
        }
        .unwrap_or_else(|| rng.point())
    }
}

/// Every vertex of `wires`.
fn vertices(wires: &[Wire]) -> Vec<Point> {
    wires
        .iter()
        .flat_map(|wire| wire.points.iter().copied())
        .collect()
}

/// Where an orthogonal segment of one of `wires` crosses another's.
fn crossings(wires: &[Wire]) -> Vec<Point> {
    let segments = wires
        .iter()
        .flat_map(|wire| wire.points.windows(2).map(|pair| (pair[0], pair[1])))
        .collect::<Vec<_>>();
    let mut found = Vec::new();
    for &(a, b) in &segments {
        for &(c, d) in &segments {
            if a.y == b.y && c.x == d.x {
                let x = c.x;
                let y = a.y;
                if a.x.min(b.x) < x && x < a.x.max(b.x) && c.y.min(d.y) < y && y < c.y.max(d.y) {
                    found.push(p(x, y));
                }
            }
        }
    }
    found
}

/// The next edit for the bench as it stands.
fn generate(bench: &Bench, rng: &mut Rng) -> Step {
    let sheet = ActiveSheet::read(bench);
    let roll = rng.below(124);
    let step = match roll {
        0..=19 => {
            let start = sheet.target(rng);
            let end = if rng.chance(60) {
                let reach = rng.step(6);
                if rng.chance(50) {
                    p(start.x + reach, start.y)
                } else {
                    p(start.x, start.y + reach)
                }
            } else {
                sheet.target(rng)
            };
            (start != end).then(|| Step::Draw(vec![start, end]))
        }
        20..=25 => sheet.picks(rng).first().copied().map(Step::Delete),
        26..=33 => {
            let picks = sheet.picks(rng);
            let delta = p(rng.step(3), if rng.chance(50) { 0 } else { rng.step(3) });
            (!picks.is_empty()).then(|| Step::Move(picks, delta, rng.chance(25)))
        }
        34..=41 => rng.pick(&sheet.parts).map(|part| {
            let offsets = (0..=rng.below(3))
                .map(|_| p(rng.step(3), rng.step(3)))
                .scan(Point::origin(), |at, step| {
                    *at = p(at.x + step.x, at.y + step.y);
                    Some(*at)
                })
                .collect();
            Step::Drag(part.id, offsets)
        }),
        42..=47 => rng.pick(&sheet.wires).and_then(|wire| {
            let segment = rng.below(wire.points.len().saturating_sub(1));
            let (a, b) = (*wire.points.get(segment)?, *wire.points.get(segment + 1)?);
            let delta = if a.y == b.y {
                p(0, rng.step(3))
            } else if a.x == b.x {
                p(rng.step(3), 0)
            } else {
                return None;
            };
            Some(Step::Stretch(wire.id, segment, delta))
        }),
        48..=53 => {
            let picks = sheet.picks(rng);
            let turn = [
                Turn::Clockwise,
                Turn::CounterClockwise,
                Turn::MirrorHorizontal,
                Turn::MirrorVertical,
            ][rng.below(4)];
            (!picks.is_empty()).then_some(Step::Transform(picks, turn))
        }
        54..=61 => {
            let at = sheet.interior(rng).unwrap_or_else(|| rng.point());
            let rotation =
                [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270][rng.below(4)];
            Some(Step::Place(at, rotation))
        }
        62..=67 => {
            let mut candidates = sheet.crossings();
            candidates.extend(sheet.junctions.iter().copied());
            candidates.extend(sheet.vertices());
            rng.pick(&candidates).map(Step::Junction)
        }
        68..=71 => {
            let picks = sheet.picks(rng);
            (!picks.is_empty()).then_some(Step::Copy(picks))
        }
        72..=76 => Some(Step::Paste(sheet.landing(rng))),
        77..=81 => Some(Step::Sheet),
        82..=92 => Some(Step::Undo),
        93..=99 => Some(Step::Redo),
        100..=103 => {
            let name = u32::try_from(rng.below(4)).unwrap_or(0);
            Some(Step::Label(sheet.target(rng), name))
        }
        104..=107 => {
            let start = sheet.target(rng);
            let reach = rng.step(6);
            let end = if rng.chance(50) {
                p(start.x + reach, start.y)
            } else {
                p(start.x, start.y + reach)
            };
            Some(Step::Bus(
                vec![start, end],
                u32::try_from(rng.below(2)).unwrap_or(0),
            ))
        }
        // The tap tool lands a tap's end on a wire.
        108..=111 => sheet.on_bus(rng).and_then(|(bus, from)| {
            let to = if rng.chance(50) {
                rng.pick(&sheet.vertices())
            } else {
                sheet.interior(rng)
            }?;
            let member = u32::try_from(rng.below(4)).unwrap_or(0);
            (to != from).then_some(Step::Tap(bus, from, to, member))
        }),
        112..=117 => {
            let at = sheet.target(rng);
            let rotation =
                [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270][rng.below(4)];
            Some(Step::PlaceAmplifier(at, rotation))
        }
        // A dot copied alone pastes only onto a crossing of the sheet it
        // lands on, so it is aimed at where wires meet on either sheet.
        _ => rng.pick(&sheet.dots).map(|dot| {
            let at = rng
                .pick(&sheet.meetings())
                .unwrap_or_else(|| sheet.landing(rng));
            Step::PasteDot(dot, at)
        }),
    };
    step.unwrap_or(Step::Undo)
}

/// Whether the object `id` is on the active sheet now.
fn on_active_sheet(bench: &Bench, id: u64) -> bool {
    let document = bench.state().model.schematic.document();
    let exists = document.components.iter().any(|part| part.id == id)
        || document.wires.iter().any(|wire| wire.id == id)
        || document.buses.iter().any(|bus| bus.id == id)
        || document.bus_taps.iter().any(|tap| tap.id == id)
        || document.net_labels.iter().any(|label| label.id == id);
    exists && bench.sheet_of(id) == bench.active_sheet()
}

/// Where the active sheet's dot `id` stands, while it is there.
fn dot_on_active_sheet(bench: &Bench, id: u64) -> Option<Point> {
    let document = bench.state().model.schematic.document();
    document
        .junctions
        .iter()
        .find(|junction| junction.id == id)
        .filter(|_| bench.sheet_of(id) == bench.active_sheet())
        .map(|junction| junction.pos)
}

/// Select `picks` that are on the active sheet; whether any was.
fn select(bench: &mut Bench, picks: &[Pick]) -> bool {
    let live = picks
        .iter()
        .copied()
        .filter(|pick| on_active_sheet(bench, pick.id()))
        .collect::<Vec<_>>();
    bench.select(|selection| {
        for pick in &live {
            match pick {
                Pick::Part(id) => selection.select_component(*id),
                Pick::Wire(id) => selection.select_wire(*id),
                Pick::Bus(id) => selection.select_bus(*id),
                Pick::Tap(id) => selection.select_bus_tap(*id),
                Pick::Label(id) => selection.select_net_label(*id),
            }
        }
    });
    !live.is_empty()
}

/// The name a `Label` or `Bus` step numbered `name` gives on `sheet`: no
/// step names a net on both sheets, though a copy pasted across carries
/// its names with it.
fn sheet_name(sheet: usize, kind: &str, name: u32) -> String {
    format!("S{}{kind}{name}", sheet + 1)
}

/// Where a part turned to `rotation` stands for its first pin to be at `pin`.
fn part_for_pin(kind: ComponentType, pin: Point, rotation: Rotation) -> Point {
    let mut probe = Component::new(0, kind, Point::origin());
    probe.rotation = rotation;
    let offset = probe.terminal_positions()[0].1;
    p(pin.x - offset.x, pin.y - offset.y)
}

/// Make the edit. A step that names an object no longer on the active sheet
/// does nothing, which is what lets a shrunk sequence drop the step that
/// made it.
fn apply(bench: &mut Bench, step: &Step) {
    match step {
        Step::Draw(clicks) => bench.draw_wire(clicks),
        Step::Delete(pick) => {
            if select(bench, &[*pick]) {
                bench.delete_selection();
            }
        }
        Step::Move(picks, delta, broken) => {
            if select(bench, picks) {
                let mode = if *broken {
                    MoveSelectionMode::BreakConnections
                } else {
                    MoveSelectionMode::Connected
                };
                bench.move_selection(*delta, mode);
            }
        }
        Step::Drag(part, offsets) => {
            if select(bench, &[Pick::Part(*part)]) {
                bench.drag_part(*part, offsets);
            }
        }
        Step::Stretch(wire, segment, delta) => {
            let present = on_active_sheet(bench, *wire)
                && bench
                    .state()
                    .model
                    .schematic
                    .document()
                    .wires
                    .iter()
                    .any(|candidate| candidate.id == *wire && segment + 1 < candidate.points.len());
            if present {
                bench.select(|selection| selection.select_only_wire_segment(*wire, *segment));
                bench.stretch_selection(*delta);
            }
        }
        Step::Transform(picks, turn) => {
            if select(bench, picks) {
                bench.turn_selection(turn.transform());
            }
        }
        Step::Place(pin, rotation) => {
            let kind = ComponentType::Resistor;
            bench.place(kind, part_for_pin(kind, *pin, *rotation), *rotation);
        }
        Step::PlaceAmplifier(pin, rotation) => {
            let kind = ComponentType::OpAmp;
            bench.place(kind, part_for_pin(kind, *pin, *rotation), *rotation);
        }
        Step::Junction(at) => bench.click_junction(*at),
        Step::Copy(picks) => {
            if select(bench, picks) {
                bench.copy_selection();
            }
        }
        Step::Paste(at) => bench.paste_at(*at),
        Step::PasteDot(dot, at) => {
            if let Some(from) = dot_on_active_sheet(bench, *dot) {
                bench.select(|selection| selection.select_junction(from));
                bench.copy_selection();
                bench.paste_at(*at);
            }
        }
        Step::Sheet => bench.activate_sheet(1 - bench.active_sheet()),
        Step::Undo => bench.undo(),
        Step::Redo => bench.redo(),
        Step::Label(at, name) => {
            let name = sheet_name(bench.active_sheet(), "N", *name);
            bench.place_label(*at, &name);
        }
        Step::Bus(clicks, name) => {
            let name = sheet_name(bench.active_sheet(), "B", *name);
            bench.draw_bus(clicks, &format!("{name}[3:0]"));
        }
        Step::Tap(bus, from, to, member) => {
            if !on_active_sheet(bench, *bus) {
                return;
            }
            let base = bench
                .state()
                .model
                .schematic
                .document()
                .buses
                .iter()
                .find(|candidate| candidate.id == *bus)
                .and_then(|candidate| candidate.declaration.as_ref())
                .map(|declaration| declaration.name.clone());
            if let Some(base) = base {
                bench.place_tap(*bus, *from, *to, &format!("{base}[{member}]"));
            }
        }
    }
}

/// One member of a net: a wire, or a pin of a part.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Member {
    Wire(u64),
    Pin(u64, String),
}

/// What one sheet holds: its objects of every kind by id, and its nets.
#[derive(Debug, Clone, Default, PartialEq)]
struct Sheet {
    parts: Vec<Component>,
    wires: Vec<Wire>,
    junctions: Vec<Junction>,
    buses: Vec<Bus>,
    taps: Vec<BusTap>,
    labels: Vec<NetLabel>,
    probes: Vec<SchematicProbe>,
    notes: Vec<DesignNote>,
    shapes: Vec<DocumentationShape>,
    nets: BTreeSet<BTreeSet<Member>>,
}

impl Sheet {
    /// The objects of `document` that `on_sheet` admits, and `nets`.
    fn read(
        document: &SchematicDocument,
        on_sheet: impl Fn(u64) -> bool,
        nets: BTreeSet<BTreeSet<Member>>,
    ) -> Self {
        fn own<T: Clone>(
            objects: &[T],
            id: fn(&T) -> u64,
            on_sheet: &dyn Fn(u64) -> bool,
        ) -> Vec<T> {
            let mut own = objects
                .iter()
                .filter(|object| on_sheet(id(object)))
                .cloned()
                .collect::<Vec<_>>();
            own.sort_by_key(id);
            own
        }
        Self {
            parts: own(&document.components, |object| object.id, &on_sheet),
            wires: own(&document.wires, |object| object.id, &on_sheet),
            junctions: own(&document.junctions, |object| object.id, &on_sheet),
            buses: own(&document.buses, |object| object.id, &on_sheet),
            taps: own(&document.bus_taps, |object| object.id, &on_sheet),
            labels: own(&document.net_labels, |object| object.id, &on_sheet),
            probes: own(&document.probes, |object| object.id, &on_sheet),
            notes: own(&document.design_notes, |object| object.id, &on_sheet),
            shapes: own(
                &document.documentation_shapes,
                |object| object.id,
                &on_sheet,
            ),
            nets,
        }
    }
}

/// `projected` with only the objects `on_sheet` admits.
fn sheet_alone(projected: &SchematicDocument, on_sheet: impl Fn(u64) -> bool) -> SchematicDocument {
    let mut alone = projected.clone();
    alone.components.retain(|object| on_sheet(object.id));
    alone.wires.retain(|object| on_sheet(object.id));
    alone.junctions.retain(|object| on_sheet(object.id));
    alone.buses.retain(|object| on_sheet(object.id));
    alone.bus_taps.retain(|object| on_sheet(object.id));
    alone.net_labels.retain(|object| on_sheet(object.id));
    alone
        .connections
        .retain(|record| on_sheet(record.wire_id) && on_sheet(record.component_id));
    alone
}

/// Each sheet's nets, as its own drawing makes them.
///
/// A net name joins every sheet that carries it, as the deck reads them:
/// copying a named bus from one sheet to the other joins its nets there. So
/// a sheet's nets are read from its own drawing alone, and an edit on the
/// other sheet can change them only by changing this sheet's objects. While
/// no net reaches both sheets, the deck's own nets are each sheet's already.
fn sheet_nets(bench: &Bench, projected: &SchematicDocument) -> [BTreeSet<BTreeSet<Member>>; 2] {
    let sheet_of = |member: &Member| match member {
        Member::Wire(id) | Member::Pin(id, _) => bench.sheet_of(*id),
    };
    let nets = nets_by_member(projected);
    let shared = nets.iter().any(|net| {
        let mut sheets = net.iter().map(sheet_of);
        let first = sheets.next();
        sheets.any(|sheet| Some(sheet) != first)
    });
    if shared {
        return [0, 1].map(|sheet| {
            nets_by_member(&sheet_alone(projected, |id| bench.sheet_of(id) == sheet))
        });
    }
    let mut by_sheet = [BTreeSet::new(), BTreeSet::new()];
    for net in nets {
        if let Some(member) = net.first() {
            by_sheet[sheet_of(member)].insert(net);
        }
    }
    by_sheet
}

/// The nets `document` makes, each as the wires and pins it joins.
fn nets_by_member(document: &SchematicDocument) -> BTreeSet<BTreeSet<Member>> {
    let extracted = rspice_design::connectivity::extract(document, |_| None, |_| None);
    let mut nets = std::collections::BTreeMap::<String, BTreeSet<Member>>::new();
    for wire in &document.wires {
        let name = extracted
            .net_of_wire(wire.id)
            .map_or_else(|| format!("wire {}", wire.id), |net| net.spice_name());
        nets.entry(name).or_default().insert(Member::Wire(wire.id));
    }
    for terminal in &extracted.terminals {
        nets.entry(terminal.net_name.clone())
            .or_default()
            .insert(Member::Pin(terminal.component_id, terminal.pin.clone()));
    }
    nets.into_values().collect()
}

/// Everything an undo has to put back.
#[derive(Debug, Clone, PartialEq)]
struct World {
    active: usize,
    sheets: [Sheet; 2],
}

impl World {
    fn read(bench: &Bench, projected: &SchematicDocument) -> Self {
        let document = bench.state().model.schematic.document();
        let [first, second] = sheet_nets(bench, projected);
        let sheet =
            |index: usize, nets| Sheet::read(document, |id| bench.sheet_of(id) == index, nets);
        Self {
            active: bench.active_sheet(),
            sheets: [sheet(0, first), sheet(1, second)],
        }
    }
}

/// The invariants that hold of any one drawing, whatever led to it.
fn check_drawing(bench: &Bench, projected: &SchematicDocument) -> Result<(), String> {
    for wire in &bench.state().model.schematic.document().wires {
        if wire.points.len() < 2 {
            return Err(format!(
                "doubled-back: wire {} has {:?}",
                wire.id, wire.points
            ));
        }
        for pair in wire.points.windows(2) {
            if pair[0] == pair[1] {
                return Err(format!(
                    "doubled-back: wire {} has a zero-length segment at {:?}: {:?}",
                    wire.id, pair[0], wire.points
                ));
            }
        }
        for corner in wire.points.windows(3) {
            let (a, b, c) = (corner[0], corner[1], corner[2]);
            let (ux, uy) = (i64::from(b.x - a.x), i64::from(b.y - a.y));
            let (vx, vy) = (i64::from(c.x - b.x), i64::from(c.y - b.y));
            if ux * vy == uy * vx && ux * vx + uy * vy < 0 {
                return Err(format!(
                    "doubled-back: wire {} reverses at {b:?}: {:?}",
                    wire.id, wire.points
                ));
            }
        }
    }
    check_dots(projected)
}

/// The conductor ends at one point: wire ends with a vertex there, wires
/// running through it, and pins on it.
struct Ends {
    vertex_ends: usize,
    interiors: usize,
    on_pins: usize,
    /// Wire interiors cross there: runs through it in two directions or
    /// more, one wire's or several, with no vertex on it.
    crossing: bool,
}

impl Ends {
    fn count(&self) -> usize {
        self.vertex_ends + 2 * self.interiors + self.on_pins
    }
}

/// The conductor ends at `point`. A crossing is judged as the junction rule
/// judges one, by the directions the runs through it take, so a wire that
/// crosses itself crosses.
fn ends_at(document: &SchematicDocument, pins: &[Point], point: Point) -> Ends {
    let mut vertex_ends = 0;
    let mut interiors = 0;
    let mut directions = BTreeSet::new();
    for wire in &document.wires {
        let last = wire.points.len().saturating_sub(1);
        let at_vertex = wire
            .points
            .iter()
            .enumerate()
            .filter(|(_, vertex)| **vertex == point)
            .map(|(index, _)| if index == 0 || index == last { 1 } else { 2 })
            .sum::<usize>();
        if at_vertex > 0 {
            vertex_ends += at_vertex;
            continue;
        }
        let mut through = false;
        for segment in wire
            .segments()
            .filter(|segment| segment.contains_point(point))
        {
            through = true;
            let (dx, dy) = (
                i64::from(segment.end.x) - i64::from(segment.start.x),
                i64::from(segment.end.y) - i64::from(segment.start.y),
            );
            let mut divisor = (dx.abs(), dy.abs());
            while divisor.1 != 0 {
                divisor = (divisor.1, divisor.0 % divisor.1);
            }
            let sign = if dx < 0 || (dx == 0 && dy < 0) { -1 } else { 1 };
            directions.insert((sign * dx / divisor.0, sign * dy / divisor.0));
        }
        interiors += usize::from(through);
    }
    Ends {
        vertex_ends,
        interiors,
        on_pins: pins.iter().filter(|pin| **pin == point).count(),
        crossing: vertex_ends == 0 && directions.len() >= 2,
    }
}

/// The painted dots against the junction rule and the netlister, on the
/// design a run reads.
fn check_dots(projected: &SchematicDocument) -> Result<(), String> {
    let key = |point: Point| (point.x, point.y);
    let painted = projected
        .junctions
        .iter()
        .map(|junction| key(junction.pos))
        .collect::<BTreeSet<_>>();
    if painted.len() != projected.junctions.len() {
        return Err(format!(
            "dots: two dots on one point among {:?}",
            projected.junctions
        ));
    }
    let rule = JunctionRule::for_document(projected)
        .points(projected)
        .into_iter()
        .map(key)
        .collect::<BTreeSet<_>>();
    if rule != painted {
        return Err(format!(
            "dots: painted {:?} but the junction rule marks {:?}",
            painted.difference(&rule).collect::<Vec<_>>(),
            rule.difference(&painted).collect::<Vec<_>>()
        ));
    }
    let pins = rspice_design::schematic::junction_edit::placed_pins(projected);
    let extracted = rspice_design::connectivity::extract(projected, |_| None, |_| None);
    for &(x, y) in &painted {
        let dot = p(x, y);
        if ends_at(projected, &pins, dot).count() < 3 {
            return Err(format!(
                "dots: the dot at {dot:?} marks fewer than three conductor ends"
            ));
        }
        let Some(net) = extracted.net_at(dot) else {
            return Err(format!("dots: the dot at {dot:?} is on no net"));
        };
        for wire in projected
            .wires
            .iter()
            .filter(|wire| wire.contains_point(dot))
        {
            if extracted.net_of_wire(wire.id).map(|net| net.id) != Some(net.id) {
                return Err(format!(
                    "dots: the dot at {dot:?} does not join wire {} in the netlist",
                    wire.id
                ));
            }
        }
    }
    let candidates = projected
        .wires
        .iter()
        .flat_map(|wire| wire.points.iter().copied())
        .chain(pins.iter().copied())
        .map(key)
        .collect::<BTreeSet<_>>();
    for (x, y) in candidates {
        let point = p(x, y);
        let ends = ends_at(projected, &pins, point);
        if !ends.crossing && ends.count() >= 3 && !painted.contains(&(x, y)) {
            return Err(format!(
                "dots: the netlister joins {} conductor ends at {point:?} and no dot is painted",
                ends.count()
            ));
        }
    }
    Ok(())
}

/// The parts `step` moves or turns with their connections kept; `None` for
/// any other edit, and for one that also places a label, a bus or a tap.
fn parts_carried(step: &Step) -> Option<BTreeSet<u64>> {
    let picks = match step {
        Step::Drag(part, _) => return Some(BTreeSet::from([*part])),
        Step::Move(picks, _, false) | Step::Transform(picks, _) => picks,
        _ => return None,
    };
    let mut parts = BTreeSet::new();
    for pick in picks {
        match pick {
            Pick::Part(id) => {
                parts.insert(*id);
            }
            Pick::Wire(_) => {}
            Pick::Bus(_) | Pick::Tap(_) | Pick::Label(_) => return None,
        }
    }
    (!parts.is_empty()).then_some(parts)
}

/// Every net that joined two pins or more before `step` is still one net
/// after it, and no two of them are. A part turned in place may trade nets
/// between its own pins, so those are told apart by their part alone.
fn check_nets_kept(before: &Sheet, after: &Sheet, step: &Step) -> Result<(), String> {
    let Some(carried) = parts_carried(step) else {
        return Ok(());
    };
    let turned = matches!(step, Step::Transform(..));
    let pins = |sheet: &Sheet| {
        let nets = sheet.nets.iter().map(|net| {
            net.iter()
                .filter_map(|member| match member {
                    Member::Pin(part, _) if turned && carried.contains(part) => {
                        Some((*part, String::new()))
                    }
                    Member::Pin(part, pin) => Some((*part, pin.clone())),
                    Member::Wire(_) => None,
                })
                .collect::<BTreeSet<_>>()
        });
        nets.filter(|net| !net.is_empty()).collect::<Vec<_>>()
    };
    let (stood, now) = (pins(before), pins(after));
    let joins = |net: &&BTreeSet<(u64, String)>| net.len() > 1;
    let loose = stood
        .iter()
        .filter(|net| net.len() == 1)
        .flatten()
        .filter(|(part, _)| carried.contains(part))
        .collect::<BTreeSet<_>>();
    let fixed = |net: &BTreeSet<(u64, String)>| {
        let fixed = net.iter().filter(|(_, pin)| !pin.is_empty());
        fixed.cloned().collect::<BTreeSet<_>>()
    };
    for net in stood.iter().filter(joins).map(fixed) {
        let pieces = now
            .iter()
            .filter(|piece| !piece.is_disjoint(&net))
            .collect::<Vec<_>>();
        let in_series = pieces
            .iter()
            .any(|piece| piece.iter().any(|pin| loose.contains(pin)));
        if pieces.len() > 1 && !in_series {
            return Err(format!("nets: a move parted {net:?} into {pieces:?}"));
        }
    }
    for net in &now {
        let net = fixed(net);
        let from = stood
            .iter()
            .filter(joins)
            .filter(|stood| !fixed(stood).is_disjoint(&net))
            .collect::<Vec<_>>();
        if from.len() > 1 {
            return Err(format!("nets: a move joined {from:?}"));
        }
    }
    Ok(())
}

/// Why a sequence failed: the step and what broke.
#[derive(Debug, Clone)]
struct Failure {
    step: usize,
    message: String,
}

impl Failure {
    fn kind(&self) -> &str {
        self.message.split(':').next().unwrap_or_default()
    }
}

/// The undo model: what each undo and redo must put back, and the sheet
/// its edit was made on, which it shows.
#[derive(Default)]
struct History {
    undo: Vec<(World, usize)>,
    redo: Vec<(World, usize)>,
}

/// The open sheet's wires and dots, with the other sheet's left out.
fn open_sheet_conductors(bench: &Bench) -> SchematicDocument {
    let document = bench.state().model.schematic.document();
    let active = bench.active_sheet();
    SchematicDocument {
        wires: document
            .wires
            .iter()
            .filter(|wire| bench.sheet_of(wire.id) == active)
            .cloned()
            .collect(),
        junctions: document
            .junctions
            .iter()
            .filter(|junction| bench.sheet_of(junction.id) == active)
            .cloned()
            .collect(),
        grid_size: document.grid_size,
        ..SchematicDocument::default()
    }
}

/// Whether `clipboard` pasted at `at` onto `sheet`, one sheet's wires and
/// dots, lands while it holds dots alone; `None` while it holds anything
/// else.
fn dot_paste_lands(sheet: SchematicDocument, clipboard: &ClipboardData, at: Point) -> Option<bool> {
    let dots_alone = !clipboard.junctions.is_empty()
        && clipboard.components.is_empty()
        && clipboard.wires.is_empty()
        && clipboard.buses.is_empty()
        && clipboard.bus_taps.is_empty()
        && clipboard.net_labels.is_empty()
        && clipboard.design_notes.is_empty()
        && clipboard.documentation_shapes.is_empty()
        && clipboard.probes.is_empty();
    if !dots_alone {
        return None;
    }
    let at = rspice_app_design::workbench::app::dialogs::selection::commands::floating::on_grid(
        at,
        sheet.grid_size,
    );
    let mut sheet = Schematic::from_document(sheet);
    Some(matches!(
        sheet.paste_at(clipboard, at, |_| false),
        Ok(Some(edit)) if edit.value.has_content()
    ))
}

/// Make `step` and check every invariant against the world it found.
fn step_and_check(
    bench: &mut Bench,
    history: &mut History,
    before: &World,
    step: &Step,
) -> Result<World, String> {
    // A paste is judged on the open sheet as it stood, against the
    // clipboard the step pasted: a dot paste copies its dot first.
    let paste = match step {
        Step::Paste(at) => Some(*at),
        Step::PasteDot(dot, at) => dot_on_active_sheet(bench, *dot).map(|_| *at),
        _ => None,
    }
    .map(|at| (at, open_sheet_conductors(bench)));
    let made = catch_unwind(AssertUnwindSafe(|| apply(bench, step)));
    if let Err(panic) = made {
        let message = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
            .unwrap_or_default();
        return Err(format!("panic: {message}"));
    }
    if let Some((at, sheet)) = paste
        && let Some(lands) = dot_paste_lands(sheet, &bench.state().design.schematic_clipboard, at)
    {
        let pasted = bench
            .state()
            .prompt_text()
            .is_some_and(|prompt| prompt.starts_with("Pasted"));
        if pasted != lands {
            return Err(format!(
                "dot paste: a dot pasted alone {} where the open sheet's own wires and dots {}\n{}",
                if pasted { "landed" } else { "was refused" },
                if lands {
                    "take it"
                } else {
                    "give it nowhere to go"
                },
                bench.describe()
            ));
        }
    }
    let projected = bench.projected();
    let after = World::read(bench, &projected);
    check_drawing(bench, &projected)?;
    if step.edits_a_sheet() {
        let other = 1 - before.active;
        if after.sheets[other] != before.sheets[other] {
            return Err(format!(
                "isolation: an edit on sheet {} changed sheet {other}\nbefore {:?}\nafter  {:?}",
                before.active, before.sheets[other], after.sheets[other]
            ));
        }
    }
    check_nets_kept(
        &before.sheets[before.active],
        &after.sheets[before.active],
        step,
    )?;
    // What undo or redo of an edit leaves: the world on one side of it,
    // shown on the sheet it was made on.
    let shown = |world: &World, sheet: usize| World {
        active: sheet,
        sheets: world.sheets.clone(),
    };
    match step {
        Step::Sheet if after.sheets != before.sheets || after.active == before.active => {
            return Err(format!(
                "navigation: opening the other sheet did more than open it\nbefore {before:?}\nafter  {after:?}"
            ));
        }
        Step::Sheet => {}
        Step::Undo => match history.undo.pop() {
            Some((world, sheet)) if after != shown(&world, sheet) => {
                let expected = shown(&world, sheet);
                return Err(format!(
                    "undo: the world after undo differs from before the edit, on its sheet\nexpected {expected:?}\nfound    {after:?}"
                ));
            }
            Some((_, sheet)) => history.redo.push((before.clone(), sheet)),
            None if after != *before => {
                return Err(format!(
                    "undo: with nothing to undo, undo changed the world\nbefore {before:?}\nafter  {after:?}"
                ));
            }
            None => {}
        },
        Step::Redo => match history.redo.pop() {
            Some((world, sheet)) if after != shown(&world, sheet) => {
                let expected = shown(&world, sheet);
                return Err(format!(
                    "undo: the world after redo differs from after the edit, on its sheet\nexpected {expected:?}\nfound    {after:?}"
                ));
            }
            Some((_, sheet)) => history.undo.push((before.clone(), sheet)),
            None if after != *before => {
                return Err(format!(
                    "undo: with nothing to redo, redo changed the world\nbefore {before:?}\nafter  {after:?}"
                ));
            }
            None => {}
        },
        _ if after != *before => {
            history.undo.push((before.clone(), before.active));
            history.redo.clear();
        }
        _ => {}
    }
    Ok(after)
}

/// Which drawing a sequence starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Drawing {
    /// Parts and wires alone, the drawing the first regressions were found
    /// on: their object numbers count from it.
    Wiring,
    /// The wiring, and on it a bus tapped onto two wires, two net labels
    /// and a probe flag, which the property test starts from.
    Annotated,
}

/// The fixture: each sheet draws the same objects at the same coordinates —
/// a T, an unmarked crossing and an L, and annotated, a bus above them
/// tapped onto the T's top wire and onto the L's corner, labels on the
/// crossing wire and at the T's foot, and a probe at the crossing wire's
/// end — and neither history holds a step. Each sheet names its own nets.
fn fixture(drawing: Drawing) -> (Bench, AppState) {
    let mut bench = Bench::new(&[]);
    for sheet in 0..2 {
        bench.activate_sheet(sheet);
        bench.place(ComponentType::Resistor, p(100, 100), Rotation::R0);
        bench.place(ComponentType::Resistor, p(300, 100), Rotation::R0);
        bench.place(ComponentType::Resistor, p(200, 240), Rotation::R90);
        bench.place(ComponentType::Resistor, p(100, 180), Rotation::R0);
        bench.draw_wire(&[p(120, 100), p(280, 100)]);
        bench.draw_wire(&[p(200, 100), p(200, 220)]);
        bench.draw_wire(&[p(120, 180), p(280, 180)]);
        bench.draw_wire(&[p(320, 100), p(360, 160)]);
    }
    if drawing == Drawing::Annotated {
        for sheet in 0..2 {
            bench.activate_sheet(sheet);
            let name = sheet_name(sheet, "D", 0);
            let bus = bench.draw_bus(&[p(120, 40), p(380, 40)], &format!("{name}[3:0]"));
            let taps = [
                bench.place_tap(bus, p(160, 40), p(160, 100), &format!("{name}[1]")),
                bench.place_tap(bus, p(360, 40), p(360, 100), &format!("{name}[2]")),
            ];
            let labels = [
                bench.place_label(p(240, 180), &sheet_name(sheet, "X", 0)),
                bench.place_label(p(200, 220), &sheet_name(sheet, "Y", 0)),
            ];
            let probe = bench.place_probe(p(280, 180));
            assert!(
                bus != 0 && !taps.contains(&0) && !labels.contains(&0) && probe != 0,
                "the annotated fixture is incomplete\n{}",
                bench.describe()
            );
        }
    }
    bench.activate_sheet(0);
    bench.forget_history();
    let state = bench.state().clone();
    (bench, state)
}

/// Replay `steps` from the wiring fixture, as a regression test pins a
/// sequence the property test reported; the first failure, if any.
pub(super) fn replay(steps: &[Step]) -> Result<(), String> {
    replay_on(Drawing::Wiring, steps)
}

/// Replay `steps` from `drawing`; the first failure, if any.
pub(super) fn replay_on(drawing: Drawing, steps: &[Step]) -> Result<(), String> {
    let (mut bench, fixture) = fixture(drawing);
    run(&mut bench, &fixture, steps).map_err(|failure| {
        format!(
            "step {} `{}`: {}",
            failure.step,
            steps[failure.step].rust(),
            failure.message
        )
    })
}

fn run(bench: &mut Bench, fixture: &AppState, steps: &[Step]) -> Result<(), Failure> {
    *bench.state_mut() = fixture.clone();
    let mut history = History::default();
    let mut world = World::read(bench, &bench.projected());
    for (index, step) in steps.iter().enumerate() {
        world = step_and_check(bench, &mut history, &world, step).map_err(|message| Failure {
            step: index,
            message,
        })?;
    }
    Ok(())
}

/// Generate and check one seeded sequence; on failure, the steps up to the
/// failing one and the failure.
fn explore(bench: &mut Bench, fixture: &AppState, seed: u64) -> Result<(), (Vec<Step>, Failure)> {
    *bench.state_mut() = fixture.clone();
    let mut rng = Rng::new(seed);
    let mut history = History::default();
    let mut world = World::read(bench, &bench.projected());
    let mut steps = Vec::new();
    for index in 0..STEPS {
        let step = generate(bench, &mut rng);
        steps.push(step.clone());
        match step_and_check(bench, &mut history, &world, &step) {
            Ok(next) => world = next,
            Err(message) => {
                return Err((
                    steps,
                    Failure {
                        step: index,
                        message,
                    },
                ));
            }
        }
    }
    Ok(())
}

/// The fewest of `steps` that still fail the way `failure` did.
fn shrink(
    bench: &mut Bench,
    fixture: &AppState,
    mut steps: Vec<Step>,
    mut failure: Failure,
) -> (Vec<Step>, Failure) {
    loop {
        let mut shrunk = false;
        for index in (0..steps.len()).rev() {
            let mut candidate = steps.clone();
            candidate.remove(index);
            if let Err(found) = run(bench, fixture, &candidate)
                && found.kind() == failure.kind()
            {
                candidate.truncate(found.step + 1);
                steps = candidate;
                failure = found;
                shrunk = true;
                break;
            }
        }
        if !shrunk {
            return (steps, failure);
        }
    }
}

/// Check every seed; report each different way of failing once, shrunk.
fn check_sequences(seeds: std::ops::Range<u64>) {
    let (mut bench, fixture) = fixture(Drawing::Annotated);
    let mut seen = BTreeSet::new();
    let mut reports = Vec::new();
    for seed in seeds {
        let Err((steps, failure)) = explore(&mut bench, &fixture, seed) else {
            continue;
        };
        // The invariant and the words of its finding before any coordinate.
        let signature = failure
            .message
            .split(|character: char| character.is_ascii_digit() || character == '\n')
            .next()
            .unwrap_or_default()
            .to_owned();
        if !seen.insert(signature) {
            continue;
        }
        let (steps, failure) = shrink(&mut bench, &fixture, steps, failure);
        let mut report = format!(
            "seed {seed}: {} at step {} of the shrunk sequence\nsteps:\n",
            failure.kind(),
            failure.step
        );
        for step in &steps {
            let _ = writeln!(report, "    {},", step.rust());
        }
        let _ = write!(report, "{}", failure.message);
        reports.push(report);
    }
    assert!(reports.is_empty(), "{}", reports.join("\n\n"));
}

#[test]
fn random_edit_sequences_keep_sheets_dots_undo_and_wires_sound() {
    check_sequences(0..DEFAULT_SEQUENCES);
}

#[test]
#[ignore = "eight thousand sequences take minutes; run on demand"]
fn eight_thousand_random_edit_sequences() {
    check_sequences(0..8_000);
}
