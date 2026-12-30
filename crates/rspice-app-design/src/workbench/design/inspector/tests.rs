//! Tests for inspector editing contracts.
//!
//! The cases pin that an inline edit session folds all its keystrokes into one
//! undo entry and that choosing the default section removes the instance
//! override rather than writing it.

use rspice_ui_kit::raster::HeadlessContext as _;
#[cfg(test)]
mod off_sheet_connectors;

use super::*;
#[cfg(test)]
use crate::schematic::view::scene::device_engine_name;
#[cfg(test)]
use crate::schematic::view::sheet_visibility::SheetScope;
use crate::state::Point;
#[cfg(test)]
use crate::state::{
    Cell, Library, LibraryCellInstance, NetLabel, PortDirection, SchematicProbe, View, ViewType,
    Wire,
};
#[cfg(test)]
use crate::workbench::design::test_host::DesignTestHost;
#[cfg(test)]
use crate::workbench::docks::inspector::shared::{
    checks_status, sheet_floating_net_findings, sheet_open_pin_findings,
};
#[cfg(test)]
use rspice_design::drc::DrcSeverity;

/// A resistor and a capacitor placed on the model's sheet.
pub fn seed_two_components(model: &mut crate::workbench::app_state::Model) {
    model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(0, 0));
    model
        .schematic
        .add_component(ComponentType::Capacitor, Point::new(40, 0));
}

#[cfg(test)]
pub(crate) fn state_with_two_components() -> DesignTestHost {
    let mut state = DesignTestHost::default();
    seed_two_components(&mut state.model);
    state
}

pub fn accesskit_nodes(
    mut add_contents: impl FnMut(&mut egui::Ui),
) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    ctx.run_headless(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| add_contents(ui));
    })
    .platform_output
    .accesskit_update
    .expect("AccessKit tree update")
    .nodes
}

/// Everything one inspector panel paints, at the dock's real width.
#[cfg(not(target_arch = "wasm32"))]
pub fn painted_panel(mut contents: impl FnMut(&mut Ui)) -> String {
    fn walk(shape: &egui::epaint::Shape, into: &mut String) {
        match shape {
            egui::epaint::Shape::Text(painted) => {
                into.push_str(&painted.galley.job.text);
                into.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    walk(shape, into);
                }
            }
            _ => {}
        }
    }

    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let output = ctx.run_headless(Default::default(), |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                ui.set_width(312.0);
                contents(ui);
            });
    });
    let mut text = String::new();
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut text);
    }
    text
}

#[test]
fn an_empty_selection_inspects_the_sheet() {
    let state = DesignTestHost::default();
    assert_eq!(subject(&state.model, &[]), DesignSubject::Sheet);
}

#[test]
fn one_instance_beats_the_set_and_several_fall_through_to_multi() {
    let mut state = state_with_two_components();
    let ids: Vec<u64> = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .map(|component| component.id)
        .collect();

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(ids[0]);
    assert_eq!(subject(&state.model, &[]), DesignSubject::Component(ids[0]));

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(ids[1]);
    assert_eq!(subject(&state.model, &[]), DesignSubject::Multi);
}

#[test]
fn one_probe_has_its_own_inspector_and_mixed_selection_falls_back_to_multi() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().probes.push(
        SchematicProbe::new(73, Point::new(10, 20), "V(out)", Some("V(out)".to_owned())).unwrap(),
    );
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_probe(73);

    assert_eq!(subject(&state.model, &[]), DesignSubject::Probe(73));

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire(9);
    assert_eq!(subject(&state.model, &[]), DesignSubject::Multi);
}

/// One bus or one bus tap fell through to the multi-selection panel,
/// "1 selected" and "No instances selected.", and said nothing about it.
#[test]
fn one_bus_and_one_tap_have_inspectors_of_their_own() {
    use crate::state::{Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation};
    let mut state = DesignTestHost::default();
    let bus = Bus::segment(
        5,
        Point::new(0, 60),
        Point::new(80, 60),
        Some(BusDeclaration::parse("DATA[3:0]").unwrap()),
    )
    .unwrap();
    let tap = BusTap::new(
        6,
        &bus,
        Point::new(40, 60),
        Point::new(40, 80),
        BusSlice::parse("DATA[1:0]").unwrap(),
        BusTapOrientation::Down,
    )
    .unwrap();
    let document = state.model.schematic.document_mut_for_test();
    document.buses.push(bus);
    document.bus_taps.push(tap);

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_bus(5);
    assert_eq!(subject(&state.model, &[]), DesignSubject::Bus(5));
    let painted = painted_panel(|ui| bus_panel(ui, &state.model, 5));
    // The title is one line: the bus's name, then its kind.
    assert_eq!(painted.lines().next(), Some("DATABus"), "{painted}");
    for shown in ["Name", "DATA[3:0]", "Width", "4 bits", "Taps", "1"] {
        assert!(
            painted.lines().any(|line| line == shown),
            "{shown}: {painted}"
        );
    }

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_bus_tap(6);
    assert_eq!(subject(&state.model, &[]), DesignSubject::BusTap(6));
    let painted = painted_panel(|ui| bus_tap_panel(ui, &state.model, 6));
    assert_eq!(
        painted.lines().next(),
        Some("DATA[1:0]Bus tap"),
        "{painted}"
    );
    for shown in ["DATA[3:0]", "DATA[1:0]", "2 bits", "Orientation", "Down"] {
        assert!(
            painted.lines().any(|line| line == shown),
            "{shown}: {painted}"
        );
    }
}

#[test]
fn conductors_on_one_net_inspect_that_net_and_a_split_falls_back_to_multi() {
    let mut state = DesignTestHost::default();
    let nets = vec![
        DesignNet {
            name: "vout".to_owned(),
            authored_name: true,
            other_names: Vec::new(),
            class: NetClass::Signal,
            terminals: Vec::new(),
            port: None,
            wire_ids: vec![7, 8],
            domain: Default::default(),
        },
        DesignNet {
            name: "vin".to_owned(),
            authored_name: true,
            other_names: Vec::new(),
            class: NetClass::Signal,
            terminals: Vec::new(),
            port: None,
            wire_ids: vec![9],
            domain: Default::default(),
        },
    ];

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire(7);
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire(8);
    assert_eq!(
        subject(&state.model, &nets),
        DesignSubject::Net("vout".to_owned())
    );

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire(9);
    assert_eq!(subject(&state.model, &nets), DesignSubject::Multi);
}

