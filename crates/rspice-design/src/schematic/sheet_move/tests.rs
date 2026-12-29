use super::*;
use crate::connectivity::extract;
use crate::schematic::owned::Schematic;
use crate::schematic::port::PortDiscipline;

/// Where the tests lay the other sheet, clear of everything on the first.
const APART: i32 = 100_000;

struct Bench {
    document: SchematicDocument,
    next: u64,
}

impl Bench {
    fn new() -> Self {
        Self {
            document: SchematicDocument::default(),
            next: 100,
        }
    }

    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// A resistor lying with its left pin at `(x, y)`, and its two pins.
    fn resistor(&mut self, name: &str, x: i32, y: i32) -> (u64, [Point; 2]) {
        let id = self.id();
        let mut part = Component::new(id, ComponentType::Resistor, Point::origin());
        part.name = name.to_owned();
        let pins = |part: &Component| {
            let mut pins = (part.terminal_positions().into_iter())
                .map(|(_, at)| at)
                .collect::<Vec<_>>();
            pins.sort_by_key(|at| at.x);
            [pins[0], pins[1]]
        };
        part.pos = Point::new(x, y) - pins(&part)[0];
        let ends = pins(&part);
        self.document.components.push(part);
        (id, ends)
    }

    /// An upright ground symbol with its pin at `at`.
    fn ground(&mut self, at: Point) -> u64 {
        let id = self.id();
        let mut part = Component::new(id, ComponentType::Ground, Point::origin());
        part.pos = at - part.terminal_positions()[0].1;
        self.document.components.push(part);
        id
    }

    fn wire(&mut self, points: &[Point]) -> u64 {
        let id = self.id();
        self.document.wires.push(Wire::new(id, points.to_vec()));
        id
    }

    fn label(&mut self, at: Point, name: &str) -> u64 {
        let id = self.id();
        self.document.net_labels.push(NetLabel::new(id, at, name));
        id
    }

    fn dot(&mut self, at: Point) -> u64 {
        let id = self.id();
        self.document.junctions.push(Junction::new(id, at));
        id
    }

    fn try_move(&self, parts: &[u64]) -> Result<(Schematic, SheetMove), SheetMoveError> {
        let nets = extract(&self.document, |_| None, declared_global);
        let point_to_net = (nets.point_to_net.iter())
            .filter_map(|(point, id)| {
                let net = nets.nets.iter().find(|net| net.id == *id)?;
                Some((*point, net.spice_name()))
            })
            .collect::<HashMap<_, _>>();
        let pins = (nets.terminals.iter())
            .map(|pin| HierarchyExtractionTerminal {
                component_id: pin.component_id,
                terminal_name: pin.pin.clone(),
                point: pin.point,
                direction: None,
                discipline: PortDiscipline::Electrical,
            })
            .collect::<Vec<_>>();
        let mut schematic = Schematic::from_document(self.document.clone());
        let selected = parts.iter().copied().collect();
        let names_in_use = (point_to_net.values())
            .map(|name| name.to_ascii_lowercase())
            .collect();
        let outcome = schematic.move_to_sheet(
            &SheetMoveSource {
                selected: &selected,
                pins: &pins,
                point_to_net: &point_to_net,
                names_in_use: &names_in_use,
                on_source: &|_| true,
                on_destination: &|_| false,
            },
            |_| None,
        )?;
        Ok((schematic, outcome))
    }

    /// Move `parts`, holding that every pin is on the net it was on.
    fn move_parts(&self, parts: &[u64]) -> Moved {
        let (schematic, outcome) = self.try_move(parts).expect("the parts move");
        let document = schematic.document().clone();
        assert_eq!(
            joined_pins(&self.document),
            joined_pins(&apart(&document, &outcome.moved))
                .into_iter()
                .map(|net| {
                    // A symbol the move drew is on no net the drawing had.
                    net.into_iter()
                        .filter(|(id, _)| self.document.components.iter().any(|p| p.id == *id))
                        .collect::<BTreeSet<_>>()
                })
                .filter(|net| !net.is_empty())
                .collect::<BTreeSet<_>>(),
            "the circuit is the same one"
        );
        Moved { document, outcome }
    }
}

struct Moved {
    document: SchematicDocument,
    outcome: SheetMove,
}

impl Moved {
    /// The connectors on one sheet: name, place, direction and the way the
    /// flag runs.
    fn connectors(&self, moved: bool) -> Vec<(&str, Point, CrossSheetPortDirection, NetLabelSide)> {
        let mut found = (self.document.net_labels.iter())
            .filter(|label| self.outcome.moved.contains(&label.id) == moved)
            .filter_map(|label| {
                let direction = label.kind.off_sheet_direction()?;
                Some((&*label.name, label.pos, direction, label.side.along_wire()))
            })
            .collect::<Vec<_>>();
        found.sort_by_key(|(_, at, ..)| (at.x, at.y));
        found
    }

    fn grounds(&self, moved: bool) -> Vec<Point> {
        (self.document.components.iter())
            .filter(|part| part.kind == ComponentType::Ground)
            .filter(|part| self.outcome.moved.contains(&part.id) == moved)
            .map(|part| part.terminal_positions()[0].1)
            .collect()
    }

