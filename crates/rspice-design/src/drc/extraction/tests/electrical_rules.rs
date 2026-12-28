//! The electrical rules a drawing is judged by beyond its attachment.
//!
//! Each rule is first held against circuits that work and must leave it
//! silent — a CMOS op-amp, a resistor divider, an RC with a coupling capacitor
//! and a body-biased MOSFET — and only then shown to fire, flat and one level
//! down. Every input goes through the extraction, so a rule is judged on the
//! nodes the deck writes.

use super::*;

/// A design checked with every rule on, the way the run gate checks it.
fn checked(top: &SchematicDocument, views: &HashMap<String, SchematicDocument>) -> DrcResult {
    let libraries = LibraryCatalog::default();
    let hierarchy = HierarchySource::from_workspace(&libraries, views);
    run_check_with_hierarchy(top, &hierarchy, DrcConfig::default())
}

/// One conductor per bit of the bus, even for a reversed or renamed port.
/// Leave off the second module to exercise a genuinely floating bus.
fn rx_bus(second: Option<(&str, PortDirection)>) -> SchematicDocument {
    use crate::schematic::bus::{Bus, BusDeclaration};

    let cell = |id, name: &str, pin: &str, direction| {
        let mut binding = LibraryCellInstance::new("work", "amp", "verilog");
        binding.bind_interface(&[PortSpec {
            name: pin.to_owned(),
            direction,
        }]);
        part(id, ComponentType::CellInstance, name).with_library_cell(binding)
    };
    let driver = cell(1, "X1", "rx[7:0]", PortDirection::Out);
    let (pin, direction) = second.unwrap_or(("data[0:7]", PortDirection::In));
    let load = cell(2, "X2", pin, direction);
    let bus = Bus::segment(
        500,
        driver.terminal_positions()[0].1,
        load.terminal_positions()[0].1,
        Some(BusDeclaration::parse("RX[7:0]").unwrap()),
    )
    .unwrap();
    SchematicDocument {
        components: if second.is_some() {
            vec![driver, load]
        } else {
            vec![driver]
        },
        buses: vec![bus],
        ..SchematicDocument::default()
    }
}

#[test]
fn vector_pins_are_checked_on_the_bus_bits_instead_of_phantom_scalar_nodes() {
    let libraries = digital_amp_library();
    let views = buffers([]);
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);
    let check = |sheet: SchematicDocument| {
        run_check_with_hierarchy(&sheet, &hierarchy, DrcConfig::default())
    };
    let pair = check(rx_bus(Some(("data[0:7]", PortDirection::In))));
    assert!(
        of_type(&pair, DrcViolationType::FloatingNode).is_empty(),
        "{:?}",
        pair.violations()
    );
    let narrow = check(rx_bus(Some(("data[3:0]", PortDirection::In))));
    assert_eq!(
        of_type(&narrow, DrcViolationType::VectorWidthMismatch).len(),
        1,
        "{:?}",
        narrow.violations()
    );
    // A rejected join must not count as a load, even for the four bits
    // whose indices happen to match.
    assert_eq!(of_type(&narrow, DrcViolationType::FloatingNode).len(), 8);

    let drivers = check(rx_bus(Some(("data[0:7]", PortDirection::Out))));
    assert_eq!(
        of_type(&drivers, DrcViolationType::DuplicateBusMemberDriver).len(),
        8,
        "{:?}",
        drivers.violations()
    );

    let mut single = rx_bus(None);
    // One load on bit 3 binds only that lane. The others remain floating.
    let load = labelled(vec![between(
        3,
        ComponentType::Resistor,
        "R3",
        "RX[3]",
        "0",
    )]);
    single.components.extend(load.components);
    single.net_labels.extend(load.net_labels);
    let result = check(single);
    let floating = of_type(&result, DrcViolationType::FloatingNode);
    assert_eq!(floating.len(), 7, "{:?}", result.violations());
    assert!(
        floating
            .iter()
            .all(|finding| finding.message.contains("RX[") && !finding.message.contains("RX[3]"))
    );
}