#[test]
fn wireless_semantic_net_selection_routes_to_the_exact_net_inspector() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(Component::new(
            71,
            ComponentType::CellInstance,
            Point::origin(),
        ));
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(71);
    state
        .model
        .schematic
        .session
        .editor
        .net_highlight
        .highlight_named_wires("PORT_OUT", HashSet::new());
    let nets = vec![DesignNet {
        name: "PORT_OUT".to_owned(),
        authored_name: true,
        other_names: Vec::new(),
        class: NetClass::Signal,
        terminals: vec![rspice_design::connectivity::summary::NetTerminal {
            component_id: 71,
            reference: "X1".to_owned(),
            pin: "OUT".to_owned(),
        }],
        port: Some(PortDirection::Out),
        wire_ids: Vec::new(),
        domain: Default::default(),
    }];

    assert_eq!(
        subject(&state.model, &nets),
        DesignSubject::Net("PORT_OUT".to_owned())
    );
    state.model.schematic.session.editor.net_highlight.clear();
    assert_eq!(subject(&state.model, &nets), DesignSubject::Component(71));
}

#[test]
fn explicit_junction_selection_resolves_its_live_net() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(crate::state::Wire::segment(
            7,
            Point::new(-20, 0),
            Point::new(20, 0),
        ));
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_junction(Point::origin());
    let nets = vec![DesignNet {
        name: "BIAS".to_owned(),
        authored_name: true,
        other_names: Vec::new(),
        class: NetClass::Signal,
        terminals: Vec::new(),
        port: None,
        wire_ids: vec![7],
        domain: Default::default(),
    }];

    assert_eq!(
        subject(&state.model, &nets),
        DesignSubject::Net("BIAS".to_owned())
    );
}

#[test]
fn a_selected_interface_port_routes_to_the_shared_net_inspector() {
    let mut state = DesignTestHost::default();
    let port =
        Component::new(77, ComponentType::Port, Point::origin()).with_name_value("P1", "VIN");
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(port);
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(77);
    let nets = vec![DesignNet {
        name: "VIN".to_owned(),
        authored_name: true,
        other_names: Vec::new(),
        class: NetClass::Signal,
        terminals: Vec::new(),
        port: Some(PortDirection::In),
        wire_ids: Vec::new(),
        domain: Default::default(),
    }];

    assert_eq!(
        subject(&state.model, &nets),
        DesignSubject::Net("VIN".to_owned())
    );
}

#[test]
fn a_conductor_with_no_resolved_net_never_claims_one() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire(42);

    // One unresolved wire is a single selected object, not a net.
    assert_eq!(subject(&state.model, &[]), DesignSubject::Multi);
}

/// A net counts the other names drawn on it: none for a supply symbol, whose
/// net the netlist writes with a mark, nor for a label of the same name, and
/// one for a label that says something else.
#[test]
fn a_supply_symbols_net_has_no_second_name() {
    use rspice_design::schematic::net_label::SupplyGlyph;
    let (from, to) = (Point::new(0, 100), Point::new(80, 100));
    let supply = || NetLabel::supply(4, from, "VDD", SupplyGlyph::Bar);
    let names = |labels: [NetLabel; 2]| {
        let mut state = DesignTestHost::default();
        let document = state.model.schematic.document_mut_for_test();
        document.wires.push(Wire::segment(3, from, to));
        document.net_labels.extend(labels);
        state.sync_active_schematic_to_workspace();
        let sheet = sheet_connectivity(&state.model, &[]);
        let net = sheet.nets.iter().find(|net| net.wire_ids.contains(&3));
        let net = net.expect("the wire's net");
        super::inline_instance::net_name_collision_count(&state.model, net)
    };
    let label = |name: &str| NetLabel::new(5, to, name);
    let again = NetLabel::supply(5, to, "vdd", SupplyGlyph::Bar);
    assert_eq!(names([supply(), again]), 0, "two symbols of one supply");
    assert_eq!(names([supply(), label("VDD")]), 0, "a label says the same");
    assert_eq!(
        names([supply(), label("VOUT")]),
        1,
        "a label says otherwise"
    );
    assert_eq!(names([NetLabel::new(4, from, "A"), label("B")]), 1);
}

/// A supply symbol and a plain label of one name are two nets, and a click on
/// either shows its own.
#[test]
fn a_label_and_a_supply_symbol_of_one_name_each_show_their_net() {
    use rspice_design::schematic::net_label::SupplyGlyph;
    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    for (id, y) in [(1, 0), (2, 100)] {
        let ends = (Point::new(0, y), Point::new(80, y));
        document.wires.push(Wire::segment(id, ends.0, ends.1));
    }
    let supply = NetLabel::supply(4, Point::new(0, 0), "VDD", SupplyGlyph::Bar);
    let label = NetLabel::new(5, Point::new(0, 100), "VDD");
    document.net_labels.extend([supply, label]);
    state.sync_active_schematic_to_workspace();
    for (id, name) in [(4, "VDD!"), (5, "VDD")] {
        let selection = &mut state.model.schematic.session.editor.selection;
        selection.clear();
        selection.select_net_label(id);
        let sheet = sheet_connectivity(&state.model, &[]);
        let shown = subject(&state.model, &sheet.nets);
        assert_eq!(shown, DesignSubject::Net(name.to_owned()));
    }
}

/// A label on one sheet is no second name of the net another sheet draws in
/// the same place, and a click on either label or on the dot between them
/// shows the net of the sheet in front.
#[test]
fn a_net_has_no_names_from_another_sheet() {
    let mut state = DesignTestHost::default();
    let rail = (Point::new(300, 300), Point::new(500, 300));
    let (tee, end) = (Point::new(400, 300), Point::new(400, 400));
    let document = state.model.schematic.document_mut_for_test();
    document.wires.push(Wire::segment(1, rail.0, rail.1));
    document.wires.push(Wire::segment(2, tee, end));
    document.net_labels.push(NetLabel::new(3, tee, "vdd"));
    document.net_labels.push(NetLabel::new(4, tee, "sig"));
    state.move_to_a_second_sheet(&[2, 4]);

    let sheet = sheet_connectivity(&state.model, &[]);
    let net = sheet.nets.iter().find(|net| net.name == "sig");
    let net = net.expect("the second sheet's net");
    assert_eq!(net.wire_ids, [2]);
    let others = super::inline_instance::net_name_collision_count(&state.model, net);
    assert_eq!(others, 0);
    let shown = |state: &mut DesignTestHost, select: &dyn Fn(&mut crate::state::Selection)| {
        let selection = &mut state.model.schematic.session.editor.selection;
        selection.clear();
        select(selection);
        subject(&state.model, &sheet.nets)
    };
    let sig = DesignSubject::Net("sig".to_owned());
    assert_eq!(shown(&mut state, &|it| it.select_net_label(4)), sig);
    assert_eq!(shown(&mut state, &|it| it.select_junction(tee)), sig);
}

