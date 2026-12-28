use std::collections::{BTreeMap, HashSet};

use rspice_design_model::Point;
use rspice_design_model::port::PortDirection;

use super::super::bus::{Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation};
use super::super::component::{Component, LibraryCellInstance};
use super::super::component_type::ComponentType;
use super::super::converter_catalog::{
    conform_converter, converter_library_binding, converter_parts,
};
use super::super::document::SchematicDocument;
use super::super::functional_catalog::{functional_library_binding, functional_parts};
use super::super::history::SchematicSnapshot;
use super::super::label_layout::TextEdge;
use super::super::label_position::LabelPosition;
use super::super::net_label::{Junction, NetLabel};
use super::super::owned::Schematic;
use super::super::replacement::*;
use super::super::replacement_edit::{
    ReplacementContext, replacement_authority_with_spec, review_replacement,
};
use super::super::rotation::Rotation;
use super::super::terminal_connection::rebuild_connections_from_terminals;
use super::super::wire::Wire;
use crate::connectivity::extract;
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::symbol::{SymbolDocument, SymbolPin};

/// One built-in part of each arrangement of pins, upright at the origin.
fn built_in_parts() -> Vec<Component> {
    let cell = |binding: LibraryCellInstance| {
        Component::new(1, ComponentType::CellInstance, Point::origin()).with_library_cell(binding)
    };
    let mut seen = HashSet::new();
    (ComponentType::ALL.into_iter())
        .filter(|kind| {
            !matches!(
                kind,
                ComponentType::CellInstance | ComponentType::Ground | ComponentType::Port
            )
        })
        .map(|kind| Component::new(1, kind, Point::origin()))
        .chain((functional_parts().iter()).map(|part| cell(functional_library_binding(part))))
        .chain(converter_parts().iter().map(|part| {
            let mut part = cell(converter_library_binding(part));
            conform_converter(&mut part).expect("a converter as placed");
            part
        }))
        .filter(|part| {
            let pins = pins_of(part);
            !pins.is_empty() && seen.insert(pins)
        })
        .map(|mut part| {
            part.name = "X1".to_owned();
            part
        })
        .collect()
}

/// The symbol a built-in cell is drawn with.
fn symbol(cell: &LibraryCellInstance) -> Option<ResolvedCellSymbol> {
    let ports = cell.interface()?;
    let block = cell.catalog_block(&ports)?;
    Some(ResolvedCellSymbol::from_generated_block(block, &ports))
}

fn pins_of(part: &Component) -> Vec<(String, Point)> {
    part.terminal_positions_resolved(part.library_cell.as_ref().and_then(symbol).as_ref())
}

fn terminals(part: &Component) -> Vec<SchematicReplacementTerminal> {
    let mut upright = part.clone();
    upright.pos = Point::origin();
    (upright.rotation, upright.mirror_h, upright.mirror_v) = (Rotation::R0, false, false);
    (pins_of(&upright).into_iter())
        .map(|(name, offset)| SchematicReplacementTerminal::new(name, offset))
        .collect()
}

fn as_target(part: &Component) -> SchematicReplacementTargetSpec {
    match &part.library_cell {
        Some(binding) => SchematicReplacementTargetSpec::library_cell(binding.clone()),
        None => SchematicReplacementTargetSpec::primitive(part.kind),
    }
    .with_terminals(terminals(part))
}

