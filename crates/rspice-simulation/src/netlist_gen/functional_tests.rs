//! Functional parts placed on a schematic from their catalog binding,
//! netlisted through the workspace hierarchy, simulated and probed: the
//! whole path a reader takes from the Component shelf to a waveform.

use std::collections::HashMap;

use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;
use rspice_design::hierarchy::HierarchySource;
use rspice_design::library::LibraryCatalog;
use rspice_design::schematic::component::Component;
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::functional_catalog::{
    apply_functional_preset, conform_functional_inputs, functional_library_binding, functional_part,
};
use rspice_design::schematic::net_label::NetLabel;
use rspice_design::schematic::owned::Schematic;
use rspice_design_model::Point;

use super::{NetlistSourceData, generate_netlist_hierarchical};

/// A schematic built part by part, every terminal tied to its net by a label.
#[derive(Default)]
struct Bench {
    schematic: Schematic,
    next_id: u64,
}

impl Bench {
    fn place(&mut self, component: Component, nets: &[&str]) {
        let terminals = component.terminal_positions();
        assert_eq!(terminals.len(), nets.len(), "{}", component.name);
        let document = self.schematic.document_mut_for_test();
        for ((_, point), net) in terminals.into_iter().zip(nets) {
            self.next_id += 1;
            document
                .net_labels
                .push(NetLabel::new(1000 + self.next_id, point, *net));
        }
        document.components.push(component);
    }

    fn origin(&mut self) -> Point {
        self.next_id += 1;
        Point::new(400 * self.next_id as i32, 0)
    }

    /// Place a functional part from its catalog binding.
    fn part(&mut self, stable_id: &str, name: &str, params: &str, nets: &[&str]) {
        let descriptor = functional_part(stable_id).expect("catalog part");
        let mut component =
            Component::new(self.next_id, ComponentType::CellInstance, self.origin())
                .with_library_cell(functional_library_binding(descriptor));
        component.name = name.to_owned();
        component.params = params.to_owned();
        conform_functional_inputs(&mut component).expect("a drawable input count");
        self.place(component, nets);
    }

    fn primitive(&mut self, kind: ComponentType, name: &str, value: &str, nets: &[&str]) {
        let component =
            Component::new(self.next_id, kind, self.origin()).with_name_value(name, value);
        self.place(component, nets);
    }

    fn text(&self) -> String {
        let libraries = LibraryCatalog::default();
        let mut buffers = HashMap::new();
        buffers.insert("user/top/schematic".to_owned(), self.schematic.clone());
        let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
        let generated = generate_netlist_hierarchical(
            &self.schematic,
            &[],
            &hierarchy,
            &NetlistSourceData::fixture(),
        );
        assert!(generated.errors.is_empty(), "{:?}", generated.errors);
        generated.netlist
    }

    /// The card the deck writes for the instance `name`.
    fn card(&self, name: &str) -> String {
        let text = self.text();
        text.lines()
            .find(|line| line.split_whitespace().next() == Some(name))
            .unwrap_or_else(|| panic!("no card for {name}\n{text}"))
            .to_owned()
    }

    fn deck(&self) -> Netlist {
        let text = self.text();
        Netlist::parse(&text).unwrap_or_else(|error| panic!("{error}\n{text}"))
    }

    fn operating_points(&self, nodes: &[&str]) -> Vec<f64> {
        let op = Engine::default()
            .run_dc_op(&self.deck())
            .expect("operating point solves");
        nodes
            .iter()
            .map(|node| {
                op.try_voltage_named(node)
                    .unwrap_or_else(|| panic!("no node {node}"))
            })
            .collect()
    }

    fn operating_point(&self, node: &str) -> f64 {
        self.operating_points(&[node])[0]
    }

    fn ac_magnitude(&self, node: &str, frequency: f64) -> f64 {
        let ac = Engine::default()
            .run_ac(&self.deck(), &[frequency])
            .expect("AC solves");
        let index = ac[0]
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .unwrap_or_else(|| panic!("no node {node}"));
        ac[0].voltages[index].norm()
    }
}

fn supplies(bench: &mut Bench, positive: &str, negative: &str) {
    bench.primitive(ComponentType::VoltageSource, "VP", positive, &["vp", "0"]);
    bench.primitive(ComponentType::VoltageSource, "VN", negative, &["vn", "0"]);
}

#[test]
fn a_placed_op_amp_amplifies_by_its_feedback_ratio() {
    let mut bench = Bench::default();
    supplies(&mut bench, "15", "-15");
    bench.primitive(ComponentType::VoltageSource, "VIN", "0.5", &["in", "0"]);
    bench.part(
        "rspice.functional.opamp",
        "X1",
        "AVOL=1Meg",
        &["in", "fb", "vp", "vn", "out"],
    );
    bench.primitive(ComponentType::Resistor, "RF", "9k", &["out", "fb"]);
    bench.primitive(ComponentType::Resistor, "RG", "1k", &["fb", "0"]);
    let gain = 10.0 / (1.0 + 10.0 / 1e6);
    let out = bench.operating_point("out");
    assert!((out - 0.5 * gain).abs() < 1e-6, "{out}");
}

/// A placement keeps the text its part had when it was placed, so a deck
/// generated after the library changed still runs that text, beside a
/// placement that keeps this build's.
#[test]
fn a_placement_runs_the_text_it_keeps_after_the_library_changes() {
    let mut bench = Bench::default();
    supplies(&mut bench, "15", "-15");
    bench.primitive(ComponentType::VoltageSource, "VIN", "0.5", &["in", "0"]);
    bench.part(
        "rspice.functional.opamp",
        "X1",
        "",
        &["in", "old", "vp", "vn", "old"],
    );
    bench.part(
        "rspice.functional.opamp",
        "X2",
        "",
        &["in", "new", "vp", "vn", "new"],
    );
    // The library X1 was placed with gave the op-amp a 100 mV offset.
    let document = bench.schematic.document_mut_for_test();
    let placed = document
        .components
        .iter_mut()
        .find(|component| component.name == "X1")
        .and_then(|component| component.library_cell.as_mut())
        .and_then(|binding| binding.builtin_functional.as_mut())
        .and_then(|contract| contract.kept.as_mut())
        .expect("a placement keeps its text");
    assert!(placed.text.contains("VOS=0 "), "{}", placed.text);
    placed.text = placed.text.replacen("VOS=0 ", "VOS=100m ", 1);
    let [old, new] = bench.operating_points(&["old", "new"])[..] else {
        unreachable!()
    };
    assert!((old - 0.6).abs() < 1e-3, "{old}");
    assert!((new - 0.5).abs() < 1e-3, "{new}");
}