/// A label on a bus bit that says the bit's own name is no second name,
/// whichever delimiters it is written with, and another name is one.
#[test]
fn a_label_that_names_its_bus_bit_is_no_second_name() {
    use crate::state::{Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation};
    let names = |label: &str| {
        let mut state = DesignTestHost::default();
        let declared = BusDeclaration::parse("DATA[3:0]").unwrap();
        let (from, to) = (Point::new(0, 60), Point::new(80, 60));
        let bus = Bus::segment(5, from, to, Some(declared)).unwrap();
        let bit = BusSlice::parse("DATA[2]").unwrap();
        let (at, end) = (Point::new(40, 60), Point::new(40, 80));
        let tap = BusTap::new(6, &bus, at, end, bit, BusTapOrientation::Down).unwrap();
        let document = state.model.schematic.document_mut_for_test();
        document.buses.push(bus);
        document.bus_taps.push(tap);
        let far = Point::new(40, 140);
        document.wires.push(Wire::segment(3, end, far));
        document.net_labels.push(NetLabel::new(4, far, label));
        state.sync_active_schematic_to_workspace();
        let sheet = sheet_connectivity(&state.model, &[]);
        let net = sheet.nets.iter().find(|net| net.wire_ids.contains(&3));
        let net = net.expect("the bit's net");
        super::inline_instance::net_name_collision_count(&state.model, net)
    };
    assert_eq!(["DATA[2]", "DATA<2>", "OTHER"].map(names), [0, 0, 1]);
}

/// The panel shows one part, so one part's pins are resolved, however many
/// the sheet holds. A selected label and the check of its net's names trace
/// the drawing once between them, and again only when it has changed.
#[test]
fn the_inspector_resolves_the_part_shown_and_traces_the_nets_once_a_change() {
    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    for (id, x) in [(1, 0), (2, 200)] {
        let resistor = Component::new(id, ComponentType::Resistor, Point::new(x, 0));
        document.components.push(resistor);
    }
    let (from, to) = (Point::new(0, 100), Point::new(80, 100));
    document.wires.push(Wire::segment(3, from, to));
    document.net_labels.push(NetLabel::new(4, from, "MID"));
    state.sync_active_schematic_to_workspace();
    let sheet = sheet_connectivity(&state.model, &[2]);
    assert_eq!(sheet.terminals.keys().copied().collect::<Vec<_>>(), [2]);

    let selection = &mut state.model.schematic.session.editor.selection;
    selection.select_net_label(4);
    let before = NET_TRACES.get();
    let read = |model: &Model| {
        let sheet = sheet_connectivity(model, &[]);
        let named = subject(model, &sheet.nets);
        assert_eq!(named, DesignSubject::Net("MID".to_owned()));
        let net = sheet.nets.iter().find(|net| net.name == "MID");
        super::inline_instance::net_name_collision_count(model, net.expect("the net"))
    };
    for _ in 0..3 {
        read(&state.model);
    }
    assert_eq!(NET_TRACES.get() - before, 1);

    let label = NetLabel::new(5, to, "OTHER");
    let document = state.model.schematic.document_mut_for_test();
    document.net_labels.push(label);
    state.sync_active_schematic_to_workspace();
    drawn_nets(&state.model);
    assert_eq!(NET_TRACES.get() - before, 2, "a change is read once more");
}

/// A panel over many parts is derived once for a selection and a state of
/// the drawing, and stands through a drag of them.
#[test]
fn the_panel_over_many_parts_is_derived_once_for_a_selection() {
    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    document.components = (1..=1_000)
        .map(|id| {
            let at = Point::new(i32::try_from(id).expect("a small id") * 40, 0);
            let mut part = Component::new(id, ComponentType::Resistor, at);
            part.name = format!("R{id}");
            part.value = "1k".to_owned();
            part
        })
        .collect();
    state.model.schematic.init_undo_history();
    for id in 1..=1_000 {
        let selection = &mut state.model.schematic.session.editor.selection;
        selection.select_component(id);
    }
    let mut kept = kept_selection::KeptSelection::default();
    let derived = kept_selection::DERIVED.get();
    let mut read = |state: &DesignTestHost| {
        let panel = kept.read(&state.design, &state.model, SheetScope::AllSheets);
        let value = panel.shared.as_ref().and_then(|shared| {
            let field = shared.fields.iter().find(|field| field.key == "r");
            field.expect("resistors share their value").common.clone()
        });
        (panel.total, value, kept_selection::DERIVED.get() - derived)
    };
    let agreed = Some("1k".to_owned());
    for _ in 0..3 {
        assert_eq!(read(&state), (1_000, agreed.clone(), 1));
    }

    let schematic = &mut state.model.schematic;
    schematic.begin_operation("move the selection");
    for part in &mut schematic.document_mut_for_test().components {
        part.pos.x += 10;
    }
    assert_eq!(read(&state), (1_000, agreed.clone(), 1), "a drag");
    state.model.schematic.end_operation();
    assert_eq!(read(&state), (1_000, agreed, 2), "the drop");

    let document = state.model.schematic.document_mut_for_test();
    document.components[7].value = "2k".to_owned();
    assert_eq!(read(&state), (1_000, None, 3), "one value apart");
    let selection = &mut state.model.schematic.session.editor.selection;
    selection.components.remove(&8);
    assert_eq!(
        read(&state),
        (999, Some("1k".to_owned()), 4),
        "that one let go"
    );
}

#[test]
fn isolated_instance_terminals_are_open_not_bound_to_synthetic_nodes() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(Component::new(42, ComponentType::Resistor, Point::origin()));

    let sheet = sheet_connectivity(&state.model, &[42]);
    let terminals = sheet.terminals.get(&42).expect("resistor terminals");

    assert_eq!(terminals.len(), 2);
    assert!(
        terminals.iter().all(|(_, net)| net.is_none()),
        "isolated terminals must not claim the netlister's synthetic node names"
    );
}

