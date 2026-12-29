//! Moving placed parts to another sheet of their drawing.
//!
//! A sheet is a set of objects, and nothing drawn reaches from one to the
//! next: a net goes on to another sheet by its name. So where a move parts a
//! net, each side of it gets an off-sheet connector of the net's name, and a
//! net that is one everywhere, ground or a supply rail, gets its own symbol.
//!
//! The wires that join only parts that move go with them, and so do the
//! names and dots on them. Every other wire stays, up to where it met what
//! moved.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use rspice_design_model::Point;
use rspice_design_model::design_management::CrossSheetPortDirection;

use super::{
    component::Component,
    component_edit::{self, ComponentPlacement},
    component_type::ComponentType,
    document::SchematicDocument,
    ground_glyph::GroundGlyph,
    ground_names::is_ground_reference,
    hierarchy::{
        HierarchyExtractionTerminal, auto_net_name, inferred_direction, inferred_port_name,
        point_on_segment, unique_port_name,
    },
    identity::SchematicIdentity,
    label_side::{
        LabelGround, away_from, covers_nothing_on, free_side_at, placed_label_sides, stand_labels,
    },
    net_label::{
        Junction, NetLabel, NetLabelDrawing, NetLabelKind, NetLabelSide, SupplyDirection,
        SupplyGlyph,
    },
    port::PortDirection,
    rotation::Rotation,
    wire::Wire,
};
use crate::connectivity::display_net_name;
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::symbol::SYMBOL_TERMINAL_GRID;

/// The least of a wire that stays before the flag on its end.
const SHORTEST_LEAD: i32 = 2 * SYMBOL_TERMINAL_GRID;
/// What a flag's name is lengthened by where room is made for it and for the
/// page it letters behind it.
const PAGE_ROOM: &str = " p2 B3";

/// Which parts move, and what the drawing's nets are before they do.
pub struct SheetMoveSource<'a> {
    pub selected: &'a HashSet<u64>,
    /// Every pin of every part on the sheet they leave.
    pub pins: &'a [HierarchyExtractionTerminal],
    /// The net at each place of that sheet.
    pub point_to_net: &'a HashMap<Point, String>,
    /// Every name the design gives a net, in lower case.
    pub names_in_use: &'a HashSet<String>,
    /// Whether an object is drawn on the sheet they leave.
    pub on_source: &'a dyn Fn(u64) -> bool,
    /// Whether an object is drawn on the sheet they go to.
    pub on_destination: &'a dyn Fn(u64) -> bool,
}

/// What a move to another sheet made of a drawing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SheetMove {
    /// Every object that is on the sheet the parts went to because of it.
    pub moved: BTreeSet<u64>,
    /// The objects it drew on the sheet they left.
    pub drawn_on_source: BTreeSet<u64>,
    /// How many nets off-sheet connectors carry from one sheet to the other.
    pub nets_connected: usize,
}

/// Why parts cannot move to another sheet. Each names the part and its pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SheetMoveError {
    /// The pin is on a bus, which no connector carries.
    PinOnBus { part: String, pin: String },
    /// The pin's net has a name no label can write.
    NetName {
        part: String,
        pin: String,
        net: String,
    },
}

impl std::fmt::Display for SheetMoveError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PinOnBus { part, pin } => write!(
                formatter,
                "Pin {pin} of {part} is on a bus, and an off-sheet connector carries one net. \
                 Nothing was moved."
            ),
            Self::NetName { part, pin, net } => write!(
                formatter,
                "The net '{net}' on pin {pin} of {part} has a name that no off-sheet connector \
                 can carry. Nothing was moved."
            ),
        }
    }
}

impl std::error::Error for SheetMoveError {}

/// Move the parts `source` names, and what goes with them, in `document`.
/// The document is left half changed on an error, so the caller edits a copy.
pub(super) fn move_to_sheet<'s>(
    document: &mut SchematicDocument,
    identity: &mut SchematicIdentity,
    source: &SheetMoveSource<'_>,
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> Result<SheetMove, SheetMoveError> {
    let nets = parted_nets(document, source)?;
    let mut edit = Edit {
        document,
        identity,
        result: SheetMove {
            moved: source.selected.iter().copied().collect(),
            ..SheetMove::default()
        },
        fates: HashMap::new(),
        connectors: Vec::new(),
        open_ends: Vec::new(),
        symbols: Vec::new(),
    };
    let mut names_in_use = source.names_in_use.clone();
    for (name, pins) in &nets {
        let net = Net::read(edit.document, source, name, pins);
        edit.part(source, &net, &mut names_in_use)?;
    }
    edit.redraw_wires();
    edit.stand_symbols(source);
    edit.draw_back_open_wires(source, &symbol);
    edit.stand_connectors(source, &symbol);
    Ok(edit.result)
}

/// The pins of the parts that move by the net each is on, sorted.
fn parted_nets<'a>(
    document: &SchematicDocument,
    source: &'a SheetMoveSource<'_>,
) -> Result<BTreeMap<&'a str, Vec<&'a HierarchyExtractionTerminal>>, SheetMoveError> {
    let mut nets = BTreeMap::<&str, Vec<_>>::new();
    for pin in source.pins {
        if !source.selected.contains(&pin.component_id) {
            continue;
        }
        let on_bus = (document.buses.iter())
            .filter(|bus| (source.on_source)(bus.id))
            .flat_map(|bus| bus.points.windows(2))
            .any(|run| point_on_segment(pin.point, run[0], run[1]));
        if on_bus {
            return Err(SheetMoveError::PinOnBus {
                part: part_name(document, pin.component_id),
                pin: pin.terminal_name.clone(),
            });
        }
        // A pin without a net has nothing to part.
        if let Some(net) = source.point_to_net.get(&pin.point) {
            nets.entry(net).or_default().push(pin);
        }
    }
    for pins in nets.values_mut() {
        pins.sort_by(|a, b| {
            (a.component_id, &a.terminal_name).cmp(&(b.component_id, &b.terminal_name))
        });
    }
    Ok(nets)
}