/// A placement keeps running its text when this build's part has other pins
/// and parameters: its card connects the pins and sets the parameters that
/// text declares, beside a placement of this build's part.
#[test]
fn a_placement_runs_the_text_it_keeps_when_the_part_changed_its_pins_and_parameters() {
    use rspice_design::schematic::port::PortSpec;
    let mut bench = Bench::default();
    supplies(&mut bench, "15", "-15");
    bench.primitive(ComponentType::VoltageSource, "VIN", "0.5", &["in", "0"]);
    bench.part(
        "rspice.functional.opamp",
        "X2",
        "",
        &["in", "new", "vp", "vn", "new"],
    );
    // The op-amp X1 was placed with ran from V+ to ground, with no V- pin,
    // and called its offset OFFSET.
    let op_amp = functional_part("rspice.functional.opamp").expect("catalog part");
    let mut binding = functional_library_binding(op_amp);
    let ports = op_amp
        .pins
        .iter()
        .filter(|pin| pin.name != "V-")
        .map(|pin| PortSpec {
            name: pin.name.to_owned(),
            direction: pin.direction,
        })
        .collect::<Vec<_>>();
    binding.bind_interface(&ports);
    for name in &mut binding.parameter_order {
        if name == "VOS" {
            *name = "OFFSET".to_owned();
        }
    }
    let kept = binding
        .builtin_functional
        .as_mut()
        .and_then(|contract| contract.kept.as_mut())
        .expect("a placement keeps its text");
    assert!(kept.text.contains(" VN OUT\n") && kept.text.contains("VOS=0 "));
    kept.text = kept
        .text
        .replacen(" VN OUT\n", " OUT\n", 1)
        .replace(" VN ", " 0 ")
        .replacen("VOS=0 ", "OFFSET=0 ", 1)
        .replace("{VOS}", "{OFFSET}");
    kept.version = "0.0.9".to_owned();
    let mut component = Component::new(bench.next_id, ComponentType::CellInstance, bench.origin())
        .with_library_cell(binding);
    component.name = "X1".to_owned();
    component.params = "OFFSET=100m".to_owned();
    bench.place(component, &["in", "old", "vp", "old"]);
    let [old, new] = bench.operating_points(&["old", "new"])[..] else {
        unreachable!()
    };
    assert!((old - 0.6).abs() < 1e-3, "{old}");
    assert!((new - 0.5).abs() < 1e-3, "{new}");
}

/// A regulator that is a named device runs by the card it keeps, with a value
/// of its own over the card's, and only what the placement sets is on its
/// line.
#[test]
fn a_placed_device_runs_by_the_card_it_keeps() {
    use rspice_design::schematic::component::KeptPartText;
    use rspice_design::schematic::functional_catalog::placed_device;
    let regulator = functional_part("rspice.functional.linear_regulator").expect("the part");
    let card = KeptPartText {
        text: ".model REG1 RSPICE_FN_LINREG(TYPE=1 VREF=2.5\n+ IOUT=1)\n".to_owned(),
        version: "0.0.9".to_owned(),
    };
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "V1", "12", &["in", "0"]);
    bench.primitive(ComponentType::Resistor, "R1", "100", &["a", "0"]);
    bench.primitive(ComponentType::Resistor, "R2", "100", &["b", "0"]);
    for (name, params, out) in [("X1", "", "a"), ("X2", "VREF=3", "b")] {
        let binding = placed_device(regulator, "REG1", card.clone()).expect("the device");
        let mut component =
            Component::new(bench.next_id, ComponentType::CellInstance, bench.origin())
                .with_library_cell(binding);
        component.name = name.to_owned();
        component.params = params.to_owned();
        bench.place(component, &["in", "0", out]);
    }
    let text = bench.text();
    assert_eq!(text.matches("\n.model REG1_").count(), 1, "{text}");
    let line = bench.card("X2");
    assert!(
        line.ends_with(" VREF=3") && line.contains(" REG1_"),
        "{line}"
    );
    let [a, b] = bench.operating_points(&["a", "b"])[..] else {
        unreachable!()
    };
    assert!((a - 2.5).abs() < 0.05 && (b - 3.0).abs() < 0.05, "{a} {b}");
}

#[test]
fn a_placed_open_collector_comparator_releases_its_output_to_the_pull_up() {
    // The selector's label reaches the subcircuit as its value: an open
    // collector lets a 12 V pull-up take the output above the 5 V supply.
    let mut bench = Bench::default();
    supplies(&mut bench, "5", "0");
    bench.primitive(ComponentType::VoltageSource, "VPU", "12", &["pu", "0"]);
    bench.primitive(ComponentType::VoltageSource, "VIN", "1.1", &["in", "0"]);
    bench.primitive(ComponentType::VoltageSource, "VR", "1", &["ref", "0"]);
    bench.part(
        "rspice.functional.comparator",
        "X1",
        "OC=\"Open collector\"",
        &["in", "ref", "vp", "vn", "out"],
    );
    bench.primitive(ComponentType::Resistor, "RPU", "10k", &["pu", "out"]);
    let out = bench.operating_point("out");
    assert!((out - 12.0).abs() < 1e-6, "{out}");
}

#[test]
fn a_placed_ota_drives_its_bias_current_times_tanh_into_a_load() {
    let mut bench = Bench::default();
    supplies(&mut bench, "5", "-5");
    bench.primitive(ComponentType::CurrentSource, "IB", "100u", &["vp", "iabc"]);
    bench.primitive(ComponentType::VoltageSource, "VIN", "10m", &["in", "0"]);
    bench.part(
        "rspice.functional.ota",
        "X1",
        "",
        &["in", "0", "iabc", "vp", "vn", "out"],
    );
    bench.primitive(ComponentType::Resistor, "RL", "10k", &["out", "0"]);
    // The load in parallel with the 10 MOhm ROUT.
    let load = 1.0 / (1.0 / 10e3 + 1.0 / 10e6);
    let expected = 100e-6 * (10e-3_f64 / 51.7e-3).tanh() * load;
    let out = bench.operating_point("out");
    assert!(
        (out - expected).abs() < 1e-6 * expected,
        "{out} vs {expected}"
    );
}