#[test]
fn a_vector_terminal_shows_its_bus_once_and_a_rejected_join_stays_open() {
    use crate::state::{Bus, BusDeclaration};
    use rspice_design::schematic::port::PortSpec;
    use rspice_design::symbol::SymbolDocument;
    use rspice_design::symbol_generation::generate_symbol_with_roles;

    let module = |id, x, pin: &str, direction| {
        let ports = [PortSpec {
            name: pin.to_owned(),
            direction,
        }];
        let mut binding = LibraryCellInstance::new("work", "logic", "verilog");
        binding.netlist_template = Some("X{name} {nodes} logic".to_owned());
        binding.bind_interface(&ports);
        let mut part = Component::new(id, ComponentType::CellInstance, Point::new(x, 0))
            .with_library_cell(binding)
            .with_name_value(format!("X{id}"), "logic");
        part.set_source_symbol(SymbolDocument::from_generated(generate_symbol_with_roles(
            &ports,
            &[],
        )));
        part
    };
    let tx = module(1, 0, "data[0:7]", PortDirection::Out);
    let rx = module(3, 500, "rx[7:0]", PortDirection::In);
    let narrow = module(2, 250, "nibble[3:0]", PortDirection::In);
    let bus = Bus::segment(
        4,
        tx.terminal_positions()[0].1,
        rx.terminal_positions()[0].1,
        Some(BusDeclaration::parse("RX[7:0]").unwrap()),
    )
    .unwrap();
    assert!(bus.contains_point(narrow.terminal_positions()[0].1));
    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    document.components.extend([tx, narrow, rx]);
    document.buses.push(bus);
    state.sync_active_schematic_to_workspace();
    let ids = state.model.schematic.document().components.iter();
    let ids = ids.map(|component| component.id).collect::<Vec<_>>();
    let sheet = sheet_connectivity(&state.model, &ids);
    assert!(!sheet.nets.is_empty(), "the fixture design resolves");
    assert_eq!(
        sheet.terminals[&1],
        [("data[0:7]".into(), Some("RX[7:0]".into()))]
    );
    assert_eq!(
        sheet.terminals[&3],
        [("rx[7:0]".into(), Some("RX[7:0]".into()))]
    );
    assert_eq!(sheet.terminals[&2], [("nibble[3:0]".into(), None)]);
}

/// A pin is written as its symbol writes it: a negative pin ends in a minus
/// sign, not the hyphen its netlist name is spelled with.
#[test]
fn a_negative_pin_is_written_with_a_minus_sign() {
    assert_eq!(pin_as_drawn("-"), "\u{2212}");
    assert_eq!(pin_as_drawn("c-"), "c\u{2212}");
    assert_eq!(pin_as_drawn("+"), "+");
    assert_eq!(pin_as_drawn("D"), "D");
}

/// A part beside one of its pins reads as its kind and its value in its
/// unit, its kind named as the palette names it.
#[test]
fn a_part_reads_as_its_kind_and_value() {
    use rspice_ui_kit::widgets::table::TextRun;
    let state = DesignTestHost::default();
    let words = |kind, value: &str| {
        let component =
            Component::new(1, kind, Point::origin()).with_name_value("X1", value.to_owned());
        part_summary(&state.design, &component)
            .iter()
            .map(TextRun::text)
            .collect::<String>()
    };
    assert_eq!(
        words(ComponentType::Resistor, "100k"),
        "Resistor \u{b7} 100 k\u{3a9}"
    );
    assert_eq!(
        words(ComponentType::VoltageSource, "3.3"),
        "Voltage Source \u{b7} 3.3 V"
    );
    assert_eq!(words(ComponentType::Nmos, "nch"), "NMOS \u{b7} nch");
}

/// A selected part whose value is its model reads, while it names none,
/// what it runs without one: the standard defaults, or no model at all
/// where it cannot run without one. Once it names one, it reads its model.
#[test]
fn a_selected_part_with_no_model_says_what_it_runs() {
    let state = DesignTestHost::default();
    let shown = |kind, skin: Option<&str>, value: &str, params: &str| {
        let mut component =
            Component::new(1, kind, Point::origin()).with_name_value("X1", value.to_owned());
        component.symbol_variant = skin.map(str::to_owned);
        params.clone_into(&mut component.params);
        selection::instance_value(&state.design, &component).text
    };
    assert_eq!(shown(ComponentType::Diode, Some("zener"), "", ""), NO_MODEL);
    assert_eq!(shown(ComponentType::Diode, Some("led"), "", ""), NO_MODEL);
    assert_eq!(
        shown(ComponentType::Diode, None, "", ""),
        STANDARD_SPICE_DEFAULTS
    );
    assert_eq!(
        shown(ComponentType::Nmos, None, "", ""),
        STANDARD_SPICE_DEFAULTS
    );
    assert_eq!(
        shown(ComponentType::Diode, Some("zener"), "BZX84C5V1", ""),
        "BZX84C5V1"
    );
    assert_eq!(
        shown(ComponentType::NpnBjt, None, "", "model=2N3904"),
        "2N3904"
    );
    assert_eq!(shown(ComponentType::Resistor, None, "1k", ""), "1 k\u{3a9}");
}

/// A net below the design root is read under its instance path, as the run
/// names its node; the bare name is the top sheet's node of that name.
#[test]
fn a_net_below_the_root_is_read_under_its_instance_path() {
    let mut state = DesignTestHost::default();
    assert_eq!(net_engine_name(&state.model, "OUT").as_deref(), Some("out"));
    state.model.workspace.descend_into(
        "X1".to_owned(),
        CellViewRef::new("user", "inverter", "schematic"),
        ViewType::Schematic,
    );
    assert_eq!(
        net_engine_name(&state.model, "OUT").as_deref(),
        Some("x1.out")
    );
}

/// The Checks header is "not run" before any check, "stale" once the drawing
/// changes under one, and says nothing for a current, clean check.
#[test]
fn checks_header_speaks_only_when_the_check_is_not_current_and_clean() {
    let mut state = DesignTestHost::default();
    assert!(!checks_current(&state.model));
    assert_eq!(checks_status(&state.model).as_deref(), Some("not run"));

    state.model.design_checks.drc_results = Some(rspice_design::drc::DrcResult::new());
    state.model.design_checks.drc_checked_version =
        state.model.schematic.topology_version().wrapping_add(1);
    assert!(!checks_current(&state.model));
    assert_eq!(checks_status(&state.model).as_deref(), Some("stale"));

    state.model.design_checks.drc_checked_version = state.model.schematic.topology_version();
    assert!(checks_current(&state.model));
    assert_eq!(checks_status(&state.model), None);
}

