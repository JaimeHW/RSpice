use std::collections::{BTreeMap, HashSet};

use rspice_design_model::Point;

use super::super::bus::{Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation};
use super::super::component::{Component, LibraryCellInstance};
use super::super::component_type::ComponentType;
use super::super::converter_catalog::{
    conform_converter, converter_library_binding, converter_parts,
};
use super::super::document::SchematicDocument;
use super::super::functional_catalog::{functional_library_binding, functional_parts};
use super::super::history::SchematicSnapshot;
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

/// `part` turned to one of its eight orientations, a named wire of `stub`
/// grid steps on each pin, and with `neighbour` another wire one step past
/// where the wires end or, past long ones, one step past the pins.
fn sheet(part: &Component, orientation: usize, stub: i32, neighbour: bool) -> SchematicDocument {
    let mut document = SchematicDocument::default();
    let grid = document.grid_size;
    let mut part = part.clone();
    part.rotation = [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270][orientation % 4];
    part.mirror_h = orientation >= 4;
    let pins = pins_of(&part);
    let mut wire = |points: Vec<Point>| {
        let id = 10 + document.wires.len() as u64;
        let name = format!("n{}", document.wires.len());
        (document.net_labels).push(NetLabel::new(100 + id, points[points.len() - 1], name));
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
/// net.
type Connected = (BTreeMap<(u64, String), String>, BTreeMap<String, Vec<u64>>);

fn connected(document: &SchematicDocument) -> Connected {
    let found = extract(document, symbol, |_| None);
    let pins = (found.terminals.iter())
        .filter(|terminal| terminal.attached)
        .map(|terminal| {
            let pin = (terminal.component_id, terminal.pin.clone());
            (pin, terminal.net_name.clone())
        })
        .collect();
    let nets = (found.nets.iter())
        .filter(|net| !net.wires.is_empty())
        .map(|net| {
            let mut wires = net.wires.clone();
            wires.sort_unstable();
            (net.spice_name(), wires)
        })
        .collect();
    (pins, nets)
}

/// Replaces the parts `ids` names with `target`, and gives what is connected
/// now, next to what was with each wired pin under the name of the one it
/// became. A refusal leaves the drawing as it was.
fn replace(
    document: &SchematicDocument,
    ids: &[u64],
    target: &SchematicReplacementTargetSpec,
) -> Result<(Connected, Connected), SchematicReplacementError> {
    let mut drawing = Schematic::from_document(document.clone());
    let version = drawing.topology_version();
    let authorities = (ids.iter())
        .map(|id| {
            let context = ReplacementContext {
                selected_component: Some(*id),
                topology_version: version,
            };
            let part = (document.components.iter())
                .find(|part| part.id == *id)
                .expect("a part of the drawing");
            let spec = SchematicReplacementSourceSpec::from_component(part)?
                .with_terminals(terminals(part));
            replacement_authority_with_spec(document, context, spec)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let review = review_replacement(document, version, &authorities, target)?;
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
    match drawing.replace_instances(&authorities, &review.target, &symbol) {
        Ok(_) => Ok((connected(drawing.document()), (pins, nets))),
        Err(why) => {
            assert!(SchematicSnapshot::capture(document).is_equal_document(drawing.document()));
            Err(why)
        }
    }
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
                (stub, neighbour, sheet(source, orientation, stub, neighbour))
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

/// Parts replaced together are each laid past what the ones before it left:
/// here every collector and emitter changes places with the other, between
/// two transistors that share a wire.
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
    let (now, was) = replace(&document, &[1, 2], &primitive(ComponentType::PnpBjt))
        .expect("each wire goes around");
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
    let pnp = primitive(ComponentType::PnpBjt);
    let (now, was) = replace(&document, &[1], &pnp).expect("each wire goes around");
    assert_eq!(now, was);

    // The wire tool records no connection to the pin a wire is drawn to.
    let records = std::mem::take(&mut document.connections);
    let (now, was) = replace(&document, &[1], &pnp).expect("a drawn wire follows its pin");
    assert_eq!(now, was);
    document.connections = records;

    document.junctions[0].pos = Point::new(20, -40);
    assert!(matches!(
        replace(&document, &[1], &pnp),
        Err(SchematicReplacementError::FixedElectricalAnchor { terminal }) if terminal == "C"
    ));
}

/// Two pins that meet with no wire are connected too: the part is not
/// replaced by one whose pins would leave the other's.
#[test]
fn a_pin_that_stands_on_another_parts_pin_is_not_parted_from_it() {
    let [mut one, two] = [(1, -20), (2, 20)]
        .map(|(id, x)| Component::new(id, ComponentType::Resistor, Point::new(x, 0)));
    one.name = "R1".to_owned();
    let document = drawing(vec![one, two], &[]);
    assert_eq!(
        replace(&document, &[1], &primitive(ComponentType::VoltageSource)),
        Err(SchematicReplacementError::ChangesConnections {
            reference: "R1".to_owned()
        })
    );
}