#[test]
fn placed_logic_parts_settle_at_their_truth_table_levels() {
    // A high and B low into every gate; the Schmitt parts read B and A.
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "VA", "5", &["a", "0"]);
    bench.primitive(ComponentType::VoltageSource, "VB", "0", &["b", "0"]);
    let parts = [
        ("rspice.functional.and", &["a", "b", "and"][..], 0.0),
        ("rspice.functional.nand", &["a", "b", "nand"][..], 5.0),
        ("rspice.functional.or", &["a", "b", "or"][..], 5.0),
        ("rspice.functional.nor", &["a", "b", "nor"][..], 0.0),
        ("rspice.functional.xor", &["a", "b", "xor"][..], 5.0),
        // Drawn with four inputs, three of them high.
        (
            "rspice.functional.and",
            &["a", "a", "a", "b", "and4"][..],
            0.0,
        ),
        (
            "rspice.functional.or",
            &["a", "a", "a", "b", "or4"][..],
            5.0,
        ),
        (
            "rspice.functional.xor",
            &["b", "b", "a", "b", "xor4"][..],
            5.0,
        ),
        ("rspice.functional.inverter", &["a", "inv"][..], 0.0),
        ("rspice.functional.buffer", &["a", "buf"][..], 5.0),
        (
            "rspice.functional.schmitt_inverter",
            &["b", "sinv"][..],
            5.0,
        ),
        ("rspice.functional.schmitt_buffer", &["a", "sbuf"][..], 5.0),
    ];
    for (index, (part, nets, _)) in parts.iter().enumerate() {
        let inputs = if nets.len() == 5 { "INPUTS=4" } else { "" };
        bench.part(part, &format!("X{index}"), inputs, nets);
    }
    let outputs = parts
        .iter()
        .map(|(_, nets, _)| nets[nets.len() - 1])
        .collect::<Vec<_>>();
    for ((node, voltage), (part, _, expected)) in outputs
        .iter()
        .zip(bench.operating_points(&outputs))
        .zip(parts)
    {
        assert!(
            (voltage - expected).abs() < 1e-9,
            "{part} {node}: {voltage}"
        );
    }
}

/// Every gate's truth table at two to five inputs with each low input wired
/// to ground, and each input of the one-input parts and the tri-state buffer
/// wired there: an input on ground reads low, where the parts' devices take
/// one on node 0 as no input at all.
#[test]
fn a_grounded_logic_input_reads_low_through_every_truth_table() {
    type Truth = fn(&[bool]) -> bool;
    let gates: [(&str, Truth); 6] = [
        ("and", |inputs| inputs.iter().all(|high| *high)),
        ("nand", |inputs| !inputs.iter().all(|high| *high)),
        ("or", |inputs| inputs.iter().any(|high| *high)),
        ("nor", |inputs| !inputs.iter().any(|high| *high)),
        ("xor", |inputs| {
            inputs.iter().filter(|high| **high).count() % 2 == 1
        }),
        ("xnor", |inputs| {
            inputs.iter().filter(|high| **high).count() % 2 == 0
        }),
    ];
    // A tri-state output pulled up by 1 kOhm to 5 V, driven behind 50 Ohm or
    // let go, beside its 1 GOhm to ground.
    let driven_low = (5.0 / 1e3) / (1.0 / 50.0 + 1.0 / 1e3 + 1e-9);
    let driven_high = (5.0 / 50.0 + 5.0 / 1e3) / (1.0 / 50.0 + 1.0 / 1e3 + 1e-9);
    let released = (5.0 / 1e3) / (1.0 / 1e3 + 1e-9);
    let mut checks = Vec::new();
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "VH", "5", &["h", "0"]);
    for (gate, truth) in gates {
        for count in 2..=5 {
            for pattern in 0..1usize << count {
                let inputs = (0..count)
                    .map(|bit| pattern >> bit & 1 == 1)
                    .collect::<Vec<_>>();
                let output = format!("{gate}{count}_{pattern}");
                let mut nets = inputs
                    .iter()
                    .map(|high| if *high { "h" } else { "0" })
                    .collect::<Vec<_>>();
                nets.push(&output);
                bench.part(
                    &format!("rspice.functional.{gate}"),
                    &format!("X{output}"),
                    &format!("INPUTS={count}"),
                    &nets,
                );
                checks.push((output.clone(), if truth(&inputs) { 5.0 } else { 0.0 }));
            }
        }
    }
    for (part, output, level) in [
        ("inverter", "inv", 5.0),
        ("buffer", "buf", 0.0),
        ("schmitt_inverter", "sinv", 5.0),
        ("schmitt_buffer", "sbuf", 0.0),
    ] {
        bench.part(
            &format!("rspice.functional.{part}"),
            &format!("X{output}"),
            "",
            &["0", output],
        );
        checks.push((output.to_owned(), level));
    }
    for (name, settings, nets, level) in [
        ("tri_a", "", ["0", "h"], driven_low),
        ("tri_en", "", ["h", "0"], released),
        ("tri_both", "", ["0", "0"], released),
        ("tri_low_a", "ENLEVEL=0", ["0", "0"], driven_low),
        ("tri_low_en", "ENLEVEL=0", ["h", "0"], driven_high),
    ] {
        bench.part(
            "rspice.functional.tristate",
            &format!("X{name}"),
            settings,
            &[nets[0], nets[1], name],
        );
        bench.primitive(
            ComponentType::Resistor,
            &format!("R{name}"),
            "1k",
            &[name, "h"],
        );
        checks.push((name.to_owned(), level));
    }
    let nodes = checks
        .iter()
        .map(|(node, _)| node.as_str())
        .collect::<Vec<_>>();
    for ((node, expected), voltage) in checks.iter().zip(bench.operating_points(&nodes)) {
        assert!((voltage - expected).abs() < 1e-9, "{node}: {voltage}");
    }
}

/// The 0 V source a grounded input reads through is written under the name
/// the design authority holds for it, so the duplicate-name check judges the
/// card the deck writes, and only for a part with an input on ground.
#[test]
fn a_ground_source_is_written_under_the_name_held_for_it() {
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "VH", "5", &["h", "0"]);
    bench.part("rspice.functional.and", "X1", "", &["0", "h", "y"]);
    bench.part("rspice.functional.and", "X2", "", &["h", "h", "z"]);
    let text = bench.text();
    let document = bench.schematic.document_mut_for_test();
    for (name, written) in [("X1", true), ("X2", false)] {
        let held = document
            .components
            .iter()
            .find(|component| component.name == name)
            .and_then(Component::ground_source_name)
            .expect("a logic part holds a ground source name");
        let card = text
            .lines()
            .find(|line| line.split_whitespace().next() == Some(held.as_str()));
        assert_eq!(card.is_some(), written, "{held} in\n{text}");
        if let Some(card) = card {
            assert!(card.ends_with(" 0 0"), "{card}");
        }
    }
}

