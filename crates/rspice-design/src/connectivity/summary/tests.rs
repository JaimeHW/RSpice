//! The summary has the deck's nets: one per node, however the drawing reaches
//! it.

use super::*;
use crate::schematic::component_type::ComponentType;
use crate::schematic::net_label::NetLabel;
use crate::schematic::wire::Wire;
use rspice_design_model::Point;

fn placed(id: u64, kind: ComponentType, name: &str, pos: Point) -> Component {
    let mut component = Component::new(id, kind, pos);
    component.name = name.to_owned();
    component
}

fn terminal(component: &Component, index: usize) -> Point {
    terminal_positions_with_hierarchy(component, None)[index].1
}

/// A wire from `from` down to `to`'s height, then across to it.
fn elbow(id: u64, from: Point, to: Point) -> Wire {
    Wire::new(id, vec![from, Point::new(from.x, to.y), to])
}

fn ground_nets(nets: &[DesignNet]) -> Vec<&DesignNet> {
    nets.iter().filter(|net| net.name == "0").collect()
}

/// The nets read in counting order, as the Navigator lists them: a drawing's
/// net3 comes before its net10, not after it as text sorts.
#[test]
fn nets_read_in_counting_order() {
    let schematic = SchematicDocument {
        components: (1..=6)
            .map(|id| {
                placed(
                    id,
                    ComponentType::Resistor,
                    &format!("R{id}"),
                    Point::new(id as i32 * 400, 0),
                )
            })
            .collect(),
        ..SchematicDocument::default()
    };

    let names = design_nets(&schematic)
        .iter()
        .map(|net| net.name.clone())
        .collect::<Vec<_>>();
    let numbers = names
        .iter()
        .filter_map(|name| name.strip_prefix("net")?.parse::<u32>().ok())
        .collect::<Vec<_>>();
    assert!(numbers.len() >= 10, "{names:?}");
    assert!(numbers.is_sorted(), "{names:?}");
}

#[test]
fn separate_ground_symbols_are_one_ground_net() {
    let r1 = placed(1, ComponentType::Resistor, "R1", Point::new(0, 0));
    let r2 = placed(2, ComponentType::Resistor, "R2", Point::new(400, 0));
    let g1 = placed(3, ComponentType::Ground, "G1", Point::new(100, 300));
    let g2 = placed(4, ComponentType::Ground, "G2", Point::new(500, 300));
    let wires = vec![
        elbow(10, terminal(&r1, 1), terminal(&g1, 0)),
        elbow(11, terminal(&r2, 1), terminal(&g2, 0)),
    ];
    let schematic = SchematicDocument {
        components: vec![r1, r2, g1, g2],
        wires,
        ..SchematicDocument::default()
    };

    let nets = design_nets(&schematic);
    let grounds = ground_nets(&nets);
    assert_eq!(
        grounds.len(),
        1,
        "two ground symbols are the deck's one node 0, not two nets: {:?}",
        nets.iter().map(|net| &net.name).collect::<Vec<_>>()
    );
    let ground = grounds[0];
    assert_eq!(ground.class, NetClass::Ground);
    let mut wire_ids = ground.wire_ids.clone();
    wire_ids.sort_unstable();
    assert_eq!(
        wire_ids,
        vec![10, 11],
        "selecting ground lights every ground wire"
    );
    let mut members: Vec<u64> = ground
        .terminals
        .iter()
        .map(|terminal| terminal.component_id)
        .collect();
    members.sort_unstable();
    members.dedup();
    assert_eq!(members, vec![1, 2, 3, 4]);
}

#[test]
fn a_net_labelled_zero_is_the_ground_net() {
    let r1 = placed(1, ComponentType::Resistor, "R1", Point::new(0, 0));
    let r2 = placed(2, ComponentType::Resistor, "R2", Point::new(400, 0));
    let g1 = placed(3, ComponentType::Ground, "G1", Point::new(500, 300));
    let label_at = Point::new(100, 300);
    let wires = vec![
        elbow(10, terminal(&r1, 1), label_at),
        elbow(11, terminal(&r2, 1), terminal(&g1, 0)),
    ];
    let schematic = SchematicDocument {
        components: vec![r1, r2, g1],
        wires,
        net_labels: vec![NetLabel::new(20, label_at, "0")],
        ..SchematicDocument::default()
    };

    let nets = design_nets(&schematic);
    let grounds = ground_nets(&nets);
    assert_eq!(
        grounds.len(),
        1,
        "a `0` label names the node a ground symbol does: {:?}",
        nets.iter().map(|net| &net.name).collect::<Vec<_>>()
    );
    let mut wire_ids = grounds[0].wire_ids.clone();
    wire_ids.sort_unstable();
    assert_eq!(wire_ids, vec![10, 11]);
}

/// A converter placed from the shelf at its default settings.
fn converter(id: u64, stable_id: &str, name: &str, pos: Point) -> Component {
    use crate::schematic::converter_catalog::{
        conform_converter, converter_library_binding, converter_part,
    };
    let descriptor = converter_part(stable_id).expect("a shelved converter");
    let mut component = placed(id, ComponentType::CellInstance, name, pos)
        .with_library_cell(converter_library_binding(descriptor));
    conform_converter(&mut component).expect("the default settings");
    component
}

/// Where `component`'s pin `name` is.
fn pin_at(component: &Component, name: &str) -> Point {
    terminal_positions_with_hierarchy(component, None)
        .into_iter()
        .find(|(pin, _)| pin == name)
        .unwrap_or_else(|| panic!("{} has no pin {name}", component.name))
        .1
}