    fn wires(&self, moved: bool) -> Vec<&[Point]> {
        let mut wires = (self.document.wires.iter())
            .filter(|wire| self.outcome.moved.contains(&wire.id) == moved)
            .map(|wire| &*wire.points)
            .collect::<Vec<_>>();
        wires.sort_by_key(|points| (points[0].x, points[0].y));
        wires
    }
}

fn declared_global(name: &str) -> Option<String> {
    name.ends_with('!').then(|| name.to_owned())
}

/// `document` with the objects `moved` names laid clear of the others, as
/// the deck reads two sheets.
fn apart(document: &SchematicDocument, moved: &BTreeSet<u64>) -> SchematicDocument {
    let step = Point::new(APART, 0);
    let mut laid = document.clone();
    for part in laid.components.iter_mut().filter(|o| moved.contains(&o.id)) {
        part.pos = part.pos + step;
    }
    for wire in laid.wires.iter_mut().filter(|o| moved.contains(&o.id)) {
        wire.points.iter_mut().for_each(|at| *at = *at + step);
    }
    for label in laid.net_labels.iter_mut().filter(|o| moved.contains(&o.id)) {
        label.pos = label.pos + step;
    }
    for dot in laid.junctions.iter_mut().filter(|o| moved.contains(&o.id)) {
        dot.pos = dot.pos + step;
    }
    laid
}

/// The pins of each net of `document`.
fn joined_pins(document: &SchematicDocument) -> BTreeSet<BTreeSet<(u64, String)>> {
    let mut nets = BTreeMap::<String, BTreeSet<_>>::new();
    for pin in extract(document, |_| None, declared_global).terminals {
        nets.entry(pin.net_name)
            .or_default()
            .insert((pin.component_id, pin.pin));
    }
    nets.into_values().collect()
}

/// R1, L and R2 in a row: the wire on each side of the middle part ends in a
/// connector, drawn back so that the two flags fit between them, and each of
/// the part's pins has one. The name that
/// stood on the wire is the connector now, not a second name beside it, and
/// a net nobody named takes a free one.
#[test]
fn a_part_between_two_others_leaves_a_connector_on_both_sheets() {
    let mut bench = Bench::new();
    let (_, [_, from]) = bench.resistor("R1", 0, 0);
    let (middle, [left, right]) = bench.resistor("L1", 200, 0);
    let (_, [to, _]) = bench.resistor("R2", 400, 0);
    let first = bench.wire(&[from, left]);
    bench.wire(&[right, to]);
    let named = bench.label(Point::new(from.x + 40, 0), "mid");

    let moved = bench.move_parts(&[middle]);
    let both = CrossSheetPortDirection::InOut;
    let left_behind = moved.connectors(false);
    assert_eq!(left_behind.len(), 2);
    let (end, start, free) = (left_behind[0].1, left_behind[1].1, left_behind[1].0);
    assert_eq!(left_behind[0], ("mid", end, both, NetLabelSide::Right));
    assert_eq!(left_behind[1], (free, start, both, NetLabelSide::Left));
    assert!(end.x < left.x && start.x > right.x, "{end:?} {start:?}");
    assert!(free.starts_with("L1_"), "{free}");
    assert_eq!(
        moved.connectors(true),
        [
            ("mid", left, both, NetLabelSide::Left),
            (free, right, both, NetLabelSide::Right)
        ]
    );
    assert_eq!(moved.document.net_labels.len(), 4);
    assert!(!moved.outcome.moved.contains(&named));
    assert!(!moved.outcome.moved.contains(&first));
    assert_eq!(moved.wires(false), [[from, end], [start, to]]);
    assert_eq!(moved.outcome.nets_connected, 2);
}

/// Two parts and the wire between them move together with the dot's two arms
/// that are theirs; the third arm stays, cut where it met them.
#[test]
fn parts_that_move_together_keep_their_inner_wires() {
    let mut bench = Bench::new();
    let (one, [_, a]) = bench.resistor("R1", 0, 0);
    let (two, [b, _]) = bench.resistor("R2", 200, 0);
    let (_, [c, _]) = bench.resistor("R3", 300, 100);
    let tee = Point::new((a.x + b.x) / 2, 0);
    bench.wire(&[a, b]);
    let arm = bench.wire(&[tee, Point::new(tee.x, 100), c]);
    bench.dot(tee);

    let moved = bench.move_parts(&[one, two]);
    assert_eq!(moved.wires(true), [[a, b]]);
    assert_eq!(moved.wires(false), [[tee, Point::new(tee.x, 100), c]]);
    assert!(!moved.outcome.moved.contains(&arm));
    assert!(moved.document.junctions.is_empty(), "no dot joins two arms");
    let connectors = [moved.connectors(true), moved.connectors(false)];
    assert_eq!(connectors.each_ref().map(Vec::len), [1, 1]);
    assert_eq!(connectors[0][0].1, tee);
    assert_eq!(connectors[1][0].1, tee);
    assert_eq!(connectors[1][0].3, NetLabelSide::Above);
}