/// Each input of every sequential and timing part and of the VCO wired to
/// ground, beside a twin with that input on a 0 V source: the two run alike.
/// A D flip-flop with D on ground clocks in a low after its preset.
#[test]
fn a_grounded_input_of_every_sequential_part_reads_as_zero_volts() {
    let mut bench = Bench::default();
    for (name, value, net) in [
        ("VL", "0", "lo"),
        ("VH", "5", "h"),
        ("VC", "PULSE(0 5 1u 1n 1n 0.5u 1u)", "clk"),
        ("VD", "PULSE(0 5 0.5u 1n 1n 1u 2u)", "d"),
        ("VS", "PULSE(0 5 0.2u 1n 1n 0.2u 10u)", "set"),
        ("VR", "PULSE(0 5 1.7u 1n 1n 0.2u 10u)", "reset"),
        ("VM", "PULSE(0 5 0.5u 1n 1n 0.3u 1u)", "sample"),
        ("VI", "PULSE(0 4 0 3u 1n 1n 10u)", "ramp"),
    ] {
        let kind = if value.starts_with("PULSE") {
            ComponentType::VoltageSourcePulse
        } else {
            ComponentType::VoltageSource
        };
        bench.primitive(kind, name, value, &[net, "0"]);
    }
    // Each part's pins as it is wired, the input pins first, then its other
    // pins, each named by its output or the load that pin takes.
    struct Part {
        id: &'static str,
        settings: &'static str,
        inputs: &'static [&'static str],
        outputs: &'static [&'static str],
    }
    let parts = [
        Part {
            id: "dff",
            settings: "",
            inputs: &["d", "clk", "set", "reset"],
            outputs: &["q", "qb"],
        },
        Part {
            id: "dff",
            settings: "PCLEVEL=0",
            inputs: &["d", "clk", "h", "h"],
            outputs: &["q", "qb"],
        },
        Part {
            id: "sr_latch",
            settings: "",
            inputs: &["set", "reset"],
            outputs: &["q", "qb"],
        },
        Part {
            id: "counter",
            settings: "",
            inputs: &["clk", "reset"],
            outputs: &["out"],
        },
        Part {
            id: "phase_detector",
            settings: "",
            inputs: &["clk", "d"],
            outputs: &["pump"],
        },
        Part {
            id: "sample_hold",
            settings: "",
            inputs: &["ramp", "sample"],
            outputs: &["out"],
        },
        Part {
            id: "tristate",
            settings: "",
            inputs: &["d", "clk"],
            outputs: &["pulled"],
        },
        Part {
            id: "timer555",
            settings: "",
            inputs: &["d", "clk", "h"],
            outputs: &["out", "dis", "ctrl", "vcc", "gnd"],
        },
        Part {
            id: "vco",
            settings: "F0=1Meg KV=1Meg",
            inputs: &["ramp"],
            outputs: &["sin", "sqr", "tri"],
        },
    ];
    let mut twins = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        for grounded in 0..part.inputs.len() {
            let mut outputs = [Vec::new(), Vec::new()];
            for (twin, low) in [(0, "0"), (1, "lo")] {
                let name = format!("p{index}_{grounded}_{twin}");
                let mut nets = part
                    .inputs
                    .iter()
                    .enumerate()
                    .map(|(pin, net)| {
                        if pin == grounded {
                            low.to_owned()
                        } else {
                            (*net).to_owned()
                        }
                    })
                    .collect::<Vec<_>>();
                for output in part.outputs {
                    let node = format!("{name}_{output}");
                    match *output {
                        "vcc" => nets.push("h".to_owned()),
                        "gnd" => nets.push("0".to_owned()),
                        _ => {
                            outputs[twin].push(node.clone());
                            nets.push(node);
                        }
                    }
                }
                let names = nets.iter().map(String::as_str).collect::<Vec<_>>();
                bench.part(
                    &format!("rspice.functional.{}", part.id),
                    &format!("X{name}"),
                    part.settings,
                    &names,
                );
                // A current output into a capacitor, an open output pulled
                // up, and the 555's control pin decoupled.
                for output in part.outputs {
                    let node = format!("{name}_{output}");
                    let load = match *output {
                        "pump" | "ctrl" => Some((ComponentType::Capacitor, "1n", "0")),
                        "pulled" | "dis" => Some((ComponentType::Resistor, "1k", "h")),
                        _ => None,
                    };
                    if let Some((kind, value, to)) = load {
                        bench.primitive(kind, &format!("L{node}"), value, &[&node, to]);
                    }
                }
            }
            let [grounded_outputs, driven_outputs] = outputs;
            twins.extend(grounded_outputs.into_iter().zip(driven_outputs));
        }
    }
    let tran = Engine::default()
        .run_tran(&bench.deck(), 2.5e-6, 5e-9)
        .expect("transient solves");
    let wave = |node: &str| tran.try_voltage_waveform_named(node).expect(node);
    // The bound is the solver's own: RELTOL 1e-3 of the level plus VNTOL
    // 1 uV.
    for (grounded, driven) in &twins {
        for (step, (a, b)) in wave(grounded).iter().zip(wave(driven)).enumerate() {
            assert!(
                (a - b).abs() <= 1e-3 * a.abs().max(b.abs()) + 1e-6,
                "{grounded} {a} V and {driven} {b} V at {} s",
                tran.time[step]
            );
        }
    }
    let at = |node: &str, time: f64| {
        let index = tran.time.iter().position(|&t| t >= time).expect("in run");
        wave(node)[index]
    };
    assert!(at("p0_0_0_q", 0.9e-6) > 4.9, "preset");
    assert!(at("p0_0_0_q", 1.2e-6) < 0.1, "a grounded D clocks in a low");
}

#[test]
fn a_placed_cmos_555_astable_oscillates_at_its_textbook_frequency() {
    // RA=1k, RB=10k, C=10n with the CMOS preset chosen by its label.
    let timer = functional_part("rspice.functional.timer555").expect("555");
    let cmos = apply_functional_preset(timer, "", "CMOS").expect("the CMOS preset");
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "VCC", "5", &["vcc", "0"]);
    bench.primitive(ComponentType::Resistor, "RA", "1k", &["vcc", "dis"]);
    bench.primitive(ComponentType::Resistor, "RB", "10k", &["dis", "thr"]);
    bench.primitive(ComponentType::Capacitor, "C1", "10n", &["thr", "0"]);
    bench.part(
        "rspice.functional.timer555",
        "X1",
        &cmos,
        &["thr", "thr", "vcc", "out", "dis", "ctl", "vcc", "0"],
    );
    bench.primitive(ComponentType::Capacitor, "CC", "10n", &["ctl", "0"]);
    let tran = Engine::default()
        .run_tran(&bench.deck(), 1e-3, 10e-9)
        .expect("transient solves");
    let out = tran.try_voltage_waveform_named("out").expect("out");
    let rises = out
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0] < 2.5 && pair[1] >= 2.5)
        .map(|(index, _)| tran.time[index])
        .collect::<Vec<_>>();
    // The CMOS output swings rail to rail; five settled periods.
    assert!(rises.len() >= 7, "{} rising edges", rises.len());
    let period = (rises[6] - rises[1]) / 5.0;
    let analytic = 1.44 / ((1e3 + 2.0 * 10e3) * 10e-9);
    assert!((1.0 / period / analytic - 1.0).abs() < 0.03, "{period}");
    let high = out.iter().copied().fold(f64::MIN, f64::max);
    assert!(high > 4.9, "CMOS output high {high}");
}

