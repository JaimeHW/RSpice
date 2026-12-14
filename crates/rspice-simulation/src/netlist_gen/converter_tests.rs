//! Multi-bit converters placed on a schematic from their catalog binding,
//! netlisted and solved: the path a reader takes from the Component shelf to
//! a bias.

use std::collections::HashMap;

use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;
use rspice_design::hierarchy::HierarchySource;
use rspice_design::library::LibraryCatalog;
use rspice_design::schematic::component::Component;
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::converter_catalog::{
    conform_converter, converter_library_binding, converter_part,
};
use rspice_design::schematic::net_label::NetLabel;
use rspice_design::schematic::owned::Schematic;
use rspice_design_model::Point;

use super::{NetlistSourceData, generate_netlist_hierarchical};

#[derive(Default)]
struct Bench {
    schematic: Schematic,
    next_id: u64,
}

impl Bench {
    /// Place `component`, tying each terminal to its net by a label; a net
    /// of `""` leaves the terminal open.
    fn place(&mut self, component: Component, nets: &[&str]) {
        let terminals = component.terminal_positions();
        assert_eq!(terminals.len(), nets.len(), "{}", component.name);
        let document = self.schematic.document_mut_for_test();
        for ((_, point), net) in terminals.into_iter().zip(nets) {
            self.next_id += 1;
            if !net.is_empty() {
                document
                    .net_labels
                    .push(NetLabel::new(1000 + self.next_id, point, *net));
            }
        }
        document.components.push(component);
    }

    fn origin(&mut self) -> Point {
        self.next_id += 1;
        Point::new(400 * self.next_id as i32, 0)
    }

    fn converter(&mut self, stable_id: &str, name: &str, params: &str, nets: &[&str]) {
        let descriptor = converter_part(stable_id).expect("catalog part");
        let mut component =
            Component::new(self.next_id, ComponentType::CellInstance, self.origin())
                .with_library_cell(converter_library_binding(descriptor));
        component.name = name.to_owned();
        component.params = params.to_owned();
        conform_converter(&mut component).expect("settings the part takes");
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

    fn operating_point(&self, node: &str) -> f64 {
        let text = self.text();
        let deck = Netlist::parse(&text).unwrap_or_else(|error| panic!("{error}\n{text}"));
        let op = Engine::default()
            .run_dc_op(&deck)
            .unwrap_or_else(|error| panic!("{error}\n{text}"));
        op.try_voltage_named(node)
            .unwrap_or_else(|| panic!("no node {node}\n{text}"))
    }
}

const WORD: [&str; 8] = ["b7", "b6", "b5", "b4", "b3", "b2", "b1", "b0"];

/// A continuous 8-bit ADC reading `volts` into a DAC with `dac` settings and
/// `out` on OUT.
fn loop_bench(volts: &str, dac: &str) -> Bench {
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "VIN", volts, &["in", "0"]);
    let adc_nets = std::iter::once("in")
        .chain(WORD)
        .chain(["ovr"])
        .collect::<Vec<_>>();
    bench.converter(
        "rspice.converter.adc",
        "A1",
        "sampling=Continuously",
        &adc_nets,
    );
    let dac_nets = WORD.into_iter().chain(["out"]).collect::<Vec<_>>();
    bench.converter("rspice.converter.dac", "A2", dac, &dac_nets);
    bench.primitive(ComponentType::Resistor, "RL", "1k", &["out", "0"]);
    bench
}

#[test]
fn a_placed_adc_into_a_placed_dac_rebuilds_its_input_at_the_bias() {
    // 0.3 V of a 1 V range is 76.8 LSB, which rounds to code 77.
    let out = loop_bench("0.3", "").operating_point("out");
    assert!((out - 77.0 / 256.0).abs() < 1e-9, "{out}");
}

#[test]
fn an_output_resistance_is_in_series_with_a_voltage_and_across_a_current() {
    // Code 128: half of 1 V, or half of 1 mA, into the 1 kOhm load.
    let series = loop_bench("0.5", "rout=1k").operating_point("out");
    assert!((series - 0.25).abs() < 1e-9, "{series}");
    let across = loop_bench("0.5", "output=Current rout=1k").operating_point("out");
    assert!((across - 0.25).abs() < 1e-9, "{across}");
    let ideal = loop_bench("0.5", "output=Current").operating_point("out");
    assert!((ideal - 0.5).abs() < 1e-9, "{ideal}");
}

#[test]
fn a_converter_card_nulls_open_flags_and_gives_open_bits_nets_of_their_own() {
    let mut bench = Bench::default();
    bench.primitive(ComponentType::VoltageSource, "VIN", "0.5", &["in", "0"]);
    // Clocked, reference pins, differential: IN+ IN- CLK REF+ REF- D3..D0
    // OVR RDY, with D0, OVR and RDY left open.
    bench.converter(
        "rspice.converter.adc",
        "A1",
        "bits=4 input=Differential reference=\"REF+ and REF- pins\" coding=\"Two's complement\" \
         delay=100n",
        &["in", "0", "clk", "vr", "0", "d3", "d2", "d1", "", "", ""],
    );
    let text = bench.text().to_ascii_lowercase();
    assert!(
        text.contains("a1 %vd(in 0) vr 0 clk [a1#d0 d1 d2 d3] null null a1_model"),
        "{text}"
    );
    assert!(
        text.contains(".model a1_model adc (delay=100n coding=\"twos_complement\")"),
        "{text}"
    );
}