/// A MOSFET with each named terminal on the node beside it.
fn mos(
    id: u64,
    kind: ComponentType,
    name: &str,
    nodes: [&'static str; 4],
) -> (Component, Vec<(&'static str, &'static str)>) {
    let pins = ["D", "G", "S", "B"];
    (part(id, kind, name), pins.into_iter().zip(nodes).collect())
}

/// A two-terminal part from `plus` to `minus`.
fn between(
    id: u64,
    kind: ComponentType,
    name: &str,
    plus: &'static str,
    minus: &'static str,
) -> (Component, Vec<(&'static str, &'static str)>) {
    (part(id, kind, name), vec![("+", plus), ("-", minus)])
}

/// A two-stage CMOS op-amp: an NMOS pair on a tail source into a PMOS mirror,
/// a PMOS second stage with its NMOS sink, Miller compensation, a load, and
/// its supply, bias and inputs. Every bulk is tied, the NMOS ones to ground
/// whatever their source, the PMOS ones to the supply.
fn cmos_op_amp() -> SchematicDocument {
    labelled(vec![
        mos(1, ComponentType::Nmos, "M1", ["x", "inp", "tail", "0"]),
        mos(2, ComponentType::Nmos, "M2", ["y", "inn", "tail", "0"]),
        mos(3, ComponentType::Pmos, "M3", ["x", "x", "vdd", "vdd"]),
        mos(4, ComponentType::Pmos, "M4", ["y", "x", "vdd", "vdd"]),
        mos(5, ComponentType::Nmos, "M5", ["tail", "bias", "0", "0"]),
        mos(6, ComponentType::Pmos, "M6", ["out", "y", "vdd", "vdd"]),
        mos(7, ComponentType::Nmos, "M7", ["out", "bias", "0", "0"]),
        mos(8, ComponentType::Nmos, "M8", ["bias", "bias", "0", "0"]),
        between(9, ComponentType::Capacitor, "CC", "y", "out"),
        between(10, ComponentType::Capacitor, "CL", "out", "0"),
        between(11, ComponentType::CurrentSource, "IBIAS", "vdd", "bias"),
        between(12, ComponentType::VoltageSource, "VDD", "vdd", "0"),
        between(13, ComponentType::VoltageSource, "VINP", "inp", "0"),
        between(14, ComponentType::VoltageSource, "VINN", "inn", "0"),
    ])
}

fn resistor_divider() -> SchematicDocument {
    labelled(vec![
        between(1, ComponentType::VoltageSource, "V1", "vin", "0"),
        between(2, ComponentType::Resistor, "R1", "vin", "mid"),
        between(3, ComponentType::Resistor, "R2", "mid", "0"),
    ])
}

/// An RC low-pass whose output is AC-coupled into a load, so one node is
/// reached from the source only through a capacitor.
fn rc_with_coupling_capacitor() -> SchematicDocument {
    labelled(vec![
        between(1, ComponentType::VoltageSourceSin, "V1", "vin", "0"),
        between(2, ComponentType::Resistor, "R1", "vin", "a"),
        between(3, ComponentType::Capacitor, "C1", "a", "0"),
        between(4, ComponentType::Capacitor, "CC", "a", "b"),
        between(5, ComponentType::Resistor, "RL", "b", "0"),
    ])
}

/// A common-source NMOS whose bulk sits on a negative rail of its own rather
/// than on its source: deliberate body bias.
fn body_biased_mos() -> SchematicDocument {
    labelled(vec![
        mos(1, ComponentType::Nmos, "M1", ["out", "gate", "0", "vbb"]),
        between(2, ComponentType::Resistor, "RD", "vdd", "out"),
        between(3, ComponentType::VoltageSource, "VDD", "vdd", "0"),
        between(4, ComponentType::VoltageSource, "VG", "gate", "0"),
        between(5, ComponentType::VoltageSource, "VBB", "0", "vbb"),
    ])
}

fn working_circuits() -> [(&'static str, SchematicDocument); 4] {
    [
        ("CMOS op-amp", cmos_op_amp()),
        ("resistor divider", resistor_divider()),
        ("RC with a coupling capacitor", rc_with_coupling_capacitor()),
        ("body-biased MOSFET", body_biased_mos()),
    ]
}

/// The findings about a circuit that works must not exist: none of the
/// rules here, no open terminal and no floating node.
#[test]
fn working_circuits_raise_no_electrical_finding() {
    for (circuit, drawing) in working_circuits() {
        let result = checked(&drawing, &buffers([]));
        let wrong = result
            .violations()
            .iter()
            .filter(|finding| {
                matches!(
                    finding.violation_type,
                    DrcViolationType::UndrivenNet
                        | DrcViolationType::UnconnectedPin
                        | DrcViolationType::UndrivenInput
                        | DrcViolationType::FloatingNode
                        | DrcViolationType::MissingGround
                        | DrcViolationType::SourceToSource
                        | DrcViolationType::SplitGlobalNet
                )
            })
            .collect::<Vec<_>>();
        assert!(wrong.is_empty(), "{circuit}: {wrong:?}");
    }
}

/// The common-source stage with its bulk left open.
fn open_bulk_stage() -> SchematicDocument {
    labelled(vec![
        (
            part(1, ComponentType::Nmos, "M1"),
            vec![("D", "out"), ("G", "gate"), ("S", "0")],
        ),
        between(2, ComponentType::Resistor, "RD", "vdd", "out"),
        between(3, ComponentType::VoltageSource, "VDD", "vdd", "0"),
        between(4, ComponentType::VoltageSource, "VG", "gate", "0"),
    ])
}

/// The findings located at one terminal of the drawing, wherever it is
/// stated.
fn at_terminal<'a>(result: &'a DrcResult, pin: &str) -> Vec<&'a DrcViolation> {
    result
        .violations()
        .iter()
        .filter(|finding| {
            let location = match &finding.location {
                DrcLocation::InsideInstance { inner, .. } => inner.as_ref(),
                location => location,
            };
            matches!(location, DrcLocation::Terminal { pin_name, .. } if pin_name == pin)
        })
        .collect()
}

