//! What the names written on a drawing connect, proven on the deck: each
//! drawing is netlisted and solved, and read at the nets it names.

use std::collections::HashMap;

use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;
use rspice_design::connectivity::terminal_positions_with_hierarchy;
use rspice_design::hierarchy::HierarchySource;
use rspice_design::library::LibraryCatalog;
use rspice_design::schematic::bus::{Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation};
use rspice_design::schematic::component::{Component, LibraryCellInstance};
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::net_label::{NetLabel, SupplyGlyph};
use rspice_design::schematic::wire::Wire;
use rspice_design_model::Point;

use super::{NetlistDefect, NetlistResult, NetlistSourceData, generate_netlist_hierarchical};

/// A drawing whose parts stand apart, each pin on a wire of its own.
#[derive(Default, Clone)]
struct Sheet {
    document: SchematicDocument,
    next: u64,
}

impl Sheet {
    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Place `component` clear of every other part, and return its pins.
    fn place(&mut self, make: impl FnOnce(u64, Point) -> Component) -> Vec<Point> {
        let id = self.id();
        let column = i32::try_from(id).expect("a small drawing");
        let component = make(id, Point::new(400 * column, 0));
        let pins = terminal_positions_with_hierarchy(&component, None)
            .into_iter()
            .map(|(_, point)| point)
            .collect();
        self.document.components.push(component);
        pins
    }

    /// A two-pin part between two nets; a net of `""` leaves its pin unnamed.
    fn two(&mut self, kind: ComponentType, name: &str, value: &str, nets: [&str; 2]) -> [Point; 2] {
        let pins = self.place(|id, at| Component::new(id, kind, at).with_name_value(name, value));
        for (pin, net) in pins.iter().zip(nets) {
            if !net.is_empty() {
                self.label(*pin, net);
            }
        }
        [pins[0], pins[1]]
    }

    fn resistor(&mut self, name: &str, value: &str, nets: [&str; 2]) -> [Point; 2] {
        self.two(ComponentType::Resistor, name, value, nets)
    }

    fn source(&mut self, name: &str, value: &str, nets: [&str; 2]) -> [Point; 2] {
        self.two(ComponentType::VoltageSource, name, value, nets)
    }

    fn port(&mut self, name: &str) -> Point {
        self.place(|id, at| Component::new(id, ComponentType::Port, at).with_name_value("", name))
            [0]
    }

    /// Place a copy of the cell `sheet` draws, each pin on the net `nets`
    /// gives it, and return the pins in that order.
    fn cell(&mut self, name: &str, cell: &str, sheet: &Self, nets: &[(&str, &str)]) -> Vec<Point> {
        let mut binding = LibraryCellInstance::new("work", cell, "schematic");
        binding.terminal_order = nets.iter().map(|(pin, _)| (*pin).to_owned()).collect();
        binding.interface_bound = true;
        let id = self.id();
        let column = i32::try_from(id).expect("a small drawing");
        let component =
            Component::new(id, ComponentType::CellInstance, Point::new(400 * column, 0))
                .with_library_cell(binding)
                .with_name_value(name, cell);
        let libraries = LibraryCatalog::default();
        let buffers = HashMap::from([(format!("work/{cell}/schematic"), sheet.document.clone())]);
        let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
        let drawn = terminal_positions_with_hierarchy(&component, Some(&hierarchy));
        self.document.components.push(component);
        nets.iter()
            .map(|(pin, net)| {
                let at = drawn
                    .iter()
                    .find_map(|(name, point)| (name == pin).then_some(*point))
                    .unwrap_or_else(|| panic!("{cell} draws no pin {pin}: {drawn:?}"));
                if !net.is_empty() {
                    self.label(at, net);
                }
                at
            })
            .collect()
    }

    fn wire(&mut self, from: Point, to: Point) {
        let id = self.id();
        self.document
            .wires
            .push(Wire::new(id, vec![from, Point::new(from.x, to.y), to]));
    }

    /// A wire of its own, below every part, and a point on it to write on.
    fn stub(&mut self) -> Point {
        let id = self.id();
        let y = 1000 + 40 * i32::try_from(id).expect("a small drawing");
        self.document
            .wires
            .push(Wire::segment(id, Point::new(0, y), Point::new(100, y)));
        Point::new(50, y)
    }