fn part_name(document: &SchematicDocument, id: u64) -> String {
    (document.components.iter())
        .find(|part| part.id == id)
        .map_or_else(|| id.to_string(), |part| part.name.clone())
}

/// What becomes of one run of a wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    Stays,
    Moves,
    /// A lead from a ground or a rail to a part that moved, of no use now.
    Goes,
}

/// A stretch of one wire between two places where something meets it.
#[derive(Debug, Clone, Copy)]
struct Run {
    wire: u64,
    a: Point,
    b: Point,
}

impl Run {
    fn other(&self, end: Point) -> Point {
        if self.a == end { self.b } else { self.a }
    }
}

/// One net as the sheet draws it before the move.
struct Net<'a> {
    name: &'a str,
    pins: &'a [&'a HierarchyExtractionTerminal],
    /// In order along each wire.
    runs: Vec<Run>,
    at: HashMap<Point, Vec<usize>>,
    /// Where a pin of a part that moves stands.
    moving: HashSet<Point>,
    /// Where a pin of a part that stays, or a bus tap, stands. A ground
    /// symbol is no such part: it says which net this is, as a label does.
    staying: HashSet<Point>,
    /// The ground symbols that are not among the parts that move.
    grounds: Vec<(u64, Point)>,
}

impl<'a> Net<'a> {
    fn read(
        document: &SchematicDocument,
        source: &SheetMoveSource<'_>,
        name: &'a str,
        pins: &'a [&'a HierarchyExtractionTerminal],
    ) -> Self {
        let on_net = |point: &Point| {
            source
                .point_to_net
                .get(point)
                .is_some_and(|net| net == name)
        };
        let is_ground = |id: u64| {
            (document.components.iter())
                .any(|part| part.id == id && part.kind == ComponentType::Ground)
        };
        let mut staying = HashSet::new();
        let mut grounds = Vec::new();
        for pin in source.pins {
            if source.selected.contains(&pin.component_id) || !on_net(&pin.point) {
                continue;
            }
            if is_ground(pin.component_id) {
                grounds.push((pin.component_id, pin.point));
            } else {
                staying.insert(pin.point);
            }
        }
        staying.extend(
            (document.bus_taps.iter())
                .filter(|tap| (source.on_source)(tap.id) && on_net(&tap.connection_point))
                .map(|tap| tap.connection_point),
        );
        let moving: HashSet<Point> = pins.iter().map(|pin| pin.point).collect();

        let wires = (document.wires.iter())
            .filter(|wire| (source.on_source)(wire.id) && wire.points.iter().any(on_net))
            .collect::<Vec<_>>();
        let mut stops: HashSet<Point> = moving.union(&staying).copied().collect();
        stops.extend(grounds.iter().map(|(_, point)| *point));
        stops.extend(wires.iter().flat_map(|wire| wire.points.iter().copied()));
        let here =
            |id: u64, point: Point| ((source.on_source)(id) && on_net(&point)).then_some(point);
        stops.extend((document.junctions.iter()).filter_map(|dot| here(dot.id, dot.pos)));
        stops.extend((document.net_labels.iter()).filter_map(|label| here(label.id, label.pos)));
        // A probe can stand between two places the net map names.
        stops.extend(
            (document.probes.iter())
                .filter(|probe| (source.on_source)(probe.id))
                .map(|probe| probe.position)
                .filter(|at| on_net(at) || wires.iter().any(|wire| wire.contains_point(*at))),
        );

        let mut runs = Vec::new();
        for wire in wires {
            for pair in wire.points.windows(2) {
                let mut along = (stops.iter().copied())
                    .filter(|stop| point_on_segment(*stop, pair[0], pair[1]))
                    .collect::<Vec<_>>();
                along.sort_by_key(|stop| {
                    (i64::from(stop.x) - i64::from(pair[0].x)).abs()
                        + (i64::from(stop.y) - i64::from(pair[0].y)).abs()
                });
                runs.extend(
                    (along.windows(2))
                        .filter(|ends| ends[0] != ends[1])
                        .map(|ends| Run {
                            wire: wire.id,
                            a: ends[0],
                            b: ends[1],
                        }),
                );
            }
        }
        let mut at = HashMap::<Point, Vec<usize>>::new();
        for (index, run) in runs.iter().enumerate() {
            at.entry(run.a).or_default().push(index);
            at.entry(run.b).or_default().push(index);
        }
        Self {
            name,
            pins,
            runs,
            at,
            moving,
            staying,
            grounds,
        }
    }

    fn is_ground(&self) -> bool {
        self.name == "0"
    }

    /// The places and runs joined to `from` by the runs `takes` allows,
    /// going on through every place `passes` allows.
    fn joined(
        &self,
        from: Point,
        takes: impl Fn(usize) -> bool,
        passes: impl Fn(Point) -> bool,
    ) -> Piece {
        let mut piece = Piece {
            points: HashSet::from([from]),
            runs: BTreeSet::new(),
        };
        let mut queue = VecDeque::from([from]);
        while let Some(point) = queue.pop_front() {
            if point != from && !passes(point) {
                continue;
            }
            for &run in self.at.get(&point).into_iter().flatten() {
                if takes(run) && piece.runs.insert(run) {
                    let next = self.runs[run].other(point);
                    if piece.points.insert(next) {
                        queue.push_back(next);
                    }
                }
            }
        }
        piece
    }

    /// Where the parts that move have pins, each once, in their own order.
    fn moving_in_order(&self) -> impl Iterator<Item = Point> + '_ {
        let mut seen = HashSet::new();
        (self.pins.iter())
            .map(|pin| pin.point)
            .filter(move |point| seen.insert(*point))
    }

    /// The runs that go with the parts that move: every one of an island no
    /// part that stays is on, and elsewhere the ones between two parts that
    /// move and the ends that only hang from those.
    fn moving_runs(&self) -> HashSet<usize> {
        let mut moves = HashSet::new();
        let mut seen = HashSet::new();
        for pin in self.moving_in_order() {
            if seen.contains(&pin) {
                continue;
            }
            let island = self.joined(pin, |_| true, |_| true);
            seen.extend(island.points.iter().copied());
            if island.points.is_disjoint(&self.staying) {
                moves.extend(island.runs);
                continue;
            }
            let between = self.runs_between_moving(&island);
            let mut met: HashSet<Point> = (self.moving.intersection(&island.points))
                .copied()
                .collect();
            met.extend(between.iter().flat_map(|run| {
                let run = &self.runs[*run];
                [run.a, run.b]
            }));
            let rest = |run: usize| !between.contains(&run);
            for &point in &met {
                for &first in self.at.get(&point).into_iter().flatten() {
                    if !rest(first) {
                        continue;
                    }
                    let next = self.runs[first].other(point);
                    let hanging = if met.contains(&next) {
                        Piece {
                            points: HashSet::from([point, next]),
                            runs: BTreeSet::from([first]),
                        }
                    } else {
                        self.joined(next, rest, |at| !met.contains(&at))
                    };
                    if hanging.points.is_disjoint(&self.staying) {
                        moves.extend(hanging.runs);
                    }
                }
            }
            moves.extend(between);
        }
        moves
    }

    /// The runs of `island` that join parts that move without passing a pin
    /// that stays.
    fn runs_between_moving(&self, island: &Piece) -> BTreeSet<usize> {
        let free = |run: usize| {
            let run = &self.runs[run];
            !self.staying.contains(&run.a) && !self.staying.contains(&run.b)
        };
        let mut between = BTreeSet::new();
        let mut seen = HashSet::new();
        for pin in self.moving_in_order() {
            if !island.points.contains(&pin) || self.staying.contains(&pin) || seen.contains(&pin) {
                continue;
            }
            let mut piece = self.joined(pin, free, |_| true);
            seen.extend(piece.points.iter().copied());
            if self.moving.intersection(&piece.points).count() < 2 {
                continue;
            }
            // What ends at no part that moves is not between two of them.
            loop {
                let ends = |point: Point| {
                    let runs = self.at.get(&point).into_iter().flatten();
                    !self.moving.contains(&point)
                        && runs.filter(|run| piece.runs.contains(run)).count() == 1
                };
                let loose = (piece.runs.iter().copied())
                    .filter(|run| ends(self.runs[*run].a) || ends(self.runs[*run].b))
                    .collect::<Vec<_>>();
                if loose.is_empty() {
                    break;
                }
                for run in loose {
                    piece.runs.remove(&run);
                }
            }
            between.extend(piece.runs);
        }
        between
    }
}