/// One wire past a part that stays: the stretch between the two that move
/// goes, the rest of the same wire keeps its identity and stays.
#[test]
fn a_wire_is_cut_where_what_moves_meets_what_stays() {
    let mut bench = Bench::new();
    let (one, [_, a]) = bench.resistor("R1", 0, 0);
    let (_, [stay, _]) = bench.resistor("R3", 400, 0);
    let (two, [b, _]) = bench.resistor("R2", 200, 100);
    let wire = bench.wire(&[a, stay]);
    let tee = Point::new(b.x, 0);
    bench.wire(&[tee, b]);

    let moved = bench.move_parts(&[one, two]);
    assert_eq!(moved.wires(true), [[a, tee], [tee, b]]);
    assert_eq!(moved.wires(false), [[tee, stay]]);
    assert!(!moved.outcome.moved.contains(&wire));
}

/// Ground is one net everywhere. A part with its own ground symbol takes it
/// along; one that shares it gets another, and the lead that only served it
/// goes.
#[test]
fn a_ground_net_gets_its_own_symbol_and_no_connector() {
    let mut bench = Bench::new();
    let (own, [_, pin]) = bench.resistor("R1", 0, 0);
    let symbol = bench.ground(pin);
    let alone = bench.move_parts(&[own]);
    assert!(alone.outcome.moved.contains(&symbol));
    assert!(alone.document.net_labels.is_empty());
    assert_eq!(alone.grounds(true).len(), 1);

    let mut bench = Bench::new();
    let (one, [_, a]) = bench.resistor("R1", 0, 0);
    let (_, [b, _]) = bench.resistor("R2", 200, 0);
    let middle = Point::new((a.x + b.x) / 2, 0);
    bench.wire(&[a, middle]);
    bench.wire(&[middle, b]);
    bench.ground(middle);
    let shared = bench.move_parts(&[one]);
    assert_eq!(shared.grounds(true), [a]);
    assert_eq!(shared.grounds(false), [middle]);
    assert_eq!(shared.wires(false), [[middle, b]]);
    assert!(shared.connectors(true).is_empty() && shared.connectors(false).is_empty());
    assert_eq!(shared.outcome.nets_connected, 0);
}

/// A supply rail joins by being global, so the moved pin gets the rail's own
/// symbol, drawn as the sheet draws it.
#[test]
fn a_supply_net_gets_its_own_symbol_and_no_connector() {
    let mut bench = Bench::new();
    let (_, [_, a]) = bench.resistor("R1", 0, 0);
    let (two, [b, _]) = bench.resistor("R2", 200, 0);
    bench.wire(&[a, b]);
    let rail = NetLabel::supply(7, a, "VCC", SupplyGlyph::Arrow);
    bench.document.net_labels.push(rail);

    let moved = bench.move_parts(&[two]);
    let rails = (moved.document.net_labels.iter())
        .map(|label| (label.pos, &*label.name, label.kind.supply_glyph()))
        .collect::<Vec<_>>();
    assert_eq!(
        rails,
        [
            (a, "VCC", Some(SupplyGlyph::Arrow)),
            (b, "VCC", Some(SupplyGlyph::Arrow))
        ]
    );
    assert!(
        moved.wires(false).is_empty(),
        "the lead to the part is gone"
    );
}

/// A net the sheet joins by its name alone has nothing cut, but goes on to
/// the other sheet now, so its names say so.
#[test]
fn a_net_joined_by_name_gets_connectors_from_its_names() {
    let mut bench = Bench::new();
    let (_, [_, a]) = bench.resistor("R1", 0, 0);
    let (two, [b, _]) = bench.resistor("R2", 400, 0);
    let (near, far) = (a + Point::new(40, 0), b - Point::new(40, 0));
    bench.wire(&[a, near]);
    let stub = bench.wire(&[far, b]);
    bench.label(near, "bias");
    bench.label(far, "bias");

    let moved = bench.move_parts(&[two]);
    assert!(moved.outcome.moved.contains(&stub));
    let both = CrossSheetPortDirection::InOut;
    assert_eq!(
        [moved.connectors(false), moved.connectors(true)],
        [
            vec![("bias", near, both, NetLabelSide::Right)],
            vec![("bias", far, both, NetLabelSide::Left)]
        ]
    );
}

/// A bus carries many nets and a connector one, so a pin on a bus is refused
/// by its part and its name.
#[test]
fn a_pin_on_a_bus_is_refused_by_name() {
    use crate::schematic::bus::Bus;

    let mut bench = Bench::new();
    let (one, [_, a]) = bench.resistor("R1", 0, 0);
    let id = bench.id();
    let bus = Bus::new(id, vec![a, a + Point::new(100, 0)], None).expect("a bus");
    bench.document.buses.push(bus);
    let refusal = bench.try_move(&[one]).expect_err("the bus is not cut");
    assert!(
        matches!(&refusal, SheetMoveError::PinOnBus { part, .. } if part == "R1"),
        "{refusal}"
    );
}