    fn label(&mut self, at: Point, name: &str) {
        let id = self.id();
        self.document.net_labels.push(NetLabel::new(id, at, name));
    }

    fn supply(&mut self, at: Point, name: &str) {
        let id = self.id();
        self.document
            .net_labels
            .push(NetLabel::supply(id, at, name, SupplyGlyph::Bar));
    }

    /// Number the labels the other way round: the last placed becomes the
    /// oldest.
    fn with_labels_reversed(mut self) -> Self {
        let mut ids: Vec<u64> = self
            .document
            .net_labels
            .iter()
            .map(|label| label.id)
            .collect();
        ids.reverse();
        for (label, id) in self.document.net_labels.iter_mut().zip(ids) {
            label.id = id;
        }
        self
    }
}

/// `top` netlisted with `cells` as the project's other schematics.
fn netlisted(top: &Sheet, cells: &[(&str, &Sheet)]) -> NetlistResult {
    let libraries = LibraryCatalog::default();
    let buffers: HashMap<String, SchematicDocument> = cells
        .iter()
        .map(|(cell, sheet)| (format!("work/{cell}/schematic"), sheet.document.clone()))
        .chain([("work/top/schematic".to_owned(), top.document.clone())])
        .collect();
    let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
    generate_netlist_hierarchical(
        &top.document,
        &[],
        &hierarchy,
        &NetlistSourceData::fixture(),
    )
}

/// The voltage the deck of `top` solves to at each of `nodes`.
fn solved<const N: usize>(top: &Sheet, cells: &[(&str, &Sheet)], nodes: [&str; N]) -> [f64; N] {
    let generated = netlisted(top, cells);
    let text = &generated.netlist;
    assert!(
        generated.errors.is_empty(),
        "{:?}\n{text}",
        generated.errors
    );
    let deck = Netlist::parse(text).unwrap_or_else(|error| panic!("{error}\n{text}"));
    let bias = Engine::default()
        .run_dc_op(&deck)
        .unwrap_or_else(|error| panic!("{error}\n{text}"));
    nodes.map(|node| {
        bias.try_voltage_named(node)
            .unwrap_or_else(|| panic!("no node {node}\n{text}"))
    })
}

fn assert_volts<const N: usize>(found: [f64; N], expected: [f64; N], what: &str) {
    for (found, expected) in found.into_iter().zip(expected) {
        assert!(
            (found - expected).abs() < 1e-6,
            "{what}: {found} for {expected}"
        );
    }
}

/// The node `name` has at its second pin, read from its card.
fn second_node(netlist: &str, name: &str) -> String {
    netlist
        .lines()
        .find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next()? == name).then(|| words.nth(1).map(str::to_owned))?
        })
        .unwrap_or_else(|| panic!("no card {name}\n{netlist}"))
}

/// Two dividers hang on one supply. The first one's middle is not named, and
/// the second one's is labelled with the very name the netlist gives the
/// first: they stay two nets.
#[test]
fn a_label_spelled_like_an_automatic_name_is_a_net_of_its_own() {
    let drawn = |middle: &str| {
        let mut sheet = Sheet::default();
        sheet.source("V1", "10", ["in", "0"]);
        let upper = sheet.resistor("R1", "1k", ["in", ""]);
        let lower = sheet.resistor("R2", "1k", ["", "0"]);
        sheet.wire(upper[1], lower[0]);
        sheet.resistor("R3", "3k", ["in", middle]);
        sheet.resistor("R4", "1k", [middle, "0"]);
        sheet
    };
    let automatic = second_node(&netlisted(&drawn("mid"), &[]).netlist, "R1");
    assert!(automatic.starts_with("net"), "{automatic}");

    for label in [automatic.clone(), automatic.to_uppercase()] {
        let sheet = drawn(&label);
        let unnamed = second_node(&netlisted(&sheet, &[]).netlist, "R1");
        assert!(
            !unnamed.eq_ignore_ascii_case(&label),
            "{unnamed} and {label}"
        );
        assert_volts(solved(&sheet, &[], [&unnamed, &label]), [5.0, 2.5], &label);
    }
}