#[test]
fn sheet_check_rows_report_real_unconnected_and_floating_counts() {
    let mut state = DesignTestHost::default();
    let mut result = rspice_design::drc::DrcResult::new();
    result.add_violation(rspice_design::drc::DrcViolation::new(
        1,
        rspice_design::drc::DrcViolationType::UnconnectedPin,
        "R1.+ is open",
        rspice_design::drc::DrcLocation::Component {
            id: 1,
            name: "R1".to_owned(),
        },
    ));
    result.add_violation(rspice_design::drc::DrcViolation::new(
        2,
        rspice_design::drc::DrcViolationType::FloatingNode,
        "net OUT is floating",
        rspice_design::drc::DrcLocation::Point { x: 0.0, y: 0.0 },
    ));
    // A placed cell's open pin and floating node, stated at each of eight
    // occurrences, are that cell's findings and not this sheet's.
    for occurrence in 1..=8 {
        let path =
            rspice_vocabulary::hierarchy_path::InstancePath::parse(&format!("/X{occurrence}"))
                .expect("an occurrence path");
        let view = crate::state::CellViewRef::new("work", "amp", "schematic");
        for (id, violation_type, inner) in [
            (
                10 + occurrence,
                rspice_design::drc::DrcViolationType::UnconnectedPin,
                rspice_design::drc::DrcLocation::Terminal {
                    component_id: 1,
                    component_name: "R1".to_owned(),
                    pin_name: "1".to_owned(),
                    point: Point::new(0, 0),
                },
            ),
            (
                20 + occurrence,
                rspice_design::drc::DrcViolationType::FloatingNode,
                rspice_design::drc::DrcLocation::Node {
                    net_name: "n1".to_owned(),
                    terminals: Vec::new(),
                },
            ),
        ] {
            result.add_violation(rspice_design::drc::DrcViolation::new(
                id,
                violation_type,
                "inside amp",
                rspice_design::drc::DrcLocation::InsideInstance {
                    path: path.clone(),
                    view: view.clone(),
                    inner: Box::new(inner),
                },
            ));
        }
    }
    state.model.design_checks.drc_results = Some(result);
    state.model.design_checks.drc_checked_version = state.model.schematic.topology_version();

    assert_eq!(sheet_open_pin_findings(&state.model).len(), 1);
    assert_eq!(sheet_floating_net_findings(&state.model).len(), 1);

    // A check of an earlier drawing reports nothing about this one.
    state.model.design_checks.drc_checked_version = state.model.schematic.topology_version() + 1;
    assert!(sheet_open_pin_findings(&state.model).is_empty());
}

/// A component's own findings are the ones located on it, or involving it on
/// this drawing. A finding inside a placed cell involves that cell's
/// components: `amp`'s `R1` is not this sheet's `R1`, and neither is another
/// instance on this sheet that happens to share its name.
#[test]
fn a_component_does_not_claim_a_placed_cells_finding_of_the_same_name() {
    use rspice_design::drc::{DrcLocation, DrcRelated, DrcRelation};

    let state = state_with_two_components();
    let resistor = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.kind == ComponentType::Resistor)
        .expect("the fixture resistor")
        .clone();
    let leg = |id: u64| DrcLocation::Terminal {
        component_id: id,
        component_name: resistor.name.clone(),
        pin_name: "1".to_owned(),
        point: crate::state::Point::new(0, 0),
    };
    let node = DrcLocation::Node {
        net_name: "n1".to_owned(),
        terminals: Vec::new(),
    };
    let inside = |location: DrcLocation| DrcLocation::InsideInstance {
        path: rspice_vocabulary::hierarchy_path::InstancePath::parse("/X1")
            .expect("an occurrence path"),
        view: crate::state::CellViewRef::new("work", "amp", "schematic"),
        inner: Box::new(location),
    };
    let floating = |location, on_node| {
        rspice_design::drc::DrcViolation::new(
            1,
            rspice_design::drc::DrcViolationType::FloatingNode,
            "floating",
            location,
        )
        .with_related(vec![DrcRelated::new(on_node, DrcRelation::OnNode)])
    };

    assert!(violation_targets_component(
        &floating(node.clone(), leg(resistor.id)),
        &resistor
    ));
    assert!(!violation_targets_component(
        &floating(node.clone(), leg(resistor.id + 1000)),
        &resistor
    ));
    assert!(!violation_targets_component(
        &floating(inside(node), inside(leg(resistor.id))),
        &resistor
    ));
}

#[test]
fn an_instance_rename_is_rejected_when_it_collides_or_is_empty() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(0, 0));
    state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(40, 0));
    state.model.schematic.document_mut_for_test().components[0].name = "R1".to_owned();
    state.model.schematic.document_mut_for_test().components[1].name = "R2".to_owned();
    let subject = state.model.schematic.document().components[0].clone();

    assert!(
        field_rejection(
            &state.design,
            &state.model,
            &state.workbench,
            &subject,
            &InlineEditField::Instance,
            "R7"
        )
        .is_none()
    );
    assert!(
        field_rejection(
            &state.design,
            &state.model,
            &state.workbench,
            &subject,
            &InlineEditField::Instance,
            "R1"
        )
        .is_none(),
        "its own name is not a collision"
    );
    let collision = field_rejection(
        &state.design,
        &state.model,
        &state.workbench,
        &subject,
        &InlineEditField::Instance,
        "r2",
    )
    .expect("case-insensitive collision is rejected");
    assert!(collision.contains("already exists"), "was {collision}");
    assert!(
        field_rejection(
            &state.design,
            &state.model,
            &state.workbench,
            &subject,
            &InlineEditField::Instance,
            "  "
        )
        .is_some()
    );
}

#[test]
fn an_instance_rename_still_obeys_the_family_designator_rule() {
    let mut state = state_with_two_components();
    state.model.schematic.document_mut_for_test().components[0].name = "R1".to_owned();
    let resistor = state.model.schematic.document().components[0].clone();

    let rejected = field_rejection(
        &state.design,
        &state.model,
        &state.workbench,
        &resistor,
        &InlineEditField::Instance,
        "C1",
    )
    .expect("a resistor cannot take a capacitor designator");
    assert!(rejected.contains('R'), "was {rejected}");
}