#[test]
fn placed_sequential_parts_count_divide_and_hold() {
    // A 1 MHz clock into a divide-by-4 counter and into a phase detector
    // against itself delayed, and a sample-and-hold of a DC level.
    let mut bench = Bench::default();
    bench.primitive(
        ComponentType::VoltageSourcePulse,
        "VC",
        "PULSE(0 5 1u 1n 1n 0.5u 1u)",
        &["clk", "0"],
    );
    bench.primitive(
        ComponentType::VoltageSourcePulse,
        "VD",
        "PULSE(0 5 1.2u 1n 1n 0.5u 1u)",
        &["late", "0"],
    );
    bench.primitive(ComponentType::VoltageSource, "VR", "0", &["rst", "0"]);
    bench.primitive(ComponentType::VoltageSource, "VI", "1.25", &["level", "0"]);
    bench.part(
        "rspice.functional.counter",
        "X1",
        "N=4",
        &["clk", "rst", "div"],
    );
    bench.part(
        "rspice.functional.phase_detector",
        "X2",
        "",
        &["clk", "late", "pump"],
    );
    bench.primitive(ComponentType::Capacitor, "CP", "1n", &["pump", "0"]);
    bench.part(
        "rspice.functional.sample_hold",
        "X3",
        "",
        &["level", "clk", "held"],
    );
    let tran = Engine::default()
        .run_tran(&bench.deck(), 4.9e-6, 1e-9)
        .expect("transient solves");
    let at = |node: &str, time: f64| {
        let wave = tran.try_voltage_waveform_named(node).expect(node);
        let index = tran.time.iter().position(|&t| t >= time).expect("in run");
        wave[index]
    };
    // Divide by 4, high for two counts: low from the second edge to the fourth.
    assert!(at("div", 1.5e-6) > 4.9 && at("div", 3.5e-6) < 0.1);
    // Four 0.2 us leads of 100 uA into 1 nF.
    assert!(
        (at("pump", 4.9e-6) - 0.08).abs() < 0.5e-3,
        "{}",
        at("pump", 4.9e-6)
    );
    assert!(
        (at("held", 4.9e-6) - 1.25).abs() < 1e-3,
        "{}",
        at("held", 4.9e-6)
    );
}

#[test]
fn a_placed_crystal_passes_its_series_resonance_and_blocks_beside_it() {
    // In series with 25 Ohm, a 10 MHz crystal of ESR 25 halves the source
    // at fs and passes almost nothing 1% away.
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "V1", "AC 1", &["in", "0"]);
    bench.part("rspice.functional.crystal", "Y1", "", &["in", "out"]);
    bench.primitive(ComponentType::Resistor, "RL", "25", &["out", "0"]);
    let at = |frequency: f64| bench.ac_magnitude("out", frequency);
    assert!((at(10e6) - 0.5).abs() < 1e-3, "{}", at(10e6));
    assert!(at(9.9e6) < 0.01, "{}", at(9.9e6));
}

#[test]
fn a_placed_varistor_clamps_a_supply_through_its_source_resistance() {
    // 800 V behind 10 Ohm into the default 430 V, 5.6 Ohm disc:
    // V = 430 + (800 - V)/10 * 5.6.
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "V1", "800", &["in", "0"]);
    bench.primitive(ComponentType::Resistor, "RS", "10", &["in", "out"]);
    bench.part("rspice.functional.varistor", "RV1", "", &["out", "0"]);
    let out = bench.operating_point("out");
    let expected = (430.0 + 800.0 * 0.56) / 1.56;
    assert!((out - expected).abs() < 1e-6, "{out} vs {expected}");
}

#[test]
fn a_placed_fuse_drops_its_cold_resistance_times_its_current() {
    // Half an amp through the default 1 A fuse, well inside its rating.
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "V1", "5", &["in", "0"]);
    bench.primitive(ComponentType::Resistor, "RL", "9.9", &["in", "a"]);
    bench.part("rspice.functional.fuse", "F1", "", &["a", "0"]);
    let across = bench.operating_point("a");
    assert!((across - 0.05).abs() < 1e-9, "{across}");
}

#[test]
fn a_placed_relay_switches_its_common_from_nc_to_no_when_its_coil_is_driven() {
    // A 12 V coil: NO closes and NC opens; at 1 V both return.
    for (coil, no, nc) in [("12", 2.5e-4, 5.0), ("1", 5.0, 2.5e-4)] {
        let mut bench = Bench::default();
        bench.primitive(ComponentType::VoltageSource, "VC", coil, &["coil", "0"]);
        bench.primitive(ComponentType::VoltageSource, "VP", "5", &["p", "0"]);
        bench.part(
            "rspice.functional.relay",
            "K1",
            "",
            &["coil", "0", "0", "no", "nc"],
        );
        bench.primitive(ComponentType::Resistor, "RNO", "1k", &["p", "no"]);
        bench.primitive(ComponentType::Resistor, "RNC", "1k", &["p", "nc"]);
        let probes = bench.operating_points(&["no", "nc"]);
        assert!(
            (probes[0] - no).abs() < 1e-4,
            "{coil} V: NO at {}",
            probes[0]
        );
        assert!(
            (probes[1] - nc).abs() < 1e-4,
            "{coil} V: NC at {}",
            probes[1]
        );
    }
}

#[test]
fn a_placed_optocoupler_sinks_ctr_times_its_led_current() {
    // 10 mA through the LED from 5 V and 385 Ohm; 2 mA through 1 kOhm,
    // with 3 V left across the output, well out of saturation.
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "V1", "5", &["in", "0"]);
    bench.primitive(ComponentType::Resistor, "RF", "385", &["in", "a"]);
    bench.part(
        "rspice.functional.optocoupler",
        "U1",
        "",
        &["a", "0", "c", "0"],
    );
    bench.primitive(ComponentType::Resistor, "RL", "1k", &["in", "c"]);
    let probes = bench.operating_points(&["a", "c"]);
    let led = (5.0 - probes[0]) / 385.0;
    assert!(
        (5.0 - probes[1] - 0.2 * led * 1e3).abs() < 3e-3,
        "{probes:?}"
    );
}

#[test]
fn a_placed_ideal_diode_drops_its_forward_voltage_and_blocks_the_other_way() {
    // 5 V through 1 kOhm into a 0.6 V, 10 Ohm diode, and -5 V into another.
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "V1", "5", &["in", "0"]);
    bench.primitive(ComponentType::Resistor, "R1", "1k", &["in", "on"]);
    let settings = "VFWD=0.6 RON=10";
    bench.part(
        "rspice.functional.ideal_diode",
        "D1",
        settings,
        &["on", "0"],
    );
    bench.primitive(ComponentType::Resistor, "R2", "1k", &["in", "off"]);
    bench.part(
        "rspice.functional.ideal_diode",
        "D2",
        settings,
        &["0", "off"],
    );
    let across = bench.operating_points(&["on", "off"]);
    let expected = 0.6 + 10.0 * (5.0 - 0.6) / 1010.0;
    assert!((across[0] - expected).abs() < 1e-6, "{across:?}");
    assert!((across[1] - 5.0).abs() < 1e-5, "{across:?}");
}