/// Two rails tied by a wire that carries both names are one net at every
/// place either name is written, whichever label is the oldest.
#[test]
fn every_wire_of_two_tied_names_is_on_the_one_net() {
    let mut sheet = Sheet::default();
    sheet.source("V1", "3", ["VDDA", "0"]);
    let tie = sheet.stub();
    sheet.label(tie, "VDDA");
    sheet.label(tie, "VDDD");
    sheet.resistor("R1", "1k", ["VDDD", "out"]);
    sheet.resistor("R2", "2k", ["out", "0"]);
    for (order, sheet) in [
        ("as drawn", sheet.clone()),
        ("reversed", sheet.with_labels_reversed()),
    ] {
        assert_volts(solved(&sheet, &[], ["out"]), [2.0], order);
    }
}

/// A cell's pin keeps its net when an inner name joins its wire to another,
/// whichever label is the older.
#[test]
fn a_pin_stays_on_its_net_when_a_label_joins_it_to_another_wire() {
    let mut cell = Sheet::default();
    cell.resistor("R1", "1k", ["vin", "0"]);
    let pin = cell.port("IN");
    cell.label(pin, "vin");
    let mut top = Sheet::default();
    top.source("V1", "2", ["a", "0"]);
    top.resistor("RS", "1k", ["a", "b"]);
    top.cell("X1", "leg", &cell, &[("IN", "b")]);
    for (order, cell) in [
        ("as drawn", cell.clone()),
        ("reversed", cell.with_labels_reversed()),
    ] {
        assert_volts(solved(&top, &[("leg", &cell)], ["b"]), [1.0], order);
    }
}

/// A supply symbol supplies its net in every cell, also where the net has a
/// local name that is older than the symbol.
#[test]
fn a_supply_reaches_a_net_that_also_has_a_local_name() {
    let mut cell = Sheet::default();
    cell.port("OUT");
    cell.resistor("R1", "1k", ["vlogic", "OUT"]);
    let rail = cell.stub();
    cell.label(rail, "vlogic");
    cell.supply(rail, "VDD");
    let mut top = Sheet::default();
    let source = top.source("V1", "5", ["", "0"]);
    top.supply(source[0], "VDD");
    top.resistor("RL", "4k", ["out", "0"]);
    top.cell("X1", "leg", &cell, &[("OUT", "out")]);
    for (order, cell) in [
        ("as drawn", cell.clone()),
        ("reversed", cell.with_labels_reversed()),
    ] {
        assert_volts(solved(&top, &[("leg", &cell)], ["out"]), [4.0], order);
    }
}

/// A bit of a bus tied to ground is ground at the vector pin that takes the
/// bus too.
#[test]
fn a_bus_bit_tied_to_ground_is_ground_at_a_vector_pin() {
    let mut cell = Sheet::default();
    let bus = Bus::new(
        900,
        vec![Point::new(0, 500), Point::new(200, 500)],
        Some(BusDeclaration::parse("m[1:0]").expect("declaration")),
    )
    .expect("a bus");
    let port = cell.port("m[1:0]");
    let mut from_port = bus.clone();
    from_port.id = 901;
    from_port.points = vec![port, Point::new(port.x, 500), Point::new(200, 500)];
    for (id, bit, x) in [(910, "m[1]", 40), (911, "m[0]", 80)] {
        let end = Point::new(x, 520);
        cell.document.bus_taps.push(
            BusTap::new(
                id,
                &bus,
                Point::new(x, 500),
                end,
                BusSlice::parse(bit).expect("a bit"),
                BusTapOrientation::Down,
            )
            .expect("a tap"),
        );
        cell.document
            .wires
            .push(Wire::segment(id + 10, end, Point::new(x, 540)));
    }
    cell.document.buses.extend([bus, from_port]);
    cell.resistor("R1", "1k", ["m[1]", "0"]);
    cell.resistor("R0", "1k", ["m[0]", "0"]);

    let mut top = Sheet::default();
    top.source("V1", "2", ["a", "0"]);
    top.resistor("RS", "1k", ["a", "hi"]);
    let pin = top.cell("X1", "leg", &cell, &[("m[1:0]", "")])[0];
    let bus = Bus::new(
        900,
        vec![pin, Point::new(pin.x, 600), Point::new(0, 600)],
        Some(BusDeclaration::parse("w[1:0]").expect("declaration")),
    )
    .expect("a bus");
    for (id, bit, x) in [(910, "w[1]", 40), (911, "w[0]", 80)] {
        let end = Point::new(x, 620);
        top.document.bus_taps.push(
            BusTap::new(
                id,
                &bus,
                Point::new(x, 600),
                end,
                BusSlice::parse(bit).expect("a bit"),
                BusTapOrientation::Down,
            )
            .expect("a tap"),
        );
        top.document
            .wires
            .push(Wire::segment(id + 10, end, Point::new(x, 640)));
    }
    top.document.buses.push(bus);
    // Bit 1 is pulled up through RS; bit 0 stands on a ground symbol.
    top.resistor("RB", "1m", ["hi", "w[1]"]);
    let ground = top.place(|id, at| Component::new(id, ComponentType::Ground, at))[0];
    top.wire(ground, Point::new(80, 640));

    let generated = netlisted(&top, &[("leg", &cell)]);
    assert_eq!(
        generated
            .netlist
            .lines()
            .find(|line| line.starts_with("X1 "))
            .map(str::trim_end),
        Some("X1 w#1 0 leg"),
        "{}",
        generated.netlist
    );
    assert_volts(solved(&top, &[("leg", &cell)], ["hi"]), [1.0], "bit 1");
}