/// `part` turned to one of its eight orientations, a wire of `stub` grid
/// steps on each pin, named or not, and with `neighbour` another wire one step past
/// where the wires end or, past long ones, one step past the pins.
fn sheet(
    part: &Component,
    orientation: usize,
    stub: i32,
    neighbour: bool,
    named: bool,
) -> SchematicDocument {
    let mut document = SchematicDocument::default();
    let grid = document.grid_size;
    let mut part = part.clone();
    part.rotation = [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270][orientation % 4];
    part.mirror_h = orientation >= 4;
    let pins = pins_of(&part);
    let mut wire = |points: Vec<Point>| {
        let id = 10 + document.wires.len() as u64;
        if named {
            let name = format!("n{}", document.wires.len());
            (document.net_labels).push(NetLabel::new(100 + id, points[points.len() - 1], name));
        }
        document.wires.push(Wire::new(id, points));
    };
    for (_, at) in &pins {
        let in_line = |along: fn(&Point) -> i32| {
            pins.iter()
                .filter(|(_, pin)| along(pin) == along(at))
                .count()
                > 2
        };
        let sideways = if in_line(|pin| pin.x) {
            true
        } else if in_line(|pin| pin.y) {
            false
        } else {
            at.x.abs() > at.y.abs()
        };
        let far = stub * grid;
        wire(vec![
            *at,
            if sideways {
                Point::new(at.x + far * at.x.signum(), at.y)
            } else {
                Point::new(at.x, at.y + far * if at.y < 0 { -1 } else { 1 })
            },
        ]);
    }
    if neighbour {
        let past = grid * if stub == 1 { 2 } else { 1 };
        let x = pins.iter().map(|(_, pin)| pin.x).max().unwrap_or_default() + past;
        wire(vec![Point::new(x, -400), Point::new(x, 400)]);
    }
    document.components.push(part);
    let placed = (pins_of(&document.components[0]).into_iter())
        .map(|(name, at)| (1, name, at))
        .collect::<Vec<_>>();
    rebuild_connections_from_terminals(&mut document, &placed);
    document
}

/// The net each wired pin is on, by its part and name, and the wires on each
/// net. A net is called by its label or else by its first wire, since the
/// number it has otherwise follows how the wires are laid.
type Connected = (BTreeMap<(u64, String), String>, BTreeMap<String, Vec<u64>>);

fn connected(document: &SchematicDocument) -> Connected {
    let found = extract(document, symbol, |_| None);
    let (mut names, mut nets) = (BTreeMap::new(), BTreeMap::new());
    for net in &found.nets {
        let mut wires = net.wires.clone();
        wires.sort_unstable();
        let name = match (&net.label, wires.first()) {
            (None, Some(wire)) => format!("wire {wire}"),
            _ => net.spice_name(),
        };
        names.insert(net.spice_name(), name.clone());
        if !wires.is_empty() {
            nets.insert(name, wires);
        }
    }
    let pins = (found.terminals.iter())
        .filter(|terminal| terminal.attached)
        .map(|terminal| {
            let pin = (terminal.component_id, terminal.pin.clone());
            let net = names.get(&terminal.net_name).unwrap_or(&terminal.net_name);
            (pin, net.clone())
        })
        .collect();
    (pins, nets)
}