#[test]
fn a_placed_diac_blocks_below_its_breakover_voltage() {
    // 30 V across the 32 V diac through 1 kOhm: only its leakage flows.
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "V1", "30", &["in", "0"]);
    bench.primitive(ComponentType::Resistor, "R1", "1k", &["in", "a"]);
    bench.part("rspice.functional.diac", "D1", "", &["a", "0"]);
    let across = bench.operating_point("a");
    let expected = 30.0 / (1.0 + 1e3 * 50e-6 / 32.0);
    assert!((across - expected).abs() < 1e-6, "{across} vs {expected}");
}

#[test]
fn a_placed_scr_conducts_with_its_gate_driven() {
    // 1 mA into the gate from 5 V through 4.3 kOhm; 12 V through 100 Ohm.
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "V1", "12", &["in", "0"]);
    bench.primitive(ComponentType::VoltageSource, "VG", "5", &["gs", "0"]);
    bench.primitive(ComponentType::Resistor, "RL", "100", &["in", "a"]);
    bench.primitive(ComponentType::Resistor, "RG", "4.3k", &["gs", "g"]);
    bench.part("rspice.functional.scr", "Q1", "", &["a", "g", "0"]);
    let anode = bench.operating_point("a");
    assert!(anode > 0.9 && anode < 1.1, "{anode}");
}

#[test]
fn a_placed_triac_conducts_either_way_with_its_gate_driven_either_way() {
    // 20 mA into or out of the gate; +-100 V through 100 Ohm.
    for (supply, gate) in [("100", "15"), ("-100", "-15")] {
        let mut bench = Bench::default();
        bench.primitive(ComponentType::VoltageSource, "V1", supply, &["in", "0"]);
        bench.primitive(ComponentType::VoltageSource, "VG", gate, &["gs", "0"]);
        bench.primitive(ComponentType::Resistor, "RL", "100", &["in", "a"]);
        bench.primitive(ComponentType::Resistor, "RG", "715", &["gs", "g"]);
        bench.part("rspice.functional.triac", "Q1", "", &["a", "g", "0"]);
        let across = bench.operating_point("a").abs();
        assert!(across > 0.9 && across < 1.2, "{supply} V: {across}");
    }
}

#[test]
fn a_placed_igbt_saturates_at_its_rated_current() {
    // 15 V on the gate; 41.8 V through 1 Ohm puts 40 A through it.
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "VG", "15", &["g", "0"]);
    bench.primitive(ComponentType::VoltageSource, "VB", "41.8", &["bus", "0"]);
    bench.primitive(ComponentType::Resistor, "RL", "1", &["bus", "c"]);
    bench.part("rspice.functional.igbt", "Q1", "", &["c", "g", "0"]);
    let collector = bench.operating_point("c");
    assert!((collector - 1.8).abs() < 2e-3, "{collector}");
}

#[test]
fn a_placed_shunt_regulator_holds_its_cathode_at_the_divided_reference() {
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "VIN", "5", &["in", "0"]);
    bench.primitive(ComponentType::Resistor, "RS", "250", &["in", "k"]);
    bench.primitive(ComponentType::Resistor, "R1", "10k", &["k", "ref"]);
    bench.primitive(ComponentType::Resistor, "R2", "10k", &["ref", "0"]);
    bench.part(
        "rspice.functional.shunt_regulator",
        "X1",
        "DVREF=0 VMIN=1 VREF=1.24",
        &["k", "ref", "0"],
    );
    assert_eq!(
        bench.card("X1"),
        "X1 k ref 0 RSPICE_FN_SHUNTREG VREF=1.24 DVREF=0 VMIN=1"
    );
    // The reference input current flows through the upper resistor.
    let cathode = bench.operating_point("k");
    let expected = 2.0 * 1.24 + 2e-6 * 10e3;
    assert!((cathode - expected).abs() < 1e-3, "{cathode}");
}

#[test]
fn a_placed_linear_regulator_holds_its_output_fixed_or_by_two_resistors() {
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "VIN", "9", &["in", "0"]);
    // Each keeps a value for a setting its type does not read.
    bench.part(
        "rspice.functional.linear_regulator",
        "X1",
        "VOUT=3.3 VREF=2",
        &["in", "0", "fixed"],
    );
    bench.primitive(ComponentType::Resistor, "RL1", "10", &["fixed", "0"]);
    bench.part(
        "rspice.functional.linear_regulator",
        "X2",
        "TYPE=Adjustable VOUT=12 VREF=1.2 IADJ=100u",
        &["in", "adj", "set"],
    );
    bench.primitive(ComponentType::Resistor, "R1", "240", &["set", "adj"]);
    bench.primitive(ComponentType::Resistor, "R2", "720", &["adj", "0"]);
    bench.primitive(ComponentType::Resistor, "RL2", "50", &["set", "0"]);
    assert_eq!(bench.card("X1"), "X1 in 0 fixed RSPICE_FN_LINREG VOUT=3.3");
    assert_eq!(
        bench.card("X2"),
        "X2 in adj set RSPICE_FN_LINREG TYPE=1 VREF=1.2 IADJ=100u"
    );
    let [fixed, set] = bench.operating_points(&["fixed", "set"])[..] else {
        unreachable!()
    };
    // The output falls by 8 mV from no load to 1 A, and the resistors carry
    // the reference's fall to the output four times over.
    let expected = 3.3 - 8e-3 * fixed / 10.0;
    assert!((fixed - expected).abs() < 1e-3, "{fixed} vs {expected}");
    let expected = 4.0 * (1.2 - 8e-3 * set / 50.0) + 100e-6 * 720.0;
    assert!((set - expected).abs() < 2e-3, "{set} vs {expected}");
}