/// Two pins of a cell on one net cannot both be connected, so the deck is
/// refused by the names of both.
#[test]
fn two_pins_on_one_net_of_a_cell_are_refused_by_name() {
    let mut cell = Sheet::default();
    let (vss, vsub) = (cell.port("VSS"), cell.port("VSUB"));
    cell.wire(vss, vsub);
    cell.resistor("R1", "1k", ["VSS", "0"]);
    let mut top = Sheet::default();
    top.source("V1", "1", ["a", "0"]);
    top.cell("X1", "leg", &cell, &[("VSS", "a"), ("VSUB", "b")]);
    top.resistor("R1", "1k", ["b", "0"]);

    let generated = netlisted(&top, &[("leg", &cell)]);

    let tied: Vec<_> = generated
        .defects
        .iter()
        .filter_map(|defect| match defect {
            NetlistDefect::PortsTiedTogether { port, other, .. } => {
                Some((other.as_str(), port.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(tied, [("VSS", "VSUB")], "{:?}", generated.errors);
    assert_eq!(generated.errors.len(), 1, "{:?}", generated.errors);
}

/// Two supplies wired together at the top are one node only where no cell
/// writes the name that lost. A cell that does would be cut off, so the deck
/// is refused.
#[test]
fn a_supply_wired_to_another_is_refused_where_a_cell_uses_it_alone() {
    let top = |cell_supply: &str| {
        let mut cell = Sheet::default();
        cell.port("OUT");
        let load = cell.resistor("R1", "1k", ["", "OUT"]);
        cell.supply(load[0], cell_supply);
        let mut top = Sheet::default();
        let source = top.source("V1", "5", ["", "0"]);
        top.supply(source[0], "VDD");
        top.supply(source[0], "VCC");
        top.resistor("RL", "4k", ["out", "0"]);
        top.cell("X1", "leg", &cell, &[("OUT", "out")]);
        (top, cell)
    };
    let (sheet, cell) = top("VDD");
    assert_volts(solved(&sheet, &[("leg", &cell)], ["out"]), [4.0], "VDD");

    let (sheet, cell) = top("VCC");
    let errors = netlisted(&sheet, &[("leg", &cell)]).errors;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("'VCC!' is wired to 'VDD!'") && errors[0].contains("work/leg"),
        "{errors:?}"
    );
}

/// A supply on a cell's own pin is right while every copy's pin comes to one
/// net, and refused when two copies would join two nets through it.
#[test]
fn a_supply_on_a_pin_is_refused_only_where_copies_would_join_two_nets() {
    let mut cell = Sheet::default();
    let pin = cell.port("VDD");
    cell.supply(pin, "VDD");
    cell.resistor("R1", "1k", ["VDD", "0"]);
    let top = |second: &str| {
        let mut top = Sheet::default();
        top.source("V1", "2", ["a", "0"]);
        top.resistor("RS", "500", ["a", "rail"]);
        top.resistor("RT", "500", ["a", "other"]);
        top.cell("X1", "leg", &cell, &[("VDD", "rail")]);
        top.cell("X2", "leg", &cell, &[("VDD", second)]);
        top
    };
    assert_volts(
        solved(&top("rail"), &[("leg", &cell)], ["rail"]),
        [1.0],
        "one rail",
    );
    let errors = netlisted(&top("other"), &[("leg", &cell)]).errors;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("copies of it"), "{errors:?}");
}
