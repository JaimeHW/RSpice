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

    fn deck(&self) -> Netlist {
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
        Netlist::parse(&generated.netlist)
            .unwrap_or_else(|error| panic!("{error}\n{}", generated.netlist))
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