#[test]
fn declared_parameters_are_typed_while_unknown_extensions_remain_lossless() {
    let state = state_with_two_components();
    let subject = state.model.schematic.document().components[0].clone();

    assert!(
        field_rejection(
            &state.design,
            &state.model,
            &state.workbench,
            &subject,
            &InlineEditField::Value,
            "10k"
        )
        .is_none()
    );
    // The resistance is required, as the component editor requires it.
    assert!(
        field_rejection(
            &state.design,
            &state.model,
            &state.workbench,
            &subject,
            &InlineEditField::Value,
            ""
        )
        .is_some()
    );
    assert!(
        field_rejection(
            &state.design,
            &state.model,
            &state.workbench,
            &subject,
            &InlineEditField::Parameter("noisy".to_owned()),
            "maybe"
        )
        .is_some()
    );
    assert!(
        field_rejection(
            &state.design,
            &state.model,
            &state.workbench,
            &subject,
            &InlineEditField::Parameter("noisy".to_owned()),
            "yes"
        )
        .is_none()
    );
    assert!(
        field_rejection(
            &state.design,
            &state.model,
            &state.workbench,
            &subject,
            &InlineEditField::Parameter("vendor_extension".to_owned()),
            "arbitrary source text"
        )
        .is_none()
    );
}

/// The value field commits what the component editor would: a resistance in
/// resistor code becomes the number it stands for, and text the editor
/// refuses for a resistance is refused here, where it used to reach the
/// drawing and fail only when the deck was written.
#[test]
fn the_value_field_holds_a_value_to_the_component_editors_rules() {
    let state = state_with_two_components();
    let subject = state.model.schematic.document().components[0].clone();
    assert_eq!(subject.kind, ComponentType::Resistor);
    let commit = |text: &str| {
        prepare_field_edit(
            &state.design,
            &state.model,
            &state.workbench,
            &subject,
            &InlineEditField::Value,
            text,
        )
    };

    assert_eq!(commit("4k7").expect("4k7 commits").value, "4.7k");
    assert_eq!(commit("2M2").expect("2M2 commits").value, "2.2Meg");
    assert_eq!(commit(" 10k ").expect("10k commits").value, "10k");
    assert!(commit("1k+").is_err());
}

/// A source value the component editor refuses is refused by the inline field
/// too, in the same words.
///
/// The two commit paths ran different gates. The inline editor consulted only
/// the property-sheet type contract, and `td` on a PWL source is an untyped
/// expression there, so `TD=-1ns` — which the netlist parser refuses outright —
/// committed from the inspector while the editor beside it turned it away.
#[test]
fn an_inline_source_edit_is_refused_by_the_gate_the_editor_commits_through() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .add_component(ComponentType::VoltageSourcePwl, Point::new(0, 0));
    let subject = state.model.schematic.document().components[0].clone();
    let field = InlineEditField::Parameter("td".to_owned());

    let inline = field_rejection(
        &state.design,
        &state.model,
        &state.workbench,
        &subject,
        &field,
        "-1ns",
    )
    .expect("a negative PWL delay is refused");

    // What the same delay says through the shared gate, read there rather than
    // restated here. The parameter is spelled without its unit because this
    // stands in for the editor's *typed* draft: both surfaces resolve the field
    // to a number before the waveform rules see it, which is the whole point.
    let mut committed = subject.clone();
    committed.params = "td=-1e-9".to_owned();
    let sheet = state
        .design
        .property_registry
        .get(committed.kind)
        .expect("a PWL source has a registered property sheet");
    let values = crate::properties::property_bridge::collect_properties_from_component(
        &committed,
        &state.design.property_registry,
    );
    let editor = rspice_design::properties::component::commit_refusals(&committed, &values, sheet);

    assert_eq!(inline, editor[0].message, "one refusal, two surfaces");
    assert!(inline.contains("TD cannot be negative"), "was {inline}");
    assert!(
        field_rejection(
            &state.design,
            &state.model,
            &state.workbench,
            &subject,
            &field,
            "1ns"
        )
        .is_none(),
        "a non-negative delay still commits"
    );
}

#[test]
fn fresh_standard_instances_project_their_complete_typed_parameter_contract() {
    let state = DesignTestHost::default();
    let component = Component::new(7, ComponentType::Resistor, Point::origin());
    let contract =
        inline_parameter_contract(&state.design, &state.model, &component, &HashMap::new());
    let keys = contract
        .iter()
        .map(|parameter| parameter.key.as_str())
        .collect::<Vec<_>>();

    assert!(keys.contains(&"m"));
    assert!(keys.contains(&"tc1"));
    assert!(keys.contains(&"noisy"));
    // The resistance is the part's value, edited in its own row under its
    // own name.
    let resistance = contract
        .iter()
        .find(|parameter| parameter.key == "r")
        .expect("the resistance row");
    assert!(resistance.primary, "{resistance:?}");
    assert_eq!(resistance.field(), InlineEditField::Value);
    assert_eq!(resistance.label, "Resistance");
    assert!(
        contract
            .iter()
            .find(|parameter| parameter.key == "m")
            .is_some_and(|parameter| parameter.label == "Multiplier" && parameter.hint == "1")
    );
}

#[test]
fn component_identity_reports_occurrence_and_graphical_execution_views() {
    let mut state = DesignTestHost::default();
    assert_eq!(containing_occurrence_path(&state.model), "/");

    state.model.workspace.descend_into(
        "XAFE".to_owned(),
        CellViewRef::new("user", "afe_core", "schematic"),
        ViewType::Schematic,
    );
    let mut binding = LibraryCellInstance::new("user", "precision_r", "symbol");
    binding.netlist_template = Some("R{name} {nodes} {model} {params}".to_owned());
    let component = Component::new(9, ComponentType::CellInstance, Point::origin())
        .with_library_cell(binding)
        .with_name_value("RGAIN", "499");

    assert_eq!(containing_occurrence_path(&state.model), "/XAFE");
    state.model.workspace.descend_into(
        "XBIAS".to_owned(),
        CellViewRef::new("user", "bias", "schematic"),
        ViewType::Schematic,
    );
    assert_eq!(containing_occurrence_path(&state.model), "/XAFE/XBIAS");
    assert_eq!(instance_view(&component), Some("symbol"));
    let resistor = Component::new(10, ComponentType::Resistor, Point::origin());
    assert_eq!(instance_view(&resistor), None, "a primitive binds no view");
}

#[test]
fn a_veriloga_cell_opens_its_exact_code_source_target() {
    let mut state = DesignTestHost::default();
    let mut cell = Cell::new("sensor_bridge");
    cell.add_view(View::new("veriloga", ViewType::VerilogA));
    let mut library = Library::new("behavioral");
    library.add_cell(cell);
    state.model.library_manager.add_library(library);
    let binding = LibraryCellInstance::new("behavioral", "sensor_bridge", "veriloga");
    let component = Component::new(7, ComponentType::CellInstance, Point::origin())
        .with_library_cell(binding)
        .with_name_value("XBRIDGE", "sensor_bridge");

    assert_eq!(
        component_model_source_target(&state.model, &component),
        Some(ComponentModelSourceTarget::VerilogA(CellViewRef::new(
            "behavioral",
            "sensor_bridge",
            "veriloga"
        )))
    );
}