/// Places of a net and the runs that join them.
struct Piece {
    points: HashSet<Point>,
    runs: BTreeSet<usize>,
}

/// A symbol to stand on a net that is one everywhere.
struct SymbolAt {
    at: Point,
    moves: bool,
    kind: SymbolKind,
}

#[derive(Clone)]
enum SymbolKind {
    Ground(GroundGlyph),
    Supply { name: String, glyph: SupplyGlyph },
}

struct Edit<'d> {
    document: &'d mut SchematicDocument,
    identity: &'d mut SchematicIdentity,
    result: SheetMove,
    /// The runs of each wire on a net the move reads, in order along it.
    fates: HashMap<u64, Vec<(Run, Fate)>>,
    /// The labels this made off-sheet connectors.
    connectors: Vec<u64>,
    /// Those of them on the open end of a wire left behind.
    open_ends: Vec<u64>,
    symbols: Vec<SymbolAt>,
}

/// The open end of a wire left behind, with a connector on it.
struct OpenEnd {
    connector: u64,
    wire: u64,
    /// Whether it is where the wire's points begin.
    first: bool,
    /// One grid step back along the wire.
    back: Point,
    /// How many steps the wire can still be drawn back, and has been.
    left: i32,
    taken: i32,
}

impl Edit<'_> {
    /// Say what of `net` moves, and give both sides of it what joins them.
    fn part(
        &mut self,
        source: &SheetMoveSource<'_>,
        net: &Net<'_>,
        names_in_use: &mut HashSet<String>,
    ) -> Result<(), SheetMoveError> {
        let moving = net.moving_runs();
        let stays_at = |point: Point| {
            net.staying.contains(&point)
                || (net.at.get(&point).into_iter().flatten()).any(|run| !moving.contains(run))
        };
        let mut moves_at: HashSet<Point> = net.moving.clone();
        moves_at.extend(moving.iter().flat_map(|run| {
            let run = &net.runs[*run];
            [run.a, run.b]
        }));

        // What stands on the wires goes with them, and what stands where a
        // wire was cut stays on it.
        let goes = |point: Point| moves_at.contains(&point) && !stays_at(point);
        for (id, point) in &net.grounds {
            if goes(*point) {
                self.result.moved.insert(*id);
            }
        }
        let on_source = |id: u64| (source.on_source)(id);
        let labels = (self.document.net_labels.iter())
            .filter(|label| on_source(label.id) && goes(label.pos))
            .map(|label| label.id);
        let probes = (self.document.probes.iter())
            .filter(|probe| on_source(probe.id) && goes(probe.position))
            .map(|probe| probe.id);
        self.result.moved.extend(labels.chain(probes));
        self.part_dots(source, net, &moving, &moves_at);

        let mut moved_pieces = Vec::new();
        let mut seen = HashSet::new();
        for pin in net.moving_in_order() {
            if !seen.contains(&pin) {
                let piece = net.joined(pin, |run| moving.contains(&run), |_| true);
                seen.extend(piece.points.iter().copied());
                moved_pieces.push(piece);
            }
        }
        let mut cuts = (moves_at.iter().copied())
            .filter(|point| stays_at(*point))
            .collect::<Vec<_>>();
        cuts.sort_by_key(|point| (point.x, point.y));
        let mut left_pieces = Vec::<Piece>::new();
        for &cut in &cuts {
            if !left_pieces.iter().any(|piece| piece.points.contains(&cut)) {
                left_pieces.push(net.joined(cut, |run| !moving.contains(&run), |_| true));
            }
        }

        let mut fates = (0..net.runs.len())
            .map(|run| {
                if moving.contains(&run) {
                    Fate::Moves
                } else {
                    Fate::Stays
                }
            })
            .collect::<Vec<_>>();
        if let Some(symbol) = self.net_symbol(source, net) {
            for piece in &moved_pieces {
                if let Some(at) = first_cut(net, piece, &cuts)
                    && !self.names_everywhere(source, net, piece, true)
                {
                    self.symbols.push(SymbolAt {
                        at,
                        moves: true,
                        kind: symbol.clone(),
                    });
                }
            }
            for piece in &left_pieces {
                let named = self.names_everywhere(source, net, piece, false);
                let mut ends = cuts.iter().filter(|cut| piece.points.contains(cut));
                if !named && let Some(&at) = ends.next() {
                    self.symbols.push(SymbolAt {
                        at,
                        moves: false,
                        kind: symbol.clone(),
                    });
                }
                for &end in ends {
                    self.drop_lead(source, net, end, &mut fates);
                }
            }
        } else {
            self.connect(
                source,
                net,
                &moved_pieces,
                &left_pieces,
                &cuts,
                names_in_use,
            )?;
        }
        for (run, fate) in net.runs.iter().zip(fates) {
            self.fates.entry(run.wire).or_default().push((*run, fate));
        }
        Ok(())
    }

    /// The dots on `net`: one goes with the wires that moved, and where a
    /// wire was cut a dot stays on each side that still joins three.
    fn part_dots(
        &mut self,
        source: &SheetMoveSource<'_>,
        net: &Net<'_>,
        moving: &HashSet<usize>,
        moves_at: &HashSet<Point>,
    ) {
        let mut gone = HashSet::new();
        let mut added = Vec::new();
        for dot in &self.document.junctions {
            if !(source.on_source)(dot.id) || !moves_at.contains(&dot.pos) {
                continue;
            }
            let arms = |moved: bool| {
                (net.at.get(&dot.pos).into_iter().flatten())
                    .filter(|run| moving.contains(run) == moved)
                    .count()
            };
            let moved = arms(true) + usize::from(net.moving.contains(&dot.pos));
            let left = arms(false) + usize::from(net.staying.contains(&dot.pos));
            match (moved >= 3, left >= 3) {
                (_, false) if left == 0 => {
                    self.result.moved.insert(dot.id);
                }
                (true, false) => {
                    self.result.moved.insert(dot.id);
                }
                (true, true) => added.push(dot.pos),
                (false, true) => {}
                (false, false) => {
                    gone.insert(dot.id);
                }
            }
        }
        self.document
            .junctions
            .retain(|dot| !gone.contains(&dot.id));
        for at in added {
            let id = self.identity.allocate(self.document);
            self.document.junctions.push(Junction::new(id, at));
            self.result.moved.insert(id);
        }
    }

    /// The symbol that says `net` is ground or a rail of the whole design,
    /// drawn as the sheet draws it; `None` for a net of this drawing alone.
    fn net_symbol(&self, source: &SheetMoveSource<'_>, net: &Net<'_>) -> Option<SymbolKind> {
        if net.is_ground() {
            let grounds = (source.pins.iter())
                .filter(|pin| {
                    source
                        .point_to_net
                        .get(&pin.point)
                        .is_some_and(|at| at == "0")
                })
                .map(|pin| pin.component_id)
                .collect::<HashSet<_>>();
            let glyph = (self.document.components.iter())
                .find(|part| {
                    part.kind == ComponentType::Ground
                        && part.ground_glyph != GroundGlyph::OpenPin
                        && grounds.contains(&part.id)
                })
                .map_or(GroundGlyph::Native, |ground| ground.ground_glyph);
            return Some(SymbolKind::Ground(glyph));
        }
        let mut rails = self.labels_on(source, net).filter_map(|label| {
            let rail = label.global_declaration()?;
            let name = rail.trim_end_matches('!').to_owned();
            Some((label.kind.supply_glyph(), name))
        });
        let first = rails.next()?;
        let (glyph, name) = if first.0.is_some() {
            first
        } else {
            rails.find(|(glyph, _)| glyph.is_some()).unwrap_or(first)
        };
        let glyph = glyph.unwrap_or_else(|| SupplyGlyph::for_name(&name));
        Some(SymbolKind::Supply { name, glyph })
    }

    /// The labels on `net`, on the sheet the parts leave.
    fn labels_on<'e>(
        &'e self,
        source: &'e SheetMoveSource<'_>,
        net: &'e Net<'_>,
    ) -> impl Iterator<Item = &'e NetLabel> + 'e {
        self.document.net_labels.iter().filter(move |label| {
            (source.on_source)(label.id)
                && source
                    .point_to_net
                    .get(&label.pos)
                    .is_some_and(|at| at == net.name)
        })
    }

    /// Whether a symbol or a name on `piece` says by itself that it is `net`,
    /// which is one net everywhere.
    fn names_everywhere(
        &self,
        source: &SheetMoveSource<'_>,
        net: &Net<'_>,
        piece: &Piece,
        moved: bool,
    ) -> bool {
        let is_here = |id: u64, at: &Point| {
            piece.points.contains(at) && self.result.moved.contains(&id) == moved
        };
        let by_label = self.labels_on(source, net).any(|label| {
            is_here(label.id, &label.pos)
                && (label.global_declaration().is_some() || is_ground_reference(label.name.trim()))
        });
        let by_ground = net.is_ground()
            && source.pins.iter().any(|pin| {
                is_here(pin.component_id, &pin.point)
                    && (self.document.components.iter()).any(|part| {
                        part.id == pin.component_id && part.kind == ComponentType::Ground
                    })
            });
        by_label || by_ground
    }

    /// Take away the lead that ran from the rest of `net` to a part that
    /// moved, from its open end to the first place anything else is on.
    fn drop_lead(
        &self,
        source: &SheetMoveSource<'_>,
        net: &Net<'_>,
        end: Point,
        fates: &mut [Fate],
    ) {
        let mut at = end;
        loop {
            let holds = net.staying.contains(&at)
                || net
                    .grounds
                    .iter()
                    .any(|(id, point)| *point == at && !self.result.moved.contains(id))
                || self
                    .labels_on(source, net)
                    .any(|label| label.pos == at && !self.result.moved.contains(&label.id))
                || self.document.probes.iter().any(|probe| {
                    probe.position == at
                        && (source.on_source)(probe.id)
                        && !self.result.moved.contains(&probe.id)
                });
            let mut arms = (net.at.get(&at).into_iter().flatten().copied())
                .filter(|run| fates[*run] == Fate::Stays);
            let (Some(run), None) = (arms.next(), arms.next()) else {
                return;
            };
            if holds {
                return;
            }
            fates[run] = Fate::Goes;
            at = net.runs[run].other(at);
        }
    }

    /// Give `net` an off-sheet connector on every piece the move parted, and
    /// on each sheet one at least where the net is on both.
    fn connect(
        &mut self,
        source: &SheetMoveSource<'_>,
        net: &Net<'_>,
        moved_pieces: &[Piece],
        left_pieces: &[Piece],
        cuts: &[Point],
        names_in_use: &mut HashSet<String>,
    ) -> Result<(), SheetMoveError> {
        let (mut left_labels, mut moved_labels) = (Vec::new(), Vec::new());
        for label in self.labels_on(source, net) {
            if self.result.moved.contains(&label.id) {
                moved_labels.push(label.id);
            } else {
                left_labels.push(label.id);
            }
        }
        let is_left = |point: &Point| {
            source
                .point_to_net
                .get(point)
                .is_some_and(|at| at == net.name)
        };
        let stays = !left_pieces.is_empty()
            || !left_labels.is_empty()
            || (source.pins.iter())
                .any(|pin| !source.selected.contains(&pin.component_id) && is_left(&pin.point));
        if !stays {
            return Ok(());
        }
        let name = self.connector_name(source, net, names_in_use)?;
        let entering = match inferred_direction(net.name, net.pins) {
            PortDirection::In => CrossSheetPortDirection::Input,
            PortDirection::Out => CrossSheetPortDirection::Output,
            PortDirection::InOut => CrossSheetPortDirection::InOut,
            PortDirection::Supply => CrossSheetPortDirection::Supply,
        };
        // What comes in on one sheet goes out on the other.
        let leaving = match entering {
            CrossSheetPortDirection::Input => CrossSheetPortDirection::Output,
            CrossSheetPortDirection::Output => CrossSheetPortDirection::Input,
            both => both,
        };
        self.result.nets_connected += 1;

        for piece in moved_pieces {
            let Some(at) = first_cut(net, piece, cuts) else {
                continue;
            };
            if !self.make_connector_on(&moved_labels, piece, &name, entering) {
                self.draw_connector(at, &name, entering, true);
            }
        }
        for piece in left_pieces {
            let here = (cuts.iter().copied())
                .filter(|cut| piece.points.contains(cut))
                .collect::<Vec<_>>();
            let open = |at: &Point| {
                let runs = net.at.get(at).into_iter().flatten();
                !net.staying.contains(at)
                    && runs.filter(|run| piece.runs.contains(run)).count() == 1
            };
            let ends = here.iter().copied().filter(open).collect::<Vec<_>>();
            for &end in &ends {
                self.connect_end(net, piece, end, &left_labels, &name, leaving);
            }
            if ends.is_empty() && !self.make_connector_on(&left_labels, piece, &name, leaving) {
                self.draw_connector(here[0], &name, leaving, false);
            }
        }
        // A net the drawing joined by its name alone is on both sheets now.
        if left_pieces.is_empty() {
            for (labels, direction) in [(moved_labels, entering), (left_labels, leaving)] {
                let mut plain = None;
                let mut has_one = false;
                for label in &self.document.net_labels {
                    if labels.contains(&label.id) {
                        has_one |= label.kind.is_off_sheet();
                        plain = plain.or(Some(label.id));
                    }
                }
                if let Some(first) = plain.filter(|_| !has_one) {
                    self.make_connector(first, None, direction);
                }
            }
        }
        Ok(())
    }

    /// The name `net`'s connectors carry: the one written on it, or a free
    /// one after the first pin that moved where nothing names it.
    fn connector_name(
        &self,
        source: &SheetMoveSource<'_>,
        net: &Net<'_>,
        names_in_use: &mut HashSet<String>,
    ) -> Result<String, SheetMoveError> {
        let written = (self.labels_on(source, net))
            .map(|label| label.name.trim())
            .find(|name| name.eq_ignore_ascii_case(net.name));
        let first = net.pins[0];
        let name = match written {
            Some(written) => written.to_owned(),
            None if auto_net_name(net.name) => {
                let parts = (self.document.components.iter())
                    .filter(|part| source.selected.contains(&part.id))
                    .collect::<Vec<_>>();
                unique_port_name(inferred_port_name(net.name, &parts, first, 1), names_in_use)
            }
            None => display_net_name(self.document, net.name),
        };
        NetLabel::validate_name(&name, self.document.document_policy.net_naming).map_err(|_| {
            SheetMoveError::NetName {
                part: part_name(self.document, first.component_id),
                pin: first.terminal_name.clone(),
                net: name.clone(),
            }
        })?;
        Ok(name)
    }

    /// Put a connector on the open end `end` of a wire left behind. A plain
    /// name standing on that wire becomes it, rather than being said twice.
    fn connect_end(
        &mut self,
        net: &Net<'_>,
        piece: &Piece,
        end: Point,
        labels: &[u64],
        name: &str,
        direction: CrossSheetPortDirection,
    ) {
        let mut at = end;
        let mut came = None;
        loop {
            let named = (self.document.net_labels.iter())
                .find(|label| label.pos == at && labels.contains(&label.id));
            if let Some(label) = named
                && label.name.trim().eq_ignore_ascii_case(name)
                && (label.kind == NetLabelKind::Local || at == end)
            {
                let id = label.id;
                self.make_connector(id, Some(end), direction);
                self.open_ends.push(id);
                return;
            }
            let mut on = (net.at.get(&at).into_iter().flatten().copied())
                .filter(|run| piece.runs.contains(run) && Some(*run) != came);
            let (Some(run), None) = (on.next(), on.next()) else {
                break;
            };
            if net.staying.contains(&at) {
                break;
            }
            came = Some(run);
            at = net.runs[run].other(at);
        }
        let id = self.draw_connector(end, name, direction, false);
        self.open_ends.push(id);
    }

    /// Make one of `labels` that stands on `piece` the connector of `name`,
    /// unless one is already. False when none of them can be.
    fn make_connector_on(
        &mut self,
        labels: &[u64],
        piece: &Piece,
        name: &str,
        direction: CrossSheetPortDirection,
    ) -> bool {
        let mut plain = None;
        for label in &self.document.net_labels {
            if !labels.contains(&label.id)
                || !piece.points.contains(&label.pos)
                || !label.name.trim().eq_ignore_ascii_case(name)
            {
                continue;
            }
            if label.kind.is_off_sheet() {
                return true;
            }
            plain = plain.or(Some(label.id));
        }
        if let Some(id) = plain {
            self.make_connector(id, None, direction);
        }
        plain.is_some()
    }

    /// Make the label `id` an off-sheet connector, at `at` when it moves.
    fn make_connector(&mut self, id: u64, at: Option<Point>, direction: CrossSheetPortDirection) {
        let Some(label) = self.label_mut(id) else {
            return;
        };
        label.pos = at.unwrap_or(label.pos);
        if !label.kind.is_off_sheet() {
            label.kind = NetLabelKind::OffSheet { direction };
            label.text_offset = None;
            label.drawing = NetLabelDrawing::Native;
        }
        self.connectors.push(id);
    }

    fn draw_connector(
        &mut self,
        at: Point,
        name: &str,
        direction: CrossSheetPortDirection,
        moves: bool,
    ) -> u64 {
        let id = self.identity.allocate(self.document);
        (self.document.net_labels).push(NetLabel::off_sheet(id, at, name, direction));
        self.connectors.push(id);
        self.place(id, moves);
        id
    }

    fn place(&mut self, id: u64, moves: bool) {
        if moves {
            self.result.moved.insert(id);
        } else {
            self.result.drawn_on_source.insert(id);
        }
    }

    /// Cut each wire where what moves meets what stays. The part that stays
    /// keeps the wire's identity.
    fn redraw_wires(&mut self) {
        let mut cut = Vec::new();
        let mut gone = HashSet::new();
        for wire in &self.document.wires {
            let Some(fates) = self.fates.get(&wire.id) else {
                continue;
            };
            let is_all = |fate: Fate| fates.iter().all(|(_, at)| *at == fate);
            if is_all(Fate::Stays) {
                continue;
            }
            if is_all(Fate::Moves) {
                self.result.moved.insert(wire.id);
                continue;
            }
            let mut pieces = (fates.chunk_by(|a, b| a.1 == b.1))
                .filter(|runs| runs[0].1 != Fate::Goes)
                .map(|runs| (runs[0].1 == Fate::Moves, path(wire, runs)))
                .collect::<Vec<_>>();
            pieces.sort_by_key(|(moves, _)| *moves);
            if pieces.is_empty() {
                gone.insert(wire.id);
            } else {
                cut.push((wire.id, pieces));
            }
        }
        self.document.wires.retain(|wire| !gone.contains(&wire.id));
        for (id, pieces) in cut {
            let mut kept = Some(id);
            for (moves, points) in pieces {
                let id = kept.take().unwrap_or_else(|| {
                    let id = self.identity.allocate(self.document);
                    self.document.wires.push(Wire::new(id, Vec::new()));
                    if !moves {
                        self.result.drawn_on_source.insert(id);
                    }
                    id
                });
                if moves {
                    self.result.moved.insert(id);
                }
                if let Some(wire) = self.document.wires.iter_mut().find(|wire| wire.id == id) {
                    wire.points = points;
                    wire.bridge = None;
                }
            }
        }
    }

    /// Draw the ground and supply symbols the cut nets need, each upright
    /// where nothing is in its way, else turned to the first free side.
    fn stand_symbols(&mut self, source: &SheetMoveSource<'_>) {
        for symbol in std::mem::take(&mut self.symbols) {
            let hidden = |id: u64| !self.is_on_side(source, id, symbol.moves);
            let upright = match &symbol.kind {
                SymbolKind::Supply { glyph, .. } if *glyph != SupplyGlyph::Down => {
                    NetLabelSide::Above
                }
                _ => NetLabelSide::Below,
            };
            let ground = LabelGround::of(self.document, &hidden);
            let side = free_side_at(ground, symbol.at, upright);
            let id = match symbol.kind {
                SymbolKind::Ground(glyph) => self.draw_ground(symbol.at, side, glyph),
                SymbolKind::Supply { name, glyph } => {
                    let toward = match side {
                        NetLabelSide::Above => SupplyDirection::Up,
                        NetLabelSide::Left => SupplyDirection::Left,
                        NetLabelSide::Below => SupplyDirection::Down,
                        _ => SupplyDirection::Right,
                    };
                    let id = self.identity.allocate(self.document);
                    let mut rail = NetLabel::supply(id, symbol.at, name, glyph);
                    rail.kind = NetLabelKind::Supply {
                        glyph,
                        rotation: toward.rotation_for(glyph),
                    };
                    self.document.net_labels.push(rail);
                    id
                }
            };
            self.place(id, symbol.moves);
        }
    }

    /// Whether `id` is drawn on the sheet the parts went to, or for
    /// `moved` false on the one they left.
    fn is_on_side(&self, source: &SheetMoveSource<'_>, id: u64, moved: bool) -> bool {
        let went = self.result.moved.contains(&id);
        if moved {
            went || (source.on_destination)(id)
        } else {
            !went && ((source.on_source)(id) || self.result.drawn_on_source.contains(&id))
        }
    }

    /// Draw a ground symbol with its pin at `at` and its body toward `side`.
    fn draw_ground(&mut self, at: Point, side: NetLabelSide, glyph: GroundGlyph) -> u64 {
        let placement = |rotation| ComponentPlacement {
            position: Point::origin(),
            rotation,
            mirror_h: false,
        };
        let pin_of = |rotation| {
            let mut ground = Component::new(0, ComponentType::Ground, Point::origin());
            ground.rotation = rotation;
            (ground.terminal_positions().first()).map_or(Point::origin(), |(_, pin)| *pin)
        };
        // The body is on the other side of the part's middle from its pin.
        let faces = |rotation: &Rotation| {
            let pin = pin_of(*rotation);
            match side {
                NetLabelSide::Above => pin.y > 0,
                NetLabelSide::Below => pin.y < 0,
                NetLabelSide::Left => pin.x > 0,
                _ => pin.x < 0,
            }
        };
        let rotation = [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270]
            .into_iter()
            .find(faces)
            .unwrap_or_default();
        let id = component_edit::add_component(
            self.document,
            self.identity,
            ComponentType::Ground,
            placement(rotation),
            None,
        );
        if let Some(ground) = self
            .document
            .components
            .iter_mut()
            .find(|part| part.id == id)
        {
            ground.pos = at - pin_of(rotation);
            ground.ground_glyph = glyph;
        }
        id
    }

    /// Draw back the wires with an open end until the flag on each runs on
    /// from its wire clear of what stands past the gap, most often the flag
    /// on the other side of it, with room for the page it letters. A wire
    /// that finds no such room keeps its length.
    fn draw_back_open_wires<'s>(
        &mut self,
        source: &SheetMoveSource<'_>,
        symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) {
        let mut ends = (self.open_ends.iter())
            .filter_map(|id| self.open_end(source, *id))
            .collect::<Vec<_>>();
        for end in &ends {
            if let Some(label) = self.label_mut(end.connector) {
                label.name.push_str(PAGE_ROOM);
            }
        }
        loop {
            let mut drawn_back = false;
            for end in &mut ends {
                if end.left > 0 && !self.runs_on_clear(source, end, symbol) {
                    end.left -= 1;
                    end.taken += 1;
                    self.shift(end, 1);
                    drawn_back = true;
                }
            }
            if !drawn_back {
                break;
            }
        }
        let without_room = (ends.iter())
            .filter(|end| !self.runs_on_clear(source, end, symbol))
            .collect::<Vec<_>>();
        for end in without_room {
            self.shift(end, -end.taken);
        }
        for end in &ends {
            if let Some(label) = self.label_mut(end.connector) {
                label.name.truncate(label.name.len() - PAGE_ROOM.len());
            }
        }
    }

    /// The wire end the connector `id` stands on, and how far the wire can
    /// be drawn back from there before anything else is on it.
    fn open_end(&self, source: &SheetMoveSource<'_>, id: u64) -> Option<OpenEnd> {
        let document = &*self.document;
        let end = document.net_labels.iter().find(|label| label.id == id)?.pos;
        let left = |id: u64| self.is_on_side(source, id, false);
        let wires = || document.wires.iter().filter(|wire| left(wire.id));
        let (wire, next, first) = wires().find_map(|wire| match &*wire.points {
            [from, next, ..] if *from == end => Some((wire.id, *next, true)),
            [.., next, to] if *to == end => Some((wire.id, *next, false)),
            _ => None,
        })?;
        let far = next - end;
        if (far.x != 0) == (far.y != 0) {
            return None;
        }
        let length = |reach: Point| reach.x.abs() + reach.y.abs();
        let pins = (source.pins.iter())
            .filter(|pin| !source.selected.contains(&pin.component_id))
            .map(|pin| pin.point);
        let labels = (document.net_labels.iter())
            .filter(|label| label.id != id && left(label.id))
            .map(|label| label.pos);
        let dots = (document.junctions.iter())
            .filter(|dot| left(dot.id))
            .map(|dot| dot.pos);
        let probes = (document.probes.iter())
            .filter(|probe| left(probe.id))
            .map(|probe| probe.position);
        let taps = (document.bus_taps.iter())
            .filter(|tap| left(tap.id))
            .map(|tap| tap.connection_point);
        let ends = wires()
            .filter(|other| other.id != wire)
            .flat_map(|other| [other.points.first(), other.points.last()])
            .flatten()
            .copied();
        let free = (pins.chain(labels).chain(dots).chain(probes).chain(taps))
            .chain(ends)
            .filter(|at| *at != end && point_on_segment(*at, end, next))
            .map(|at| length(at - end))
            .fold(length(far), i32::min);
        let step = |along: i32| along.signum() * SYMBOL_TERMINAL_GRID;
        Some(OpenEnd {
            connector: id,
            wire,
            first,
            back: Point::new(step(far.x), step(far.y)),
            left: (free - SHORTEST_LEAD).max(0) / SYMBOL_TERMINAL_GRID,
            taken: 0,
        })
    }

    /// Whether the flag on `end` covers nothing where it runs on from the
    /// wire.
    fn runs_on_clear<'s>(
        &self,
        source: &SheetMoveSource<'_>,
        end: &OpenEnd,
        symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> bool {
        let hidden = |id: u64| !self.is_on_side(source, id, false);
        let back = Point::new(end.back.x.signum(), end.back.y.signum());
        covers_nothing_on(
            LabelGround::of(self.document, &hidden),
            end.connector,
            away_from(back),
            symbol,
        )
    }

    /// Draw the wire of `end`, and its connector, `steps` further back.
    fn shift(&mut self, end: &OpenEnd, steps: i32) {
        let by = Point::new(end.back.x * steps, end.back.y * steps);
        if let Some(label) = self.label_mut(end.connector) {
            label.pos = label.pos + by;
        }
        let wire = (self.document.wires.iter_mut()).find(|wire| wire.id == end.wire);
        let point = wire.and_then(|wire| {
            if end.first {
                wire.points.first_mut()
            } else {
                wire.points.last_mut()
            }
        });
        if let Some(point) = point {
            *point = *point + by;
        }
    }

    fn label_mut(&mut self, id: u64) -> Option<&mut NetLabel> {
        (self.document.net_labels.iter_mut()).find(|label| label.id == id)
    }

    /// Turn the flags of the connectors to the sides that are clear, each on
    /// the sheet it is on.
    fn stand_connectors<'s>(
        &mut self,
        source: &SheetMoveSource<'_>,
        symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) {
        for moved in [true, false] {
            let hidden = |id: u64| !self.is_on_side(source, id, moved);
            let here = (self.connectors.iter().copied())
                .filter(|id| !hidden(*id))
                .collect::<Vec<_>>();
            let ground = LabelGround::of(self.document, &hidden);
            let sides = placed_label_sides(ground, &here, symbol);
            stand_labels(self.document, sides);
        }
    }
}

/// Where the first pin that moved, or else the first cut, stands on `piece`.
fn first_cut(net: &Net<'_>, piece: &Piece, cuts: &[Point]) -> Option<Point> {
    let is_cut = |point: &Point| piece.points.contains(point) && cuts.contains(point);
    (net.moving_in_order().find(is_cut)).or_else(|| cuts.iter().copied().find(is_cut))
}

/// The points of `wire` along `runs`, which follow one another on it: its own
/// corners and the two ends.
fn path(wire: &Wire, runs: &[(Run, Fate)]) -> Vec<Point> {
    let mut points = vec![runs[0].0.a];
    points.extend(
        (runs.iter().map(|(run, _)| run.b))
            .enumerate()
            .filter(|(index, point)| index + 1 == runs.len() || wire.points.contains(point))
            .map(|(_, point)| point),
    );
    points
}

#[cfg(test)]
mod tests;