#[test]
fn a_placed_thermistor_follows_the_law_of_its_type() {
    let mut bench = Bench::default();
    // DISS=1 leaves the measuring current's own heating out. The circuit
    // stands at 27 °C, so DTEMP takes one to 50 °C and one to 120 °C.
    bench.part(
        "rspice.functional.thermistor",
        "X1",
        "R25=10k BETA=3977 ALPHA=16 DISS=1 DTEMP=23",
        &["ntc", "0"],
    );
    bench.part(
        "rspice.functional.thermistor",
        "X2",
        "TYPE=PTC R25=100 BETA=3977 TREF=120 DISS=1 DTEMP=93",
        &["ptc", "0"],
    );
    bench.primitive(ComponentType::CurrentSource, "I1", "10u", &["0", "ntc"]);
    bench.primitive(ComponentType::CurrentSource, "I2", "1m", &["0", "ptc"]);
    assert_eq!(
        bench.card("X1"),
        "X1 ntc 0 RSPICE_FN_THERMISTOR R25=10k BETA=3977 DISS=1 DTEMP=23"
    );
    assert_eq!(
        bench.card("X2"),
        "X2 ptc 0 RSPICE_FN_THERMISTOR TYPE=1 R25=100 TREF=120 DISS=1 DTEMP=93"
    );
    let [ntc, ptc] = bench.operating_points(&["ntc", "ptc"])[..] else {
        unreachable!()
    };
    let expected = 10e-6 * 10e3 * (3977.0_f64 * (1.0 / 323.15 - 1.0 / 298.15)).exp();
    assert!((ntc / expected - 1.0).abs() < 1e-3, "{ntc} vs {expected}");
    // Twice its resistance at 25 °C, beside the resistance it levels off at.
    let expected = 1e-3 / (1.0 / 200.0 + 1.0 / 1.4e6);
    assert!((ptc / expected - 1.0).abs() < 1e-3, "{ptc} vs {expected}");
}

#[test]
fn a_placed_gate_driver_turns_on_the_output_its_inputs_ask_for() {
    let mut bench = Bench::default();
    for (net, volts) in [("vdd", "12"), ("hs", "100"), ("hb", "112"), ("on", "5")] {
        let source = format!("V{net}");
        bench.primitive(ComponentType::VoltageSource, &source, volts, &[net, "0"]);
    }
    // The first is asked for its high side. The second reads both inputs low,
    // which turns its low side on because LI is active low. The third leaves
    // its high side unused, with every pin of it on ground.
    bench.part(
        "rspice.functional.half_bridge_gate_driver",
        "X1",
        "RBOOT=2 RSRC=5",
        &["on", "0", "vdd", "0", "hb", "ho1", "hs", "lo1"],
    );
    bench.part(
        "rspice.functional.half_bridge_gate_driver",
        "X2",
        "LIPOL=\"Active low\" BOOT=\"Built in\" RBOOT=2",
        &["0", "0", "vdd", "0", "hb", "ho2", "hs", "lo2"],
    );
    bench.part(
        "rspice.functional.half_bridge_gate_driver",
        "X3",
        "",
        &["0", "on", "vdd", "0", "0", "0", "0", "lo3"],
    );
    let drive = |name: &str| {
        let card = bench.card(name);
        let (_, drive) = card.split_once(" RSPICE_FN_GATEDRV").expect("a driver");
        drive.to_owned()
    };
    assert_eq!(drive("X1"), " RSRC=5");
    assert_eq!(drive("X2"), " LIPOL=0 BOOT=1 RBOOT=2");
    let nodes = ["ho1", "lo1", "ho2", "lo2", "lo3"];
    for ((node, volts), expected) in nodes
        .iter()
        .zip(bench.operating_points(&nodes))
        .zip([112.0, 0.0, 100.0, 12.0, 12.0])
    {
        assert!((volts - expected).abs() < 1e-2, "{node}: {volts}");
    }
}

/// Koren's drive: `reference/KP·ln(1 + exp(KP·(1/MU + bias)))`.
fn koren_drive(reference: f64, kp: f64, mu: f64, bias: f64) -> f64 {
    reference / kp * (kp * (1.0 / mu + bias)).exp().ln_1p()
}

#[test]
fn a_placed_triode_draws_the_plate_current_of_korens_equation() {
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "VB", "300", &["b", "0"]);
    bench.primitive(ComponentType::VoltageSource, "VG", "-1.5", &["g", "0"]);
    bench.primitive(ComponentType::Resistor, "RP", "47k", &["b", "p"]);
    bench.part(
        "rspice.functional.triode",
        "X1",
        "KVB=300 MU=100 EX=1.4 KG1=1060 KP=600 VCT=0",
        &["p", "g", "0"],
    );
    assert_eq!(
        bench.card("X1"),
        "X1 p g 0 RSPICE_FN_TRIODE MU=100 EX=1.4 KG1=1060 KP=600 KVB=300 VCT=0"
    );
    let plate = bench.operating_point("p");
    let bias = -1.5 / (300.0 + plate * plate).sqrt();
    let current = 2.0 / 1060.0 * koren_drive(plate, 600.0, 100.0, bias).powf(1.4);
    let drawn = (300.0 - plate) / 47e3;
    assert!(
        current > 1e-4 && (drawn / current - 1.0).abs() < 1e-3,
        "{drawn} vs {current}"
    );
}

#[test]
fn a_placed_pentode_shares_its_current_between_plate_and_screen() {
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "VB", "300", &["b", "0"]);
    bench.primitive(ComponentType::VoltageSource, "VG", "-15", &["g1", "0"]);
    bench.primitive(ComponentType::Resistor, "RP", "2k", &["b", "p"]);
    bench.primitive(ComponentType::Resistor, "RS", "5k", &["b", "g2"]);
    bench.part(
        "rspice.functional.pentode",
        "X1",
        "KG2=4500 MU=8.7 EX=1.35 KG1=1460 KP=48 KVB=12 LAMBDA=0",
        &["p", "g2", "g1", "0"],
    );
    assert_eq!(
        bench.card("X1"),
        "X1 p g2 g1 0 RSPICE_FN_PENTODE MU=8.7 EX=1.35 KG1=1460 KG2=4500 KP=48 KVB=12 LAMBDA=0"
    );
    let [plate, screen] = bench.operating_points(&["p", "g2"])[..] else {
        unreachable!()
    };
    let drive = 2.0 * koren_drive(screen, 48.0, 8.7, -15.0 / screen).powf(1.35);
    let to_plate = drive * (plate / 12.0).atan() / 1460.0;
    // The screen's own share, which is half the drive's by Koren's equation,
    // and what the plate does not take of its share.
    let to_screen = drive * (0.5 / 4500.0 + std::f64::consts::FRAC_PI_2 / 1460.0) - to_plate;
    for (drawn, current) in [
        ((300.0 - plate) / 2e3, to_plate),
        ((300.0 - screen) / 5e3, to_screen),
    ] {
        assert!(
            current > 1e-3 && (drawn / current - 1.0).abs() < 1e-3,
            "{drawn} vs {current}"
        );
    }
}