/// A MOS transistor shows the designer's set — region, the bias point and the
/// small-signal parameters — in engineering notation with units, and the
/// temperature its run solved it at. What the report carries beyond the set
/// (the gate and bulk currents, gmb) has no row.
#[test]
fn a_mos_operating_point_shows_the_designer_set_in_engineering_units() {
    use rspice_core::op_label::OpLabel;

    let entry = rspice_core::circuit::DeviceOpEntry::new(
        "mn".to_owned(),
        OpLabel::MOSFET,
        Some(OpLabel::SATURATION),
        vec![
            (OpLabel::ID, 96.86112e-6),
            (OpLabel::IG, 0.0),
            (OpLabel::VGS, 0.9),
            (OpLabel::VDS, 0.85),
            (OpLabel::VTH, 0.45),
            (OpLabel::VDSAT, 0.45),
            (OpLabel::GM, 430.5e-6),
            (OpLabel::GDS, 4.6e-6),
            (OpLabel::GMB, 1.0e-6),
            (OpLabel::TEMP, 85.0),
        ],
    );
    let rows = operating_point_rows(
        &entry,
        crate::quantity::QuantityPresentationPolicy::default(),
    );
    let rows = rows
        .iter()
        .map(|(label, value)| (label.as_str(), value.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("Region", "saturation"),
            ("Id", "96.86 µA"),
            ("Vgs", "900 mV"),
            ("Vds", "850 mV"),
            ("Vth", "450 mV"),
            ("Vdsat", "450 mV"),
            ("gm", "430.5 µS"),
            ("gds", "4.6 µS"),
            ("Temperature", "85 °C"),
        ]
    );
}

/// The MOSFET property sheet is the union of every MOS level's instance set,
/// so a LEVEL=1 transistor used to be offered BSIM4 geometry modes, stress
/// distances, mismatch terms and body squares that nothing in its deck reads.
/// It is offered what its card reads; a value the instance sets anyway is
/// still the instance's own and keeps its row.
#[test]
fn a_level_1_mosfet_is_offered_only_the_parameters_its_card_reads() {
    let mut state = DesignTestHost::default();
    rspice_app_state::workbench::examples::load_example(
        "CMOS Inverter",
        &mut state.model.schematic,
    );
    let mut component = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "MN")
        .expect("the inverter has an MN")
        .clone();

    let declared = crate::state::parse_params_string(&component.params);
    let rows = inline_parameter_contract(&state.design, &state.model, &component, &declared);
    let keys = |rows: &[InlineParameterContract]| {
        rows.iter()
            .map(|row| row.key.to_ascii_lowercase())
            .collect::<Vec<_>>()
    };
    let offered = keys(&rows);
    for unread in [
        "geomod", "rgeomod", "min", "nf", "sa", "sb", "sc", "sd", "sca", "scb", "scc", "delvto",
        "mulu0", "nrb",
    ] {
        assert!(
            !offered.iter().any(|key| key == unread),
            "LEVEL=1 does not read {unread}: {offered:?}"
        );
    }
    for read in [
        "w", "l", "m", "ad", "as", "pd", "ps", "nrd", "nrs", "ic_vds",
    ] {
        assert!(
            offered.iter().any(|key| key == read),
            "LEVEL=1 reads {read}: {offered:?}"
        );
    }

    // Set one of the dropped parameters and it comes back: it is a value on
    // the instance, not a field the card invited.
    component.params = format!("{} sa=1u", component.params);
    let declared = crate::state::parse_params_string(&component.params);
    let offered = keys(&inline_parameter_contract(
        &state.design,
        &state.model,
        &component,
        &declared,
    ));
    assert!(offered.iter().any(|key| key == "sa"), "{offered:?}");
}

/// Each parameter below was run in a deck of its own at its level: the engine
/// names the ones a card does not read, and the form does not offer those.
#[test]
fn a_bsim3_or_soi_mosfet_is_offered_only_the_parameters_its_card_reads() {
    use rspice_simulation_contract::options::SimulationCompatibility;
    let mut state = DesignTestHost::default();
    state.model.model_library_manager.clear();
    state
        .model
        .model_library_manager
        .load_library_bytes(
            "mos.lib",
            b".model n49 nmos level=49 vth0=0.5\n.model n57 nmos level=57 vth0=0.5\n".to_vec(),
            None,
        )
        .expect("the fixture source parses");
    let offered = |state: &DesignTestHost, kind, name: &str| {
        let part = Component::new(77, kind, Point::origin()).with_name_value("M1", name);
        let declared = crate::state::parse_params_string(&part.params);
        inline_parameter_contract(&state.design, &state.model, &part, &declared)
            .iter()
            .map(|row| row.key.to_ascii_lowercase())
            .collect::<Vec<_>>()
    };
    let bsim4_only = [
        "nf", "geomod", "rgeomod", "min", "sa", "sb", "sd", "sc", "sca", "scb", "scc",
    ];
    for (kind, name, read, unread) in [
        (
            ComponentType::Nmos,
            "n49",
            ["w", "l", "m", "nrd", "delvto", "mulu0"].as_slice(),
            ["temp", "dtemp"].as_slice(),
        ),
        (
            ComponentType::NmosSoi,
            "n57",
            ["w", "l", "m", "nrb", "rth0", "nseg", "ic_ves"].as_slice(),
            ["temp", "dtemp", "delvto", "mulu0"].as_slice(),
        ),
    ] {
        let keys = offered(&state, kind, name);
        for key in read {
            assert!(
                keys.iter().any(|row| row == key),
                "{name} reads {key}: {keys:?}"
            );
        }
        for key in unread.iter().chain(&bsim4_only) {
            assert!(
                !keys.iter().any(|row| row == key),
                "{name} does not read {key}: {keys:?}"
            );
        }
    }
    state.model.sim_setup.options.compatibility = SimulationCompatibility::Xyce;
    let keys = offered(&state, ComponentType::Nmos, "n49");
    assert!(keys.iter().any(|row| row == "temp"), "{keys:?}");
}