const OPEN_BULK: &str =
    "Bulk pin M1.B is not connected; tie it to the source or to its well or substrate rail";

/// An open bulk is one open terminal, stated once with where to tie it. The
/// deck writes it as a node only the device's junctions reach and the engine
/// solves it, so it stays a warning, and its node is not reported again as
/// floating.
#[test]
fn an_open_bulk_is_one_open_pin_that_says_where_to_tie_it() {
    let result = checked(&open_bulk_stage(), &buffers([]));
    let bulk = at_terminal(&result, "B");
    assert_eq!(bulk.len(), 1, "{:?}", result.violations());
    assert_eq!(bulk[0].violation_type, DrcViolationType::UnconnectedPin);
    assert_eq!(bulk[0].severity, DrcSeverity::Warning);
    assert_eq!(bulk[0].message, OPEN_BULK);
    assert!(
        of_type(&result, DrcViolationType::FloatingNode).is_empty(),
        "{:?}",
        result.violations()
    );

    // An SOI device's fourth node is its substrate; its body tie may float.
    let soi = labelled(vec![
        (
            part(1, ComponentType::NmosSoi, "M1"),
            vec![("D", "vdd"), ("G", "vdd"), ("S", "0")],
        ),
        between(2, ComponentType::VoltageSource, "VDD", "vdd", "0"),
    ]);
    let result = checked(&soi, &buffers([]));
    let messages = |pin: &str| {
        at_terminal(&result, pin)
            .iter()
            .map(|finding| finding.message.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        messages("E"),
        ["Bulk pin M1.E is not connected; tie it to the source or to its well or substrate rail"]
    );
    assert_eq!(messages("P"), ["Pin M1.P is not connected"]);

    // A bulk on its own rail is body bias, which nothing judges.
    let result = checked(&body_biased_mos(), &buffers([]));
    assert!(
        at_terminal(&result, "B").is_empty(),
        "{:?}",
        result.violations()
    );
}

/// Inside a placed cell, the open bulk is stated at the occurrence.
#[test]
fn an_open_bulk_below_the_subject_is_stated_inside_its_occurrence() {
    let views = buffers([("stage", open_bulk_stage())]);
    let top = SchematicDocument {
        components: vec![instance(1, "X1", "stage")],
        ..SchematicDocument::default()
    };
    let result = checked(&top, &views);
    let bulk = at_terminal(&result, "B");
    assert_eq!(bulk.len(), 1, "{:?}", result.violations());
    assert_eq!(bulk[0].message, OPEN_BULK);
    let DrcLocation::InsideInstance { path, view, .. } = &bulk[0].location else {
        panic!("stated inside the occurrence: {:?}", bulk[0].location);
    };
    assert_eq!(
        (path.to_string(), view.key()),
        ("/X1".to_owned(), "work/stage/schematic".to_owned())
    );
}

/// An instance of `amp`, whose one port `A` its master declares an input.
fn input_cell(id: u64, name: &str) -> Component {
    let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
    binding.bind_interface(&[PortSpec {
        name: "A".to_owned(),
        direction: PortDirection::In,
    }]);
    Component::new(
        id,
        ComponentType::CellInstance,
        Point::new(400 * id as i32, 0),
    )
    .with_library_cell(binding)
    .with_name_value(name, "amp")
}

/// The master `amp`: an input port loaded by a resistor to ground.
fn amp() -> SchematicDocument {
    let mut amp = labelled(vec![between(2, ComponentType::Resistor, "RIN", "A", "0")]);
    amp.components.push(port(1, "A", "in"));
    amp
}

/// [`labelled`], with each instance's terminals where its master's symbol
/// puts them — the geometry the check itself reads.
fn labelled_over(
    views: &HashMap<String, SchematicDocument>,
    parts: Vec<(Component, Vec<(&'static str, &'static str)>)>,
) -> SchematicDocument {
    let libraries = LibraryCatalog::default();
    let hierarchy = HierarchySource::from_workspace(&libraries, views);
    let mut document = SchematicDocument::default();
    for (component, nodes) in parts {
        let terminals = terminal_positions_with_hierarchy(&component, Some(&hierarchy));
        for (index, (pin, node)) in (0_u64..).zip(nodes) {
            let point = terminals
                .iter()
                .find_map(|(name, point)| (name == pin).then_some(*point))
                .unwrap_or_else(|| panic!("{} has a terminal {pin}", component.name));
            document
                .net_labels
                .push(NetLabel::new(component.id * 100 + index, point, node));
        }
        document.components.push(component);
    }
    document
}

/// The views that hold `amp`.
fn amp_views() -> HashMap<String, SchematicDocument> {
    buffers([("amp", amp())])
}

/// Two inputs tied together on `node`, and whatever else the net is given.
fn tied_inputs(
    node: &'static str,
    beside: Vec<(Component, Vec<(&'static str, &'static str)>)>,
) -> SchematicDocument {
    let mut parts = vec![
        (input_cell(1, "X1"), vec![("A", node)]),
        (input_cell(2, "X2"), vec![("A", node)]),
    ];
    parts.extend(beside);
    labelled_over(&amp_views(), parts)
}

/// A net of declared inputs and nothing else has nothing to drive it, and
/// that is the net's finding, not one per input.
#[test]
fn inputs_tied_together_with_nothing_to_drive_them_are_an_undriven_net() {
    let result = checked(&tied_inputs("sense", Vec::new()), &amp_views());
    let undriven = of_type(&result, DrcViolationType::UndrivenNet);
    assert_eq!(undriven.len(), 1, "{:?}", result.violations());
    assert_eq!(undriven[0].severity, DrcSeverity::Error);
    assert_eq!(
        undriven[0].message,
        "Net 'sense' joins 2 declared inputs and nothing drives it: X1.A, X2.A"
    );
    assert_eq!(
        undriven[0].location,
        DrcLocation::Node {
            net_name: "sense".to_owned(),
            terminals: Vec::new(),
        }
    );
    assert_eq!(undriven[0].related_items(), ["X1.A", "X2.A"]);
    assert!(
        undriven[0]
            .related
            .iter()
            .all(|input| input.relation == DrcRelation::Input),
        "{:?}",
        undriven[0].related
    );
    for already in [
        DrcViolationType::UndrivenInput,
        DrcViolationType::FloatingNode,
    ] {
        assert!(
            of_type(&result, already).is_empty(),
            "{:?}",
            result.violations()
        );
    }
}

/// Anything but another input drives the net: a passive to a rail, a source,
/// a port the parent drives, a global another cellview may drive. One input
/// alone is an open-ended node, which is already said as that.
#[test]
fn a_net_with_anything_but_inputs_on_it_is_driven() {
    let views = amp_views();
    let undriven = |drawing: SchematicDocument| {
        let result = checked(&drawing, &views);
        of_type(&result, DrcViolationType::UndrivenNet)
            .into_iter()
            .map(|finding| finding.message.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        undriven(tied_inputs(
            "sense",
            vec![between(3, ComponentType::Resistor, "RB", "sense", "0")]
        )),
        Vec::<String>::new()
    );
    assert_eq!(
        undriven(tied_inputs(
            "sense",
            vec![between(3, ComponentType::VoltageSource, "VS", "sense", "0")]
        )),
        Vec::<String>::new()
    );
    let mut ported = tied_inputs("sense", Vec::new());
    ported.components.push(port(3, "sense", "in"));
    assert_eq!(undriven(ported), Vec::<String>::new());
    // A global is declared by a label in the project's views, so the drawing
    // that labels it is one of them.
    let global = buffers([("amp", amp()), ("top", tied_inputs("sense!", Vec::new()))]);
    let result = checked(&global["work/top/schematic"], &global);
    assert!(
        of_type(&result, DrcViolationType::UndrivenNet).is_empty(),
        "{:?}",
        result.violations()
    );
    assert_eq!(
        undriven(labelled_over(
            &views,
            vec![(input_cell(1, "X1"), vec![("A", "lonely")])]
        )),
        Vec::<String>::new()
    );
}

/// Two inputs wired together and tapped off bit 3 of a typed bus, with a
/// source at `bit` when one is given, drawn by its label.
fn inputs_tapped_off_a_bus(source: Option<&'static str>) -> SchematicDocument {
    use crate::schematic::bus::{Bus, BusTap, BusTapOrientation};
    use rspice_design_model::bus::{BusDeclaration, BusSlice};

    let views = amp_views();
    let beside = source
        .map(|bit| vec![between(3, ComponentType::VoltageSource, "VD", bit, "0")])
        .unwrap_or_default();
    let mut drawing = labelled_over(&views, beside);
    let libraries = LibraryCatalog::default();
    let hierarchy = HierarchySource::from_workspace(&libraries, &views);
    let inputs = [input_cell(1, "X1"), input_cell(2, "X2")];
    let [first, second] = inputs.each_ref().map(|input| {
        terminal_positions_with_hierarchy(input, Some(&hierarchy))
            .into_iter()
            .find_map(|(pin, point)| (pin == "A").then_some(point))
            .expect("the input has its terminal")
    });
    drawing.components.extend(inputs);
    drawing.wires.push(Wire::segment(500, first, second));
    let bus_point = Point::new(first.x, first.y - 200);
    let bus = Bus::new(
        501,
        vec![
            Point::new(first.x - 400, bus_point.y),
            Point::new(first.x + 400, bus_point.y),
        ],
        Some(BusDeclaration::parse("DATA[7:0]").expect("a declaration")),
    )
    .expect("a bus");
    let tap = BusTap::new(
        502,
        &bus,
        bus_point,
        first,
        BusSlice::parse("DATA[3]").expect("a slice"),
        BusTapOrientation::Down,
    )
    .expect("a tap on the bus");
    drawing.buses.push(bus);
    drawing.bus_taps.push(tap);
    drawing
}

/// A tap joins the scalar net it lands on to the bus bit it selects, so the
/// inputs it feeds are on that bit: driven where anything drives the bit,
/// here a source drawn by the bit's member name, and an undriven net only
/// where nothing does.
#[test]
fn inputs_tapped_off_a_driven_bus_bit_are_driven() {
    let undriven = |drawing: SchematicDocument| {
        let result = checked(&drawing, &amp_views());
        of_type(&result, DrcViolationType::UndrivenNet)
            .into_iter()
            .map(|finding| finding.message.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        undriven(inputs_tapped_off_a_bus(Some("DATA[3]"))),
        Vec::<String>::new()
    );
    assert_eq!(
        undriven(inputs_tapped_off_a_bus(None)),
        ["Net 'DATA[3]' joins 2 declared inputs and nothing drives it: X1.A, X2.A"]
    );
}

/// Inside a placed cell, the undriven net is stated at the occurrence.
#[test]
fn an_undriven_net_below_the_subject_is_stated_inside_its_occurrence() {
    let views = buffers([("amp", amp()), ("pair", tied_inputs("sense", Vec::new()))]);
    let top = SchematicDocument {
        components: vec![instance(1, "XP", "pair")],
        ..SchematicDocument::default()
    };
    let result = checked(&top, &views);
    let undriven = of_type(&result, DrcViolationType::UndrivenNet);
    assert_eq!(undriven.len(), 1, "{:?}", result.violations());
    let DrcLocation::InsideInstance { path, view, inner } = &undriven[0].location else {
        panic!("stated inside the occurrence: {:?}", undriven[0].location);
    };
    assert_eq!(
        (path.to_string(), view.key(), inner.as_ref().clone()),
        (
            "/XP".to_owned(),
            "work/pair/schematic".to_owned(),
            DrcLocation::Node {
                net_name: "sense".to_owned(),
                terminals: Vec::new(),
            }
        )
    );
}