/// A wire from `from` across to halfway, down to `to`'s height, then across
/// to it: no leg runs along either part's row of pins.
fn jog(id: u64, from: Point, to: Point) -> Wire {
    let middle = (from.x + to.x) / 2;
    Wire::new(
        id,
        vec![
            from,
            Point::new(middle, from.y),
            Point::new(middle, to.y),
            to,
        ],
    )
}

/// The kind of the net `component`'s pin `pin` is on.
fn kind_at(nets: &[DesignNet], component: &Component, pin: &str) -> NetDomain {
    nets.iter()
        .find(|net| {
            net.terminals.iter().any(|terminal| {
                terminal.component_id == component.id && terminal.pin.eq_ignore_ascii_case(pin)
            })
        })
        .unwrap_or_else(|| panic!("no net on {}.{pin}", component.name))
        .domain
}

/// A converter's word is its code model's event ports: an ADC's bit wired
/// to a DAC's meets on a logic net, and a resistor on a bit makes a net the
/// run converts.
#[test]
fn a_converters_word_meets_on_a_logic_net() {
    let adc = converter(1, "rspice.converter.adc", "X1", Point::new(0, 0));
    let dac = converter(2, "rspice.converter.dac", "X2", Point::new(800, 0));
    let schematic = SchematicDocument {
        wires: vec![jog(10, pin_at(&adc, "D0"), pin_at(&dac, "D0"))],
        components: vec![adc.clone(), dac],
        ..SchematicDocument::default()
    };
    assert_eq!(
        kind_at(&design_nets(&schematic), &adc, "D0"),
        NetDomain::Logic
    );

    let r1 = placed(3, ComponentType::Resistor, "R1", Point::new(800, 800));
    let schematic = SchematicDocument {
        wires: vec![jog(10, pin_at(&adc, "D0"), terminal(&r1, 0))],
        components: vec![adc.clone(), r1],
        ..SchematicDocument::default()
    };
    assert_eq!(
        kind_at(&design_nets(&schematic), &adc, "D0"),
        NetDomain::Mixed(EventOnlyNetKind::Digital)
    );
}

/// A pin of a placed schematic takes the kind of its net inside the master,
/// as the flattened deck does: the master's port `en` reaches only a DAC's
/// bit, so the parent's net between an ADC's bit and that pin is a logic
/// net, not an electrical one.
#[test]
fn a_placed_schematics_pin_reads_the_kind_of_its_net_inside() {
    let port = placed(1, ComponentType::Port, "P1", Point::new(0, 0)).with_name_value("P1", "en");
    let inner = converter(2, "rspice.converter.dac", "X1", Point::new(800, 0));
    let master = SchematicDocument {
        wires: vec![jog(10, terminal(&port, 0), pin_at(&inner, "D0"))],
        components: vec![port, inner],
        ..SchematicDocument::default()
    };
    let mut binding = LibraryCellInstance::new("work", "blk", "schematic");
    binding.bind_interface(&[rspice_design_model::port::PortSpec {
        name: "en".to_owned(),
        direction: PortDirection::In,
    }]);
    let block =
        placed(5, ComponentType::CellInstance, "X2", Point::new(800, 0)).with_library_cell(binding);
    let driver = converter(6, "rspice.converter.adc", "X3", Point::new(0, 0));
    let top = SchematicDocument {
        wires: vec![jog(
            20,
            pin_at(&driver, "D0"),
            terminal_positions_with_hierarchy(&block, None)[0].1,
        )],
        components: vec![driver.clone(), block],
        ..SchematicDocument::default()
    };
    let buffers = HashMap::from([
        ("work/blk/schematic".to_owned(), master),
        ("work/top/schematic".to_owned(), top.clone()),
    ]);
    let nets = design_nets_with_hierarchy(&top, None, &HierarchySource::from_buffers(&buffers));
    assert_eq!(kind_at(&nets, &driver, "D0"), NetDomain::Logic);
}

/// A supply symbol makes its net a supply rail whatever the rail is called,
/// and a plain label does not, whatever it is called.
#[test]
fn the_supply_symbol_not_the_name_makes_a_supply_rail() {
    let rail = |id: u64, y: i32, name: &str, supply: bool| {
        let wire = Wire::new(id, vec![Point::new(0, y), Point::new(200, y)]);
        let pos = Point::new(100, y);
        let label = if supply {
            NetLabel::supply(
                id + 100,
                pos,
                name,
                crate::schematic::net_label::SupplyGlyph::Bar,
            )
        } else {
            NetLabel::new(id + 100, pos, name)
        };
        (wire, label)
    };
    let (wires, net_labels): (Vec<_>, Vec<_>) = [
        rail(1, 0, "VIO", true),
        rail(2, 100, "VBAT", true),
        rail(3, 200, "VDD", false),
        rail(4, 300, "vcc_ok", false),
    ]
    .into_iter()
    .unzip();
    let schematic = SchematicDocument {
        wires,
        net_labels,
        ..SchematicDocument::default()
    };

    let mut classes = design_nets(&schematic)
        .into_iter()
        .map(|net| (net.name.to_ascii_lowercase(), net.class))
        .collect::<Vec<_>>();
    classes.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        classes,
        [
            ("vbat".to_owned(), NetClass::Supply),
            ("vcc_ok".to_owned(), NetClass::Signal),
            ("vdd".to_owned(), NetClass::Signal),
            ("vio".to_owned(), NetClass::Supply),
        ]
    );
}