/// A device below the design root is reported under its instance path. The
/// inspector used to look the bare card name up, which below the root read
/// another instance's operating point, or the top sheet's device of that name.
#[test]
fn a_device_below_the_root_is_read_under_its_instance_path() {
    let mut state = DesignTestHost::default();
    let component =
        Component::new(7, ComponentType::Nmos, Point::origin()).with_name_value("MN", "nch");
    assert_eq!(
        device_engine_name(&state.model, &component).as_deref(),
        Some("mn")
    );
    state.model.workspace.descend_into(
        "X1".to_owned(),
        CellViewRef::new("user", "inverter", "schematic"),
        ViewType::Schematic,
    );
    assert_eq!(
        device_engine_name(&state.model, &component).as_deref(),
        Some("x1.mn")
    );
}

/// Give the workspace an active configuration that cannot resolve: its DUT
/// path names an instance the expanded hierarchy has not got. The design
/// projection refuses such a configuration, so a surface that still shows
/// connectivity afterwards is showing the editor buffer's.
#[cfg(test)]
fn unresolve_configuration(state: &mut DesignTestHost) {
    let root = state.model.workspace.content.active_view.clone();
    state
        .model
        .workspace
        .content
        .configuration_sets
        .create(crate::state::ConfigurationSetDefinition {
            name: "Unresolvable DUT".to_owned(),
            root,
            dut_path: "/XABSENT".to_owned(),
            executable_view_policy: vec!["schematic".to_owned()],
            stop_views: Vec::new(),
            unresolved_policy: crate::state::UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy:
                crate::state::ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            overrides: Vec::new(),
            cell_bindings: Vec::new(),
            model_profile: crate::state::ConfigurationModelProfile::ProjectRunSetSections,
            owner: "projection consumer test".to_owned(),
        })
        .expect("the fixture configuration is well formed");
}

#[test]
fn an_unresolved_configuration_has_no_connectivity_to_inspect() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(crate::state::Wire::segment(
            1,
            Point::new(0, 0),
            Point::new(40, 0),
        ));
    state.sync_active_schematic_to_workspace();
    assert!(
        !sheet_connectivity(&state.model, &[]).nets.is_empty(),
        "the fixture sheet has connectivity while its configuration resolves"
    );

    unresolve_configuration(&mut state);

    let ids = state.model.schematic.document().components.iter();
    let ids = ids.map(|component| component.id).collect::<Vec<_>>();
    let sheet = sheet_connectivity(&state.model, &ids);
    assert!(
        sheet.nets.is_empty() && sheet.terminals.is_empty(),
        "an unresolved configuration must not fall back to the editor buffer"
    );
}

#[test]
fn the_inspector_reads_the_projection_so_coincident_pages_stay_two_nets() {
    const FIRST_WIRE: u64 = 101;
    const SECOND_WIRE: u64 = 102;

    // The same conductor geometry on two governed sheets. One coordinate
    // space holds both, so the editor buffer merges them; the projection
    // namespaces the pages apart before anything electrical is read. The
    // inspector therefore reports one net or two depending entirely on which
    // document it read, which is what this pins.
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(crate::state::Wire::segment(
            FIRST_WIRE,
            Point::new(0, 0),
            Point::new(40, 0),
        ));
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(crate::state::Wire::segment(
            SECOND_WIRE,
            Point::new(0, 0),
            Point::new(40, 0),
        ));
    state.sync_active_schematic_to_workspace();
    assert_eq!(
        rspice_design::connectivity::summary::design_nets(&state.model.schematic).len(),
        1,
        "the editor buffer holds one coordinate space, so its pages overlap"
    );

    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let first = state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&key, "Page 1", [FIRST_WIRE])
        .expect("a fresh cell view accepts its first governed sheet");
    let catalog = state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("the sheet catalog was just created");
    let second = catalog
        .create_sheet(
            crate::state::SheetDefinition {
                name: "Page 2".to_owned(),
            },
            Some(first),
        )
        .expect("a second governed sheet inserts after the first");
    catalog
        .assign_objects(catalog.revision(), second, [SECOND_WIRE])
        .expect("the second conductor belongs to the second page");

    let sheet = sheet_connectivity(&state.model, &[]);
    assert!(!sheet.nets.is_empty(), "the fixture design resolves");
    assert_eq!(
        sheet.nets.len(),
        2,
        "the inspector reads the projected document, not the editor buffer"
    );
}

/// A name two libraries define reads as the copy a run reads: the first in
/// the project's order that the test reads, and its source jump follows it.
#[test]
fn a_model_two_libraries_define_reads_as_the_copy_a_run_reads() {
    let mut state = DesignTestHost::default();
    state.model.model_library_manager.clear();
    for name in ["alpha", "beta"] {
        let bytes = format!(".model shared_diode D(Is=1n) ; {name}\n");
        state
            .model
            .model_library_manager
            .load_library_bytes(&format!("{name}.lib"), bytes.into_bytes(), None)
            .expect("the fixture source parses");
    }
    let alpha = "alpha".to_owned();
    let component = Component::new(77, ComponentType::Diode, Point::origin())
        .with_name_value("D77", "shared_diode");
    let evidence = super::component_model_evidence(&state.model, &component);
    assert_eq!(
        evidence.problem, None,
        "a name defined twice runs the first"
    );
    assert_eq!(
        catalog_model_location(&state.model, &component),
        Some((alpha.clone(), "shared_diode".to_owned())),
        "the jump follows the first copy"
    );

    state
        .model
        .sim_setup
        .model_file_choices
        .push(crate::state::model_library::ModelFileChoice {
            file: alpha,
            enabled: false,
            sections: Vec::new(),
        });
    let evidence = super::component_model_evidence(&state.model, &component);
    assert_eq!(evidence.problem, None, "the run reads beta alone");
    assert_eq!(
        catalog_model_location(&state.model, &component),
        Some(("beta".to_owned(), "shared_diode".to_owned())),
        "the jump follows the copy the test reads"
    );
}

/// A waived error is a decision, not a failure: the sheet's row marks the
/// findings it counts as the Checks header and the run gate count them, so
/// errors that are all waived read as findings to note rather than as a
/// failure the header says is not there.
#[test]
fn a_sheet_row_of_waived_errors_is_not_a_failure() {
    let mut error = DrcViolation::new(
        0,
        rspice_design::drc::DrcViolationType::UnconnectedPin,
        "open",
        DrcLocation::Global,
    );
    error.severity = DrcSeverity::Error;
    assert_eq!(findings_problem(&[&error]), Some(Problem::Failure));

    error.waiver = Some(rspice_design::drc::DrcWaiver {
        rule: "DRC-UNCONNECTED-PIN".to_owned(),
        object: "global".to_owned(),
        reason: "a spare pin".to_owned(),
        author: "ana".to_owned(),
        waived_at_ms: 1,
    });
    assert_eq!(findings_problem(&[&error]), Some(Problem::Warning));
}