/// The drawing with `target` in the place of each part `ids` names, and what
/// became of their pins. A refusal leaves the drawing as it was.
fn replaced(
    document: &SchematicDocument,
    ids: &[u64],
    target: &SchematicReplacementTargetSpec,
) -> Result<(SchematicDocument, SchematicReplacementReview), SchematicReplacementError> {
    let mut drawing = Schematic::from_document(document.clone());
    let version = drawing.topology_version();
    let authorities = (ids.iter())
        .map(|id| {
            let context = ReplacementContext {
                selected_component: Some(*id),
                topology_version: version,
                names_elsewhere: &[],
            };
            let part = (document.components.iter())
                .find(|part| part.id == *id)
                .expect("a part of the drawing");
            let spec = SchematicReplacementSourceSpec::from_component(part)?
                .with_terminals(terminals(part));
            replacement_authority_with_spec(document, context, spec)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let review = review_replacement(|_| document, version, &authorities, target)?;
    let parts = (authorities.into_iter())
        .map(|authority| (authority, review.target.clone()))
        .collect::<Vec<_>>();
    match drawing.replace_instances(&parts, &|_| None, &symbol) {
        Ok(_) => Ok((drawing.document().clone(), review)),
        Err(why) => {
            assert!(SchematicSnapshot::capture(document).is_equal_document(drawing.document()));
            Err(why)
        }
    }
}

/// What is connected once `target` has the place of each part `ids` names,
/// next to what was, each wired pin under the name of the one it became.
fn replace(
    document: &SchematicDocument,
    ids: &[u64],
    target: &SchematicReplacementTargetSpec,
) -> Result<(Connected, Connected), SchematicReplacementError> {
    let (now, review) = replaced(document, ids, target)?;
    let (mut pins, nets) = connected(document);
    for part in &review.parts {
        let was = (part.terminal_mappings.iter())
            .filter(|pin| pin.connected)
            .map(|pin| {
                let net = pins.remove(&(part.component_id, pin.source.clone()));
                (pin.target.clone(), net.expect("a wired pin is on a net"))
            })
            .collect::<Vec<_>>();
        pins.extend(was.into_iter().map(|(pin, net)| {
            let pin = pin.expect("every wired pin has one to go to");
            ((part.component_id, pin), net)
        }));
    }
    Ok((connected(&now), (pins, nets)))
}

/// Whatever part takes another's place, turned any way, each of its wires
/// ends on the pin it went to and connects what it connected before. With
/// nothing else near, every wire finds its way; past another wire, one that
/// does not is refused.
#[test]
fn a_replacement_never_changes_what_is_connected() {
    let parts = built_in_parts();
    let targets = parts.iter().map(as_target).collect::<Vec<_>>();
    let turned = |orientation: usize| {
        for (at, source) in parts.iter().enumerate() {
            let sheets = [(1, false), (1, true), (6, false), (6, true)].map(|(stub, neighbour)| {
                (
                    stub,
                    neighbour,
                    sheet(
                        source,
                        orientation,
                        stub,
                        neighbour,
                        (orientation + at).is_multiple_of(2),
                    ),
                )
            });
            for (to, target) in targets.iter().enumerate() {
                let (stub, neighbour, before) = &sheets[(orientation + at + to) % sheets.len()];
                if at == to || target.terminals().len() < targets[at].terminals().len() {
                    continue;
                }
                let case = format!(
                    "{:?} {} to {:?} {}, orientation {orientation}, wires of {stub}, another wire: \
                     {neighbour}",
                    source.kind,
                    source.value,
                    target.kind(),
                    target.value(),
                );
                match replace(before, &[1], target) {
                    Ok((now, was)) => assert_eq!(now, was, "{case}"),
                    Err(why) => assert!(*stub == 1 || *neighbour, "{case}: {why}"),
                }
            }
        }
    };
    std::thread::scope(|threads| {
        for orientation in 0..8 {
            threads.spawn(move || turned(orientation));
        }
    });
}

/// A converter of the other direction is flipped to its data wires and moved
/// level with them, whatever its width: each stays as it is.
#[test]
fn a_converters_data_wires_stay_straight() {
    let converter = |id: &str, bits: usize| {
        let part = (converter_parts().iter())
            .find(|part| part.stable_id == id)
            .expect("a converter");
        let mut part = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(converter_library_binding(part));
        part.name = "U1".to_owned();
        part.params = format!("bits={bits}");
        conform_converter(&mut part).expect("a width it takes");
        part
    };
    let (adc, dac) = ("rspice.converter.adc", "rspice.converter.dac");
    for bits in [4, 8, 12, 16] {
        for (from, to, signal) in [(adc, dac, "IN"), (dac, adc, "OUT")] {
            let part = converter(from, bits);
            let mut signal_end = Point::origin();
            let wires = (pins_of(&part).into_iter())
                .filter(|(name, _)| name.starts_with('D') || name == signal)
                .map(|(name, at)| {
                    let end = Point::new(at.x + 100 * at.x.signum(), at.y);
                    if name == signal {
                        signal_end = end;
                    }
                    [(at.x, at.y), (end.x, end.y)]
                })
                .collect::<Vec<_>>();
            let wires = wires.iter().map(|wire| &wire[..]).collect::<Vec<_>>();
            let document = drawing(vec![part], &wires);
            let bits_key = SchematicReplacementParameter::new("bits").required();
            let target = as_target(&converter(to, bits))
                .with_default_params(format!("bits={bits}"))
                .with_parameters(vec![bits_key]);
            let (now, _) = replaced(&document, &[1], &target)
                .unwrap_or_else(|why| panic!("{bits} bits to {to}: {why}"));
            let data = |document: &SchematicDocument| {
                let mut lines = points(document);
                let analog = lines.iter().position(|line| line.contains(&signal_end));
                lines.remove(analog.expect("the converted signal's wire"));
                lines
            };
            assert_eq!(data(&now), data(&document), "{bits} bits to {to}");
        }
    }
}

/// An NPN of id `id` at `at`, as [`replace`] takes it.
fn npn(id: u64, at: Point) -> Component {
    let mut part = Component::new(id, ComponentType::NpnBjt, at);
    part.name = format!("Q{id}");
    part
}

fn drawing(parts: Vec<Component>, wires: &[&[(i32, i32)]]) -> SchematicDocument {
    let mut document = SchematicDocument {
        components: parts,
        ..Default::default()
    };
    for (index, points) in wires.iter().enumerate() {
        let points = points.iter().map(|(x, y)| Point::new(*x, *y)).collect();
        document.wires.push(Wire::new(10 + index as u64, points));
    }
    let placed = (document.components.iter())
        .flat_map(|part| (pins_of(part).into_iter()).map(|(name, at)| (part.id, name, at)))
        .collect::<Vec<_>>();
    rebuild_connections_from_terminals(&mut document, &placed);
    document
}

fn primitive(kind: ComponentType) -> SchematicReplacementTargetSpec {
    as_target(&Component::new(1, kind, Point::origin()))
}

/// `kind` as [`replace`] takes it, at `at`.
fn part(id: u64, kind: ComponentType, at: Point) -> Component {
    let mut part = Component::new(id, kind, at);
    part.name = format!("{}{id}", kind.spice_prefix());
    part
}

fn points(document: &SchematicDocument) -> Vec<Vec<Point>> {
    (document.wires.iter())
        .map(|wire| wire.points.clone())
        .collect()
}

/// A resistor standing between two wires, each `reach` from its middle, as
/// an imported drawing's artwork has it: its position is `aside` from there.
fn standing_resistor(reach: i32, aside: Point) -> SchematicDocument {
    let mut resistor = part(1, ComponentType::Resistor, aside);
    let pins = [("+", -reach), ("-", reach)];
    resistor.set_source_symbol(SymbolDocument {
        pins: pins
            .map(|(name, y)| {
                let at = Point::new(-aside.x, y - aside.y);
                SymbolPin::new(name, PortDirection::InOut, Some(at))
            })
            .into(),
        ..SymbolDocument::default()
    });
    drawing(
        vec![resistor],
        &[&[(0, -reach), (0, -120)], &[(0, reach), (0, 120)]],
    )
}

/// The new part is turned to fit its wires: a capacitor stands up between
/// two wires a resistor stood between, which only grow to its pins, and a
/// PNP is flipped so that no wire moves.
#[test]
fn the_new_part_is_turned_to_its_wires() {
    let resistor = standing_resistor(40, Point::origin());
    let grown = [
        vec![Point::new(0, -20), Point::new(0, -120)],
        vec![Point::new(0, 20), Point::new(0, 120)],
    ];
    let (now, _) =
        replaced(&resistor, &[1], &primitive(ComponentType::Capacitor)).expect("it fits");
    assert_eq!(points(&now), grown);

    let npn = drawing(
        vec![npn(1, Point::new(0, 0))],
        &[
            &[(20, -40), (20, -120)],
            &[(-20, 0), (-80, 0)],
            &[(20, 40), (20, 120)],
        ],
    );
    let (now, _) = replaced(&npn, &[1], &primitive(ComponentType::PnpBjt)).expect("it fits");
    assert_eq!(points(&now), points(&npn));

    // A pin chosen otherwise turns it otherwise.
    for (plus, minus) in [("A", "K"), ("K", "A")] {
        let choices = [("+", plus), ("-", minus)];
        let target = primitive(ComponentType::Diode)
            .with_pin_choices(choices.map(|(from, to)| (from.into(), to.into())).into());
        let (now, _) = replaced(&resistor, &[1], &target).expect("it fits");
        assert_eq!(points(&now), grown);
        assert!(pins_of(&now.components[0]).contains(&(plus.to_owned(), Point::new(0, -20))));
    }
}

/// An imported part's position can be anywhere on it: the new part goes to
/// the middle of the wires, not to that corner, and a name placed by hand
/// stays where it was.
#[test]
fn the_new_part_stands_between_an_imported_ones_wires() {
    let mut resistor = standing_resistor(40, Point::new(-30, -60));
    let name_at = |offset| LabelPosition::Placed {
        offset,
        horizontal: TextEdge::Start,
        vertical: TextEdge::Center,
        upward: false,
        size_percent: 100,
    };
    resistor.components[0].name_label_pos = name_at(Point::new(50, 60));
    let (now, _) =
        replaced(&resistor, &[1], &primitive(ComponentType::Capacitor)).expect("it fits");
    assert_eq!(now.components[0].pos, Point::origin());
    assert_eq!(
        now.components[0].name_label_pos,
        name_at(Point::new(20, 0)),
        "right of the part, as it was"
    );
    assert!((points(&now).iter().flatten()).all(|point| point.x == 0));
}

/// Parts replaced together are each turned to their own wires.
#[test]
fn each_part_is_turned_to_its_own_wires() {
    let mut standing = part(1, ComponentType::Capacitor, Point::new(0, 0));
    standing.rotation = Rotation::R270;
    let lying = part(2, ComponentType::Capacitor, Point::new(200, 0));
    let document = drawing(
        vec![standing, lying],
        &[
            &[(0, 20), (0, 120)],
            &[(0, -20), (0, -120)],
            &[(180, 0), (100, 0)],
            &[(220, 0), (300, 0)],
        ],
    );
    let target = primitive(ComponentType::VoltageSource);
    let (now, _) = replaced(&document, &[1, 2], &target).expect("both fit");
    assert_eq!(points(&now), points(&document));
}

/// A part that fits as it is keeps the turn the old one had, and so does one
/// with nothing wired to it.
#[test]
fn a_part_that_fits_as_it_is_is_not_turned() {
    let gates = ["AND", "NAND"].map(|gate| {
        let gate = (functional_parts().iter())
            .find(|part| part.display_name.starts_with(gate))
            .expect("a gate");
        Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(functional_library_binding(gate))
    });
    let diode = part(1, ComponentType::Diode, Point::origin());
    for orientation in 0..8 {
        let turned = |part: &Component| (part.rotation, part.mirror_h, part.mirror_v);
        let wired = sheet(&gates[0], orientation, 6, false, false);
        let (now, _) = replaced(&wired, &[1], &as_target(&gates[1])).expect("it fits");
        assert_eq!(
            turned(&now.components[0]),
            turned(&wired.components[0]),
            "orientation {orientation}"
        );
        assert_eq!(points(&now), points(&wired));

        let mut loose = sheet(&diode, orientation, 6, false, false);
        loose.wires.clear();
        loose.connections.clear();
        let target = primitive(ComponentType::Resistor);
        let (now, _) = replaced(&loose, &[1], &target).expect("nothing holds it");
        assert_eq!(
            turned(&now.components[0]),
            turned(&loose.components[0]),
            "orientation {orientation}"
        );
    }
}

/// Where the nearest way round puts one of the new part's pins on something
/// else, the next nearest is taken.
#[test]
fn a_part_that_does_not_fit_one_way_round_is_tried_the_next() {
    let choices = [("+", "D"), ("-", "S")].map(|(from, to)| (from.into(), to.into()));
    let to_nmos = primitive(ComponentType::Nmos).with_pin_choices(choices.into());
    let gate = |document: &SchematicDocument| {
        let (now, _) = replaced(document, &[1], &to_nmos).expect("one way round fits");
        let pins = pins_of(&now.components[0]);
        pins.into_iter().find(|(name, _)| name == "G").expect("G").1
    };
    let mut document = standing_resistor(20, Point::origin());
    let free = gate(&document);
    (document.net_labels).push(NetLabel::new(40, free, "elsewhere"));
    document
        .wires
        .push(Wire::new(41, vec![free, Point::new(free.x, 200)]));
    assert_ne!(gate(&document), free);
}

/// An NMOS that takes an NPN's wires where no way round puts its pins, so
/// they go around it.
fn crossed_nmos() -> SchematicReplacementTargetSpec {
    let choices = [("C", "G"), ("B", "D"), ("E", "S")];
    primitive(ComponentType::Nmos)
        .with_pin_choices(choices.map(|(from, to)| (from.into(), to.into())).into())
}

/// Parts replaced together are each laid past what the ones before it left:
/// here every collector goes to a gate and every base to a drain, between two
/// transistors that share a wire.
#[test]
fn wires_of_parts_replaced_together_stay_apart() {
    let document = drawing(
        vec![npn(1, Point::new(0, 0)), npn(2, Point::new(100, 0))],
        &[
            &[(20, -40), (20, -80), (120, -80), (120, -40)],
            &[(20, 40), (50, 40), (50, 0), (80, 0)],
            &[(-20, 0), (-60, 0)],
            &[(120, 40), (120, 90)],
        ],
    );
    let (now, was) = replace(&document, &[1, 2], &crossed_nmos()).expect("each wire goes around");
    assert_eq!(now, was);
}

/// What is joined along a wire stays joined where the wire goes around: a
/// wire teed into it at a dot, a net label and a bus tap. A dot on the pin
/// itself holds the pin.
#[test]
fn what_is_joined_along_a_wire_goes_with_it() {
    let mut document = drawing(
        vec![npn(1, Point::new(0, 0))],
        &[
            &[(20, -40), (20, -120)],
            &[(20, 40), (20, 120)],
            &[(20, -70), (90, -70)],
        ],
    );
    document
        .junctions
        .push(Junction::new(30, Point::new(20, -70)));
    (document.net_labels).push(NetLabel::new(31, Point::new(20, 80), "out"));
    let bus = Bus::new(
        32,
        vec![Point::new(60, -100), Point::new(60, -160)],
        Some(BusDeclaration::parse("D[0:3]").expect("a declaration")),
    )
    .expect("a bus");
    let tap = BusTap::new(
        33,
        &bus,
        Point::new(60, -100),
        Point::new(20, -100),
        BusSlice::parse("D[1]").expect("a member"),
        BusTapOrientation::Left,
    )
    .expect("a tap");
    document.buses.push(bus);
    document.bus_taps.push(tap);
    let nmos = crossed_nmos();
    let (now, was) = replace(&document, &[1], &nmos).expect("each wire goes around");
    assert_eq!(now, was);

    // The wire tool records no connection to the pin a wire is drawn to.
    let records = std::mem::take(&mut document.connections);
    let (now, was) = replace(&document, &[1], &nmos).expect("a drawn wire follows its pin");
    assert_eq!(now, was);
    document.connections = records;

    document.junctions[0].pos = Point::new(20, -40);
    assert!(matches!(
        replace(&document, &[1], &nmos),
        Err(SchematicReplacementError::FixedElectricalAnchor { terminal }) if terminal == "C"
    ));
}

/// Two pins that meet with no wire are connected too: the part is replaced
/// by one that can be placed with a pin in the same place, chosen for it like
/// a wired one's, and not by one whose pins cannot meet both its neighbours'.
#[test]
fn a_pin_that_stands_on_another_parts_pin_is_not_parted_from_it() {
    let resistors = [(1, 0), (2, 40), (3, -40)]
        .map(|(id, x)| part(id, ComponentType::Resistor, Point::new(x, 0)));
    let [one, two, _] = resistors.clone();
    let pair = drawing(vec![one, two], &[]);
    for kind in [ComponentType::Diode, ComponentType::Nmos] {
        let (now, was) = replace(&pair, &[1], &primitive(kind)).expect("one pin can stay");
        assert_eq!(now, was, "{kind:?}");
    }
    let row = drawing(resistors.into(), &[]);
    let (now, was) = replace(&row, &[1], &primitive(ComponentType::Diode))
        .expect("the diode's pins are as far apart as the resistor's");
    assert_eq!(now, was);
    assert_eq!(
        replace(&row, &[1], &primitive(ComponentType::NpnBjt)),
        Err(SchematicReplacementError::PinOnAnotherPin {
            terminal: "+".to_owned(),
            reference: "R1".to_owned(),
            other: "R3".to_owned(),
        })
    );
}