/// Places a directional coupler `name` with a 2 V source behind 50 Ω at IN, so
/// that a wave of 1 V enters it, and 50 Ω at every other port.
fn terminated_coupler(bench: &mut Bench, name: &str, source_value: &str, params: &str) {
    let [source, input, through, coupled, isolated] =
        ["s", "i", "t", "c", "x"].map(|net| format!("{net}{name}"));
    let v = format!("V{name}");
    bench.primitive(
        ComponentType::VoltageSource,
        &v,
        source_value,
        &[&source, "0"],
    );
    for (index, nets) in [
        [source.as_str(), &input],
        [&through, "0"],
        [&coupled, "0"],
        [&isolated, "0"],
    ]
    .iter()
    .enumerate()
    {
        bench.primitive(
            ComponentType::Resistor,
            &format!("R{index}{name}"),
            "50",
            nets,
        );
    }
    bench.part(
        "rspice.functional.directional_coupler",
        name,
        params,
        &[&input, &through, &coupled, &isolated],
    );
}

/// A 90° coupler is a pair of quarter-wave lines, which couple nothing at
/// DC; a 0° or 180° one couples alike at every frequency. Each phase runs the
/// subcircuit that has it, and its card carries what that subcircuit reads.
#[test]
fn a_placed_directional_coupler_couples_at_the_phase_it_is_set_to() {
    let mut bench = Bench::default();
    // The 90° coupler is read at its centre frequency and the flat ones at DC.
    for (name, source_value, params) in [
        ("X1", "AC 2", "COUPLING=10 F0=2G"),
        ("X2", "2", "COUPLING=10 PHASE=0° F0=2G"),
        ("X3", "2", "COUPLING=10 PHASE=180° F0=2G"),
    ] {
        terminated_coupler(&mut bench, name, source_value, params);
    }
    assert_eq!(
        bench.card("X1"),
        "X1 iX1 tX1 cX1 xX1 RSPICE_FN_COUPLER COUPLING=10 F0=2G"
    );
    assert_eq!(
        bench.card("X2"),
        "X2 iX2 tX2 cX2 xX2 RSPICE_FN_COUPLER_FLAT COUPLING=10 PHASE=0"
    );
    assert_eq!(
        bench.card("X3"),
        "X3 iX3 tX3 cX3 xX3 RSPICE_FN_COUPLER_FLAT COUPLING=10 PHASE=180"
    );
    let coupled = 0.1_f64.sqrt();
    let through = 0.9_f64.sqrt();
    let nodes = [
        ("tX2", through),
        ("cX2", coupled),
        ("xX2", 0.0),
        ("tX3", through),
        ("cX3", -coupled),
        ("xX3", 0.0),
    ];
    for ((node, expected), volts) in nodes
        .iter()
        .zip(bench.operating_points(&nodes.map(|(node, _)| node)))
    {
        assert!((volts - expected).abs() < 1e-4, "{node}: {volts}");
    }
    for (node, expected) in [("tX1", through), ("cX1", coupled), ("xX1", 0.0)] {
        let volts = bench.ac_magnitude(node, 2e9);
        assert!((volts - expected).abs() < 1e-4, "{node}: {volts}");
    }

    // A coupling no passive coupler has is held to one that it can have: what
    // leaves the ports, the wave back out of IN included, is at most the 1 V
    // that enters.
    let mut bench = Bench::default();
    let mut edges = Vec::new();
    for edge in ["COUPLING=0", "COUPLING=-3", "COUPLING=3.01 DIRECTIVITY=0"] {
        for phase in ["0°", "90°", "180°"] {
            let name = format!("X{}", edges.len() + 1);
            let params = format!("{edge} PHASE={phase} F0=2G");
            terminated_coupler(&mut bench, &name, "AC 2", &params);
            edges.push((name, params));
        }
    }
    let points = Engine::default()
        .run_ac(&bench.deck(), &[0.5e9, 2e9])
        .expect("every coupler runs");
    for point in &points {
        for (name, params) in &edges {
            let leaving = ["i", "t", "c", "x"].map(|port| {
                let node = format!("{port}{name}");
                let at = (point.node_names.iter())
                    .position(|named| named.eq_ignore_ascii_case(&node))
                    .expect("the port's node");
                let entering = if port == "i" { 1.0 } else { 0.0 };
                (point.voltages[at] - entering).norm_sqr()
            });
            let power = leaving.iter().sum::<f64>();
            assert!(power < 1.0 + 1e-6, "{params}: {power}");
        }
    }
}

/// Address 1 0 joins S2 to D while the enable is high, and nothing does
/// while it is low: D is what the four switches and the load divide.
#[test]
fn a_placed_analog_multiplexer_joins_the_addressed_channel() {
    for (enable, expected) in [
        ("5", (3e-2 + 6e-9) / (1e-2 + 3e-9 + 1e-4)),
        ("0", 9e-9 / (4e-9 + 1e-4)),
    ] {
        let mut bench = Bench::default();
        for (name, value, net) in [
            ("V0", "1", "s0"),
            ("V1", "2", "s1"),
            ("V2", "3", "s2"),
            ("V3", "3", "s3"),
            ("V4", "5", "high"),
            ("V5", enable, "en"),
        ] {
            bench.primitive(ComponentType::VoltageSource, name, value, &[net, "0"]);
        }
        bench.part(
            "rspice.functional.analog_mux",
            "X1",
            "ron=100",
            &["s0", "s1", "s2", "s3", "0", "high", "en", "d"],
        );
        bench.primitive(ComponentType::Resistor, "RL", "10k", &["d", "0"]);
        let d = bench.operating_point("d");
        assert!(
            (d - expected).abs() <= 1e-9 * expected + 1e-12,
            "{d} vs {expected}"
        );
    }
}

/// One volt on CTRL moves the phase by the tuning gain over the frequency.
#[test]
fn a_placed_phase_domain_vco_integrates_its_control_voltage() {
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "V1", "AC 1", &["ctrl", "0"]);
    bench.part(
        "rspice.functional.phase_vco",
        "X1",
        "kvco=2Meg",
        &["ctrl", "phase"],
    );
    bench.primitive(ComponentType::Resistor, "RL", "1k", &["phase", "0"]);
    let gain = bench.ac_magnitude("phase", 1e5);
    assert!((gain - 20.0).abs() <= 20.0 * 1e-9, "{gain}");
}

/// At half the sampling frequency the default low-pass filter's response is
/// 0.1 over 1 + 0.9, and its gain at zero frequency is 1.
#[test]
fn a_placed_sampled_filter_has_the_response_of_its_coefficients() {
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "V1", "2 AC 1", &["in", "0"]);
    bench.part("rspice.functional.zfilter", "X1", "fs=2Meg", &["in", "out"]);
    bench.primitive(ComponentType::Resistor, "RL", "1k", &["out", "0"]);
    let out = bench.operating_point("out");
    assert!((out - 2.0).abs() <= 2e-9, "{out}");
    let gain = bench.ac_magnitude("out", 1e6);
    assert!((gain - 0.1 / 1.9).abs() <= 1e-9, "{gain}");
}
